//! `typhoon-migrate manifest --out FILE` (RFC-0015 §4.13 #1): what every
//! program of the repository compiles to, so that two commits can be
//! compared artifact by artifact (§4.12).
//!
//! The entries are those of the golden harness (`crates/driver/tests/
//! golden.rs`: the single-file and `dir/main.ty` cases of `tests/run`,
//! `examples`, and `tests/fail`), the `bench/*/main.ty` programs, and the
//! website (`site/server.ty`), all of which must be there. Each entry
//! records the modules the loader returns for it and only the artifacts its
//! expected outcome produces. The tool uses only interfaces that exist at
//! every commit it measures: the loader and parser, the AST dump,
//! `typhoon_sema::dump_program`, and the driver's two code generators.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use typhoon_diag::{Diagnostics, FileId, SourceMap};
use typhoon_driver::{DriverError, FsProvider};

use crate::error::Error;

/// The version of the manifest layout.
const FORMAT: u32 = 3;

/// The AST dump of a module that does not parse.
const NO_PARSE: &str = "<does not parse>";

/// The directories of golden cases, which every commit has.
const GOLDEN_DIRS: &[(&str, &str, Expect)] = &[
    ("tests/run", "run", Expect::Run),
    ("examples", "examples", Expect::Run),
    ("tests/fail", "fail", Expect::Fail),
];

/// The golden directives an entry records (`crates/driver/tests/golden`).
const DIRECTIVES: &[&str] = &[
    "arg",
    "env",
    "error",
    "errors",
    "exit",
    "expect",
    "milestone",
    "stderr",
    "stderr-exact",
    "stdin",
    "stdin-file",
    "wasm",
];

/// A manifest: the runtimes' hashes and every entry's artifacts, keyed by
/// name so that a comparison can say exactly what differs.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub(crate) format: u32,
    /// The SHA-256 of each runtime library, by file name.
    pub(crate) runtimes: BTreeMap<String, String>,
    /// Each entry's artifacts, by artifact name.
    pub(crate) entries: BTreeMap<String, BTreeMap<String, String>>,
}

impl Manifest {
    /// Reads the manifest at `path` and checks that it is complete.
    pub(crate) fn read(path: &Path) -> Result<Manifest, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        let manifest: Manifest = serde_json::from_str(&text).map_err(|source| Error::Json {
            path: path.to_path_buf(),
            source,
        })?;
        manifest
            .validate()
            .map_err(|(what, problem)| Error::Manifest {
                what: format!("{}: {what}", path.display()),
                problem,
            })?;
        Ok(manifest)
    }

    /// Checks that the manifest is complete: its format, both runtimes'
    /// hashes, and for each entry the outcome its group expects, an AST
    /// dump of exactly the modules it lists, and every artifact its
    /// expected outcome produces on each target, and nothing else. Returns
    /// where the first problem is, and what it is.
    pub(crate) fn validate(&self) -> Result<(), (String, String)> {
        if self.format != FORMAT {
            let problem = format!("is {}, but this tool writes {FORMAT}", self.format);
            return Err(("format".to_string(), problem));
        }
        let mut names = [
            typhoon_driver::wasm::RUNTIME_WASM_NAME,
            typhoon_driver::toolchain::RUNTIME_LIB_NAME,
        ];
        names.sort_unstable();
        let keys: Vec<&str> = self.runtimes.keys().map(String::as_str).collect();
        if keys != names || !self.runtimes.values().all(|v| is_sha256(v)) {
            let problem = format!("must be the SHA-256 of {} and {}", names[0], names[1]);
            return Err(("runtimes".to_string(), problem));
        }
        for (name, artifacts) in &self.entries {
            check_entry(name, artifacts).map_err(|problem| (name.clone(), problem))?;
        }
        Ok(())
    }

    pub(crate) fn write(&self, path: &Path) -> Result<(), Error> {
        let text = serde_json::to_string(self).map_err(|source| Error::Json {
            path: path.to_path_buf(),
            source,
        })?;
        std::fs::write(path, text).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })
    }
}

/// The artifacts an entry may have besides its `ast <module>` dumps:
/// `modules` lists the modules the loader returns, one name per line in
/// sorted order, and `entry module` names the one it was asked to load.
const ARTIFACTS: &[&str] = &[
    "directives",
    "entry module",
    "expect",
    "hir",
    "modules",
    "native diagnostics",
    "native ir",
    "wasm diagnostics",
    "wasm sha256",
];

