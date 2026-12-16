//! `typhoon-migrate manifest --out FILE` (RFC-0015 §4.13 #1): what every
//! program of the repository compiles to, so that two commits can be
//! compared artifact by artifact (§4.12).
//!
//! The entries are those of the golden harness (`crates/driver/tests/
//! golden.rs`: the single-file and `dir/main.ty` cases of `tests/run`,
//! `examples`, and `tests/fail`), the `bench/*/main.ty` programs, and the
//! website (`site/server.ty`). Each entry records only the artifacts its
//! expected outcome produces. The tool uses only interfaces that exist at
//! every commit it measures: the loader and parser, the AST dump,
//! `typhoon_sema::dump_program`, and the driver's two code generators.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use typhoon_diag::{Diagnostics, FileId, SourceMap};
use typhoon_driver::{DriverError, FsProvider};

use crate::error::Error;

/// The version of the manifest layout.
const FORMAT: u32 = 1;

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
    pub(crate) fn read(path: &Path) -> Result<Manifest, Error> {
        let text = std::fs::read_to_string(path).map_err(|source| Error::Io {
            path: path.to_path_buf(),
            source,
        })?;
        serde_json::from_str(&text).map_err(|source| Error::Json {
            path: path.to_path_buf(),
            source,
        })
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
    golden_dir(root, "tests/run", "run", Expect::Run, &mut out)?;
    golden_dir(root, "examples", "examples", Expect::Run, &mut out)?;
    golden_dir(root, "tests/fail", "fail", Expect::Fail, &mut out)?;
    for (path, dir) in listing(root, "bench")? {
        if dir && root.join(&path).join("main.ty").is_file() {
            out.push(Entry {
                name: name_of("bench", &path),
                path: path.join("main.ty"),
                dir: true,
                expect: Expect::Build,
            });
        }
    }
    let site = PathBuf::from("site/server.ty");
    if root.join(&site).is_file() {
        out.push(Entry {
            name: "site/server".to_string(),
            path: site,
            dir: true,
            expect: Expect::Build,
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
            (
                path.join("main.ty"),
                root.join(&path).join("main.ty").is_file(),
            )
        } else {
            (path.clone(), path.extension().is_some_and(|e| e == "ty"))
        };
        if is_case {
            out.push(Entry {
                name: name_of(prefix, &path),
                path: file,
                dir: is_dir,
                expect,
            });
        }
    }
    Ok(())
}

/// The sorted entries of `root/dir`, relative to `root`, each with whether
/// it is a directory. A missing directory has none.
fn listing(root: &Path, dir: &str) -> Result<Vec<(PathBuf, bool)>, Error> {
    let Ok(read) = std::fs::read_dir(root.join(dir)) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for item in read {
        let item = item.map_err(|source| Error::Io {
            path: root.join(dir),
            source,
        })?;
        let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
        out.push((Path::new(dir).join(item.file_name()), is_dir));
    }
    out.sort();
    Ok(out)
}

fn name_of(prefix: &str, path: &Path) -> String {
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned());
    format!("{prefix}/{}", stem.unwrap_or_default())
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
    if let Some(hir) = hir(entry, &modules, &mut diags) {
        out.insert("hir".to_string(), hir);
    }
    let native = if entry.dir {
        typhoon_driver::compile_path_to_ir(&entry.path)
    } else {
        typhoon_driver::compile_to_ir(&file_name, &source)
    };
    record(&mut out, "native", native.map(|ir| ir.into_bytes()), false);
    if entry.expect != Expect::Fail {
        let wasm = if entry.dir {
            typhoon_driver::compile_path_to_wasm(&entry.path)
        } else {
            typhoon_driver::wasm::compile_to_wasm(&file_name, &source)
        };
        record(&mut out, "wasm", wasm, true);
    }
    Ok(out)
}

/// The directive lines of `source`, in order.
fn directives(source: &str) -> String {
    let lines: Vec<&str> = source
        .lines()
        .map(str::trim)
        .filter(|line| {
            let Some(rest) = line.strip_prefix('#') else {
                return false;
            };
            let key = rest.trim_start().split(':').next().unwrap_or_default();
            rest.contains(':') && DIRECTIVES.contains(&key)
        })
        .collect();
    lines.join("\n")
}

/// The AST dump of `text` with every span left out, or a marker when it
/// does not parse.
fn normalized_ast(text: &str) -> String {
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(FileId(0), text, &mut diags);
    if diags.has_errors() {
        return "<does not parse>".to_string();
    }
    strip_spans(&typhoon_ast::dump(&module))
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
/// compile path checks it.
fn hir(
    entry: &Entry,
    modules: &[typhoon_ast::ParsedModule],
    diags: &mut Diagnostics,
) -> Option<String> {
    let program = if entry.dir {
        typhoon_driver::check_path(&entry.path).ok()?
    } else {
        if diags.has_errors() {
            return None;
        }
        let program = typhoon_sema::check_program_single_file(modules, diags)?;
        if diags.has_errors() {
            return None;
        }
        program
    };
    Some(typhoon_sema::dump_program(&program))
}

/// Records the outcome of compiling for `target`: the IR text (or, for a
/// binary module, its SHA-256), or the rendered diagnostics.
fn record(
    out: &mut BTreeMap<String, String>,
    target: &str,
    outcome: Result<Vec<u8>, DriverError>,
    binary: bool,
) {
    let (kind, value) = match outcome {
        Ok(bytes) if binary => ("sha256", sha256(&bytes)),
        Ok(bytes) => ("ir", String::from_utf8_lossy(&bytes).into_owned()),
        Err(DriverError::Compile(diagnostics)) => ("diagnostics", diagnostics.join("\n")),
        Err(other) => ("error", other.to_string()),
    };
    out.insert(format!("{target} {kind}"), value);
}

#[cfg(test)]
#[path = "manifest_tests.rs"]
mod tests;