fn is_sha256(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What the entry `name` lacks, or holds that its expected outcome never
/// produces.
fn check_entry(name: &str, artifacts: &BTreeMap<String, String>) -> Result<(), String> {
    let get = |key: &str| artifacts.get(key).map(String::as_str);
    let filled = |key: &str| get(key).is_some_and(|v| !v.is_empty());
    if let Some(key) = artifacts
        .keys()
        .find(|k| !(ARTIFACTS.contains(&k.as_str()) || k.starts_with("ast ")))
    {
        return Err(format!("has an unknown artifact `{key}`"));
    }
    let Some(directives) = get("directives") else {
        return Err("has no directives".to_string());
    };
    let expect = get("expect").unwrap_or_default();
    let Some(wanted) = expected_of(name) else {
        return Err("is in no group of entries".to_string());
    };
    if expect != wanted.as_str() {
        return Err(format!(
            "is expected to `{expect}`, but its group's entries are expected to `{}`",
            wanted.as_str()
        ));
    }
    check_modules(artifacts, wanted == Expect::Fail)?;
    let wasm = match expect {
        "run" if wasm_error(directives) => Some("wasm diagnostics"),
        "run" => Some("wasm sha256"),
        // A program that is only built may compile natively alone.
        "build" if filled("wasm diagnostics") => Some("wasm diagnostics"),
        "build" => Some("wasm sha256"),
        "fail" => None,
        _ => return Err("has no expected outcome".to_string()),
    };
    let mut need = if expect == "fail" {
        vec!["native diagnostics"]
    } else {
        vec!["native ir", "hir"]
    };
    need.extend(wasm);
    if let Some(key) = need.iter().find(|key| !filled(key)) {
        return Err(format!("is expected to `{expect}` but lacks `{key}`"));
    }
    let unexpected = |key: &&&str| !need.contains(key) && get(key).is_some();
    let mut outcomes = ARTIFACTS
        .iter()
        .filter(|key| key.starts_with("native") || key.starts_with("wasm"));
    if let Some(key) = outcomes.find(unexpected) {
        return Err(format!("is expected to `{expect}` but has `{key}`"));
    }
    if get("wasm sha256").is_some_and(|v| !is_sha256(v)) {
        return Err("has a `wasm sha256` that is no SHA-256".to_string());
    }
    Ok(())
}

/// The outcome the entry `name` must be expected to have, by its group:
/// the golden directory it comes from, `bench`, or `site`.
fn expected_of(name: &str) -> Option<Expect> {
    let (group, _) = name.split_once('/')?;
    let golden = GOLDEN_DIRS.iter().find(|&&(_, prefix, _)| prefix == group);
    golden
        .map(|&(_, _, expect)| expect)
        .or_else(|| ["bench", "site"].contains(&group).then_some(Expect::Build))
}

/// What is wrong with an entry's modules: it must have an AST dump of
/// exactly the modules it lists, the entry module among them, and no dump
/// may be empty or, unless the entry is expected to fail, say that its
/// module does not parse.
fn check_modules(artifacts: &BTreeMap<String, String>, fail: bool) -> Result<(), String> {
    let listed: BTreeSet<&str> = artifacts
        .get("modules")
        .map(|m| m.lines().collect())
        .unwrap_or_default();
    if listed.is_empty() {
        return Err("lists no module".to_string());
    }
    let entry = artifacts.get("entry module").map_or("", String::as_str);
    if !listed.contains(entry) {
        return Err(format!("has an entry module `{entry}` it does not list"));
    }
    let dumped: BTreeSet<&str> = artifacts
        .keys()
        .filter_map(|k| k.strip_prefix("ast "))
        .collect();
    if let Some(module) = listed.difference(&dumped).next() {
        return Err(format!("lacks `ast {module}`"));
    }
    if let Some(module) = dumped.difference(&listed).next() {
        return Err(format!("has `ast {module}`, a module it does not list"));
    }
    let bad = |dump: &str| dump.is_empty() || (!fail && dump == NO_PARSE);
    match artifacts
        .iter()
        .find(|(k, v)| k.starts_with("ast ") && bad(v))
    {
        Some((key, _)) => Err(format!("has no AST in `{key}`")),
        None => Ok(()),
    }
}

/// Whether the directives hold `# wasm: error <substring>`: the case
/// compiles natively only, and its wasm compile reports diagnostics.
fn wasm_error(directives: &str) -> bool {
    directives.lines().any(|line| {
        let payload = line.split_once(':').map_or("", |(_, rest)| rest).trim();
        directive_key(line) == Some("wasm")
            && payload
                .split_once(char::is_whitespace)
                .is_some_and(|(form, rest)| form == "error" && !rest.trim().is_empty())
    })
}

/// What an entry is expected to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expect {
    /// `tests/run` and `examples`: compile on both targets and run.
    Run,
    /// `tests/fail`: fail to compile.
    Fail,
    /// `bench` and `site`: compile; they are run elsewhere.
    Build,
}

impl Expect {
    fn as_str(self) -> &'static str {
        match self {
            Expect::Run => "run",
            Expect::Fail => "fail",
            Expect::Build => "build",
        }
    }
}

/// One program to measure.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    name: String,
    /// The file, or the `main.ty` of a directory, relative to the root.
    path: PathBuf,
    /// Whether the program is compiled from its path with the modules
    /// beside it, rather than as one source.
    dir: bool,
    expect: Expect,
}

/// Builds the manifest of the repository at `root`, the current directory.
pub(crate) fn build(root: &Path) -> Result<Manifest, Error> {
    let mut manifest = Manifest {
        format: FORMAT,
        runtimes: runtimes()?,
        entries: BTreeMap::new(),
    };
    for entry in entries(root)? {
        let artifacts = artifacts(&entry)?;
        manifest.entries.insert(entry.name, artifacts);
    }
    manifest
        .validate()
        .map_err(|(what, problem)| Error::Manifest { what, problem })?;
    Ok(manifest)
}

/// The SHA-256 of `typhoon_rt.wasm` and of the native runtime library.
fn runtimes() -> Result<BTreeMap<String, String>, Error> {
    let driver = |what: &str, err: DriverError| Error::Driver {
        what: what.to_string(),
        message: err.to_string(),
    };
    let wasm = typhoon_driver::wasm::runtime_module().map_err(|e| driver("typhoon_rt.wasm", e))?;
    let native = typhoon_driver::toolchain::runtime_lib()
        .map_err(|e| driver(typhoon_driver::toolchain::RUNTIME_LIB_NAME, e))?;
    let native_bytes = std::fs::read(&native).map_err(|source| Error::Io {
        path: native.clone(),
        source,
    })?;
    Ok(BTreeMap::from([
        (
            typhoon_driver::wasm::RUNTIME_WASM_NAME.to_string(),
            sha256(wasm),
        ),
        (
            typhoon_driver::toolchain::RUNTIME_LIB_NAME.to_string(),
            sha256(&native_bytes),
        ),
    ]))
}

fn sha256(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Every entry, in a fixed order.
fn entries(root: &Path) -> Result<Vec<Entry>, Error> {
    let mut out = Vec::new();
    for &(dir, prefix, expect) in GOLDEN_DIRS {
        require_dir(root, dir, "the directory of golden cases is missing")?;
        golden_dir(root, dir, prefix, expect, &mut out)?;
    }
    require_dir(root, "bench", "the directory of benchmarks is missing")?;
    let before = out.len();
    for (path, dir) in listing(root, "bench")? {
        if dir && is_file(&root.join(&path).join("main.ty"))? {
            out.push(Entry {
                name: name_of("bench", &path, true),
                path: path.join("main.ty"),
                dir: true,
                expect: Expect::Build,
            });
        }
    }
    if out.len() == before {
        return Err(Error::Manifest {
            what: "bench".to_string(),
            problem: "no benchmark has a `main.ty`".to_string(),
        });
    }
    let site = PathBuf::from("site/server.ty");
    if !is_file(&root.join(&site))? {
        return Err(Error::Manifest {
            what: site.display().to_string(),
            problem: "the website's program is missing".to_string(),
        });
    }
    out.push(Entry {
        name: "site/server".to_string(),
        path: site,
        dir: true,
        expect: Expect::Build,
    });
    let mut names: Vec<&str> = out.iter().map(|e| e.name.as_str()).collect();
    names.sort_unstable();
    if let Some(pair) = names.windows(2).find(|pair| pair[0] == pair[1]) {
        return Err(Error::Manifest {
            what: pair[0].to_string(),
            problem: "two programs have this name".to_string(),
        });
    }
    Ok(out)
}

/// The cases of one golden directory, named as the harness names them: a
/// `.ty` file, or a subdirectory holding a `main.ty`.
fn golden_dir(
    root: &Path,
    dir: &str,
    prefix: &str,
    expect: Expect,
    out: &mut Vec<Entry>,
) -> Result<(), Error> {
    for (path, is_dir) in listing(root, dir)? {
        let (file, is_case) = if is_dir {
            let file = path.join("main.ty");
            let is_case = is_file(&root.join(&file))?;
            (file, is_case)
        } else {
            (path.clone(), path.extension().is_some_and(|e| e == "ty"))
        };
        if is_case {
            out.push(Entry {
                name: name_of(prefix, &path, is_dir),
                path: file,
                dir: is_dir,
                expect,
            });
        }
    }
    Ok(())
}

/// The metadata of `path`, following symbolic links as the harness does,
/// or `None` when nothing is there. Any other error reading it is one.
fn probe(path: &Path) -> Result<Option<std::fs::Metadata>, Error> {
    match std::fs::metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(Error::Io {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Whether `path` is a file; an error reading it, but its absence, is one.
fn is_file(path: &Path) -> Result<bool, Error> {
    Ok(probe(path)?.is_some_and(|meta| meta.is_file()))
}

/// Fails with `problem` unless `root/dir` is a directory.
fn require_dir(root: &Path, dir: &str, problem: &str) -> Result<(), Error> {
    if probe(&root.join(dir))?.is_some_and(|meta| meta.is_dir()) {
        return Ok(());
    }
    Err(Error::Manifest {
        what: dir.to_string(),
        problem: problem.to_string(),
    })
}

/// The sorted entries of `root/dir`, relative to `root`, each with whether
/// it is a directory (following symbolic links, as the harness does).
fn listing(root: &Path, dir: &str) -> Result<Vec<(PathBuf, bool)>, Error> {
    let io = |source| Error::Io {
        path: root.join(dir),
        source,
    };
    let mut out = Vec::new();
    for item in std::fs::read_dir(root.join(dir)).map_err(io)? {
        let item = item.map_err(io)?;
        let meta = std::fs::metadata(item.path()).map_err(|source| Error::Io {
            path: item.path(),
            source,
        })?;
        out.push((Path::new(dir).join(item.file_name()), meta.is_dir()));
    }
    out.sort();
    Ok(out)
}

/// The name of a case, as the golden harness names it: a directory by its
/// whole name, a file by its name without the extension.
fn name_of(prefix: &str, path: &Path, is_dir: bool) -> String {
    let name = if is_dir {
        path.file_name()
    } else {
        path.file_stem()
    };
    let name = name.map(|n| n.to_string_lossy().into_owned());
    format!("{prefix}/{}", name.unwrap_or_default())
}

/// The artifacts of one entry.
fn artifacts(entry: &Entry) -> Result<BTreeMap<String, String>, Error> {
    let source = std::fs::read_to_string(&entry.path).map_err(|source| Error::Io {
        path: entry.path.clone(),
        source,
    })?;
    let mut out = BTreeMap::new();
    out.insert("expect".to_string(), entry.expect.as_str().to_string());
    out.insert("directives".to_string(), directives(&source));
    let file_name = entry
        .path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = if entry.dir {
        typhoon_loader::load(&FsProvider, &entry.path, &mut sources, &mut diags).map_err(
            |source| Error::Io {
                path: entry.path.clone(),
                source,
            },
        )?
    } else {
        typhoon_loader::load_single_source(&file_name, &source, &mut sources, &mut diags)
    };
    for module in &modules {
        let dump = normalized_ast(sources.text(module.file));
        out.insert(format!("ast {}", module.path), dump);
    }
    let names: BTreeSet<&str> = modules.iter().map(|m| m.path.as_str()).collect();
    let names: Vec<&str> = names.into_iter().collect();
    out.insert("modules".to_string(), names.join("\n"));
    let entry_module = modules.iter().find(|m| m.is_entry);
    let entry_module = entry_module.map(|m| m.path.clone()).unwrap_or_default();
    out.insert("entry module".to_string(), entry_module);
    if let Some(hir) = hir(entry, &modules, &mut diags)? {
        out.insert("hir".to_string(), hir);
    }
    let native = if entry.dir {
        typhoon_driver::compile_path_to_ir(&entry.path)
    } else {
        typhoon_driver::compile_to_ir(&file_name, &source)
    };
    record(
        &mut out,
        &entry.name,
        "native",
        native.map(String::into_bytes),
    )?;
    if entry.expect != Expect::Fail {
        let wasm = if entry.dir {
            typhoon_driver::compile_path_to_wasm(&entry.path)
        } else {
            typhoon_driver::wasm::compile_to_wasm(&file_name, &source)
        };
        record(&mut out, &entry.name, "wasm", wasm)?;
    }
    Ok(out)
}

/// The directive lines of `source`, in order and exactly as written: the
/// harness keeps the blanks that end the payload of `# arg:`, `# env:`,
/// `# stdin:`, `# stdin-file:`, and `# stderr-exact:`.
fn directives(source: &str) -> String {
    let lines: Vec<&str> = source
        .lines()
        .filter(|line| directive_key(line).is_some_and(|key| DIRECTIVES.contains(&key)))
        .collect();
    lines.join("\n")
}

/// The key of a `# key: payload` line.
fn directive_key(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix('#')?.trim_start();
    let (key, _) = rest.split_once(':')?;
    Some(key)
}

/// The AST dump of `text` with every span and every block's open-end mark
/// left out (RFC-0015 §4.11 #1), or a marker when it does not parse.
fn normalized_ast(text: &str) -> String {
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(FileId(0), text, &mut diags);
    if diags.has_errors() {
        return NO_PARSE.to_string();
    }
    strip_open_ends(&strip_spans(&typhoon_ast::dump(&module)))
}

/// Removes the mark of an open-ended block from each line of an AST dump
/// without spans, so that a block ending in an `if` statement dumps as it
/// did before blocks had values (RFC-0015 §4.11 #1).
pub(crate) fn strip_open_ends(dump: &str) -> String {
    let lines: Vec<&str> = dump
        .lines()
        .map(|line| match line.strip_suffix(" (open end)") {
            Some(block) if block.ends_with("Block") => block,
            _ => line,
        })
        .collect();
    lines.join("\n")
}

/// Removes the ` @start..end` that ends each line of an AST dump.
pub(crate) fn strip_spans(dump: &str) -> String {
    let is_span = |s: &str| {
        s.split_once("..").is_some_and(|(a, b)| {
            [a, b]
                .iter()
                .all(|n| !n.is_empty() && n.bytes().all(|c| c.is_ascii_digit()))
        })
    };
    let lines: Vec<&str> = dump
        .lines()
        .map(|line| match line.rfind(" @") {
            Some(at) if is_span(&line[at + 2..]) => &line[..at],
            _ => line,
        })
        .collect();
    lines.join("\n")
}

/// The HIR dump of an entry that passes `sema`, checked as the native
/// compile path checks it. Any failure but diagnostics is an error.
fn hir(
    entry: &Entry,
    modules: &[typhoon_ast::ParsedModule],
    diags: &mut Diagnostics,
) -> Result<Option<String>, Error> {
    let program = if entry.dir {
        match typhoon_driver::check_path(&entry.path) {
            Ok(program) => program,
            Err(DriverError::Compile(_)) => return Ok(None),
            Err(other) => return Err(failed(&entry.name, "hir", &other)),
        }
    } else {
        if diags.has_errors() {
            return Ok(None);
        }
        let program = typhoon_sema::check_program_single_file(modules, diags);
        match program {
            Some(program) if !diags.has_errors() => program,
            _ => return Ok(None),
        }
    };
    Ok(Some(typhoon_sema::dump_program(&program)))
}

fn failed(name: &str, target: &str, err: &DriverError) -> Error {
    Error::Manifest {
        what: format!("{name} ({target})"),
        problem: format!("the compiler failed without diagnostics: {err}"),
    }
}

/// Records the outcome of compiling for `target`: the LLVM IR text or the
/// SHA-256 of the wasm module, or the rendered diagnostics. Any failure but
/// diagnostics is an error.
fn record(
    out: &mut BTreeMap<String, String>,
    name: &str,
    target: &str,
    outcome: Result<Vec<u8>, DriverError>,
) -> Result<(), Error> {
    let (kind, value) = match outcome {
        Ok(bytes) if target == "wasm" => ("sha256", sha256(&bytes)),
        Ok(bytes) => ("ir", String::from_utf8_lossy(&bytes).into_owned()),
        Err(DriverError::Compile(diagnostics)) => ("diagnostics", diagnostics.join("\n")),
        Err(other) => return Err(failed(name, target, &other)),
    };
    out.insert(format!("{target} {kind}"), value);
    Ok(())
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
