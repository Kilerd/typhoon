use std::collections::BTreeMap;

use super::{FORMAT, Manifest, directives, entries, normalized_ast, strip_open_ends, strip_spans};
use crate::scratch::Scratch;

#[test]
fn spans_are_left_out_of_the_ast_dump() {
    let dump = "Module @0..12\n  FnDecl `main` @0..12\n    Str \"a @1..2\" @5..13\n";
    assert_eq!(
        strip_spans(dump),
        "Module\n  FnDecl `main`\n    Str \"a @1..2\""
    );
}

#[test]
fn open_ends_are_left_out_of_the_ast_dump() {
    let dump = "Module\n  FnDecl `f`\n    body Block (open end)\n      If\n        then Block";
    assert_eq!(
        strip_open_ends(dump),
        "Module\n  FnDecl `f`\n    body Block\n      If\n        then Block"
    );
    // A string that merely ends in the mark is not a block.
    assert_eq!(strip_open_ends("Str \"(open end)\""), "Str \"(open end)\"");
    // RFC-0015 §4.11 #1: a block ending in an `if` statement dumps as it did
    // before blocks had values, with or without the optional `;`.
    assert_eq!(
        normalized_ast("fn f(c: bool) {\n    if c {}\n}\n"),
        normalized_ast("fn f(c: bool) {\n    if c {};\n}\n")
    );
}

#[test]
fn the_layout_leaves_the_normalized_ast_unchanged() {
    let lines = normalized_ast("fn main() {\n    let x = 1;\n    print(x);\n}\n");
    let one_line = normalized_ast("fn main() { let x = 1; print(x); }\n");
    assert_eq!(lines, one_line);
    assert!(lines.contains("FnDecl `main`"), "{lines}");
    assert_eq!(
        normalized_ast("fn main() {\n    x = \n}\n"),
        "<does not parse>"
    );
}

#[test]
fn golden_directives_are_recorded_as_written() {
    let source =
        "# A note: not a directive.\n# milestone: M4\n# expect: 1\n  # error: x\nfn main() {}\n";
    assert_eq!(
        directives(source),
        "# milestone: M4\n# expect: 1\n  # error: x"
    );
    // The harness keeps the blanks that end a payload
    // (`tests/run/std_args.ty:7`, `tests/run/std_stdin_interleave.ty:5`).
    assert_ne!(directives("# arg: a \n"), directives("# arg: a\n"));
    assert_eq!(directives("# stdin:   b  \n"), "# stdin:   b  ");
}

/// A scratch repository with the three directories of golden cases, one
/// benchmark, and the website.
fn golden_tree(name: &str) -> Scratch {
    let dir = Scratch::new(&format!("manifest-{name}"));
    for sub in ["tests/run", "tests/fail", "examples"] {
        std::fs::create_dir_all(dir.join(sub)).expect("create a directory");
    }
    write(&dir, "bench/fib/main.ty");
    write(&dir, "site/server.ty");
    dir
}

fn write(dir: &Scratch, rel: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create a directory");
    }
    std::fs::write(path, "fn main() {}\n").expect("write a case");
}

fn names(dir: &Scratch) -> Vec<String> {
    let found = entries(dir.path()).expect("the cases are listed");
    found.into_iter().map(|e| e.name).collect()
}

#[test]
fn cases_are_named_as_the_golden_harness_names_them() {
    let dir = golden_tree("names");
    write(&dir, "tests/run/a.one/main.ty");
    write(&dir, "tests/run/a.two/main.ty");
    write(&dir, "tests/run/b.ty");
    assert_eq!(
        names(&dir),
        [
            "run/a.one",
            "run/a.two",
            "run/b",
            "bench/fib",
            "site/server"
        ]
    );
}

#[test]
fn two_cases_of_one_name_or_a_missing_directory_fail() {
    let dir = golden_tree("twice");
    write(&dir, "tests/run/x.ty");
    write(&dir, "tests/run/x/main.ty");
    assert!(entries(dir.path()).is_err());

    let dir = golden_tree("missing");
    std::fs::remove_dir_all(dir.join("examples")).expect("remove a directory");
    assert!(entries(dir.path()).is_err());
}

#[test]
fn the_benchmarks_and_the_website_must_be_there() {
    // A directory without a `main.ty` is no case, as the harness has it.
    let dir = golden_tree("optional");
    std::fs::create_dir_all(dir.join("tests/run/notes")).expect("create a directory");
    std::fs::create_dir_all(dir.join("bench/data")).expect("create a directory");
    assert_eq!(names(&dir), ["bench/fib", "site/server"]);

    let dir = golden_tree("no-site");
    std::fs::remove_file(dir.join("site/server.ty")).expect("remove a file");
    assert!(entries(dir.path()).is_err());

    let dir = golden_tree("no-bench");
    std::fs::remove_dir_all(dir.join("bench")).expect("remove a directory");
    assert!(entries(dir.path()).is_err());

    let dir = golden_tree("no-benchmark");
    std::fs::remove_file(dir.join("bench/fib/main.ty")).expect("remove a file");
    assert!(entries(dir.path()).is_err());
}

#[cfg(unix)]
#[test]
fn a_case_that_cannot_be_read_fails_the_listing() {
    use std::os::unix::fs::PermissionsExt;

    // A `main.ty` that is a loop of symbolic links is an error, not a
    // missing file.
    let dir = golden_tree("loop");
    std::fs::create_dir_all(dir.join("tests/run/case")).expect("create a directory");
    std::os::unix::fs::symlink("main.ty", dir.join("tests/run/case/main.ty"))
        .expect("create a link");
    assert!(entries(dir.path()).is_err());

    // A case directory that may not be entered (`tests/run/modules_imports`
    // with mode 0): its `main.ty` cannot be probed. A user whose privileges
    // ignore the mode reads it, and has nothing to check.
    let dir = golden_tree("closed");
    write(&dir, "tests/run/modules_imports/main.ty");
    let closed = dir.join("tests/run/modules_imports");
    let mode = |m| std::fs::set_permissions(&closed, std::fs::Permissions::from_mode(m));
    mode(0o000).expect("close the directory");
    let privileged = std::fs::read_dir(&closed).is_ok();
    let listed = entries(dir.path());
    mode(0o755).expect("open the directory");
    if !privileged {
        assert!(listed.is_err(), "{:?}", listed.map(|e| e.len()));
    }
}

const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn artifacts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// The artifacts of a `run` entry of the one module `main`.
const RUN: [(&str, &str); 8] = [
    ("expect", "run"),
    ("directives", ""),
    ("entry module", "main"),
    ("modules", "main"),
    ("ast main", "Module"),
    ("hir", "h"),
    ("native ir", "ir"),
    ("wasm sha256", HASH),
];

/// The artifacts of a `fail` entry whose one module does not parse.
const FAIL: [(&str, &str); 6] = [
    ("expect", "fail"),
    ("directives", "# error: x"),
    ("entry module", "main"),
    ("modules", "main"),
    ("ast main", "<does not parse>"),
    ("native diagnostics", "error: x"),
];

/// A complete manifest of one `run` entry, one native-only `run` entry,
/// one `fail` entry, and one `build` entry that compiles natively only.
fn complete() -> Manifest {
    let runtimes = [
        typhoon_driver::wasm::RUNTIME_WASM_NAME,
        typhoon_driver::toolchain::RUNTIME_LIB_NAME,
    ];
    let mut native_only = artifacts(&RUN);
    native_only.remove("wasm sha256");
    native_only.extend(artifacts(&[
        ("directives", "# wasm: error unsupported"),
        ("wasm diagnostics", "error: unsupported"),
    ]));
    let mut build = artifacts(&RUN);
    build.remove("wasm sha256");
    build.extend(artifacts(&[
        ("expect", "build"),
        ("wasm diagnostics", "error: no sockets"),
    ]));
    Manifest {
        format: FORMAT,
        runtimes: runtimes
            .iter()
            .map(|n| (n.to_string(), HASH.to_string()))
            .collect(),
        entries: [
            ("run/a", artifacts(&RUN)),
            ("run/ffi", native_only),
            ("fail/b", artifacts(&FAIL)),
            ("site/server", build),
        ]
        .into_iter()
        .map(|(name, a)| (name.to_string(), a))
        .collect(),
    }
}

#[test]
fn a_complete_manifest_is_valid() {
    assert_eq!(complete().validate(), Ok(()));
}

/// The artifacts of the entry `name` of `m`.
fn entry<'a>(m: &'a mut Manifest, name: &str) -> &'a mut BTreeMap<String, String> {
    m.entries.entry(name.to_string()).or_default()
}

/// A change that leaves a manifest incomplete.
type Break = fn(&mut Manifest);

#[test]
fn a_manifest_without_what_its_entries_need_is_invalid() {
    let broken: [(&str, Break); 14] = [
        ("an older format", |m| m.format = FORMAT - 1),
        ("a runtime missing", |m| m.runtimes.clear()),
        ("a run entry without its HIR", |m| {
            entry(m, "run/a").remove("hir");
        }),
        ("a run entry without its wasm hash", |m| {
            entry(m, "run/a").remove("wasm sha256");
        }),
        ("a native-only entry with a wasm hash", |m| {
            entry(m, "run/ffi").insert("wasm sha256".to_string(), HASH.to_string());
        }),
        ("a new entry with nothing but its error", |m| {
            let error = [
                ("expect", "run"),
                ("directives", ""),
                ("wasm diagnostics", "e"),
            ];
            m.entries.insert("run/new".to_string(), artifacts(&error));
        }),
        ("an error that is no diagnostic", |m| {
            entry(m, "run/a").insert("native error".to_string(), "clang".to_string());
        }),
        ("a build entry expected to run", |m| {
            entry(m, "site/server").insert("expect".to_string(), "run".to_string());
        }),
        ("an entry of no group", |m| {
            m.entries.insert("misc/a".to_string(), artifacts(&RUN));
        }),
        ("a dump of a module it does not list", |m| {
            entry(m, "run/a").insert("ast geo".to_string(), "Module".to_string());
        }),
        ("an entry module it does not list", |m| {
            entry(m, "run/a").insert("entry module".to_string(), "geo".to_string());
        }),
        ("no modules", |m| {
            entry(m, "fail/b").remove("modules");
        }),
        ("a run entry whose module does not parse", |m| {
            entry(m, "run/a").insert("ast main".to_string(), "<does not parse>".to_string());
        }),
        ("an empty dump", |m| {
            entry(m, "fail/b").insert("ast main".to_string(), String::new());
        }),
    ];
    for (what, breaks) in broken {
        let mut manifest = complete();
        breaks(&mut manifest);
        assert!(manifest.validate().is_err(), "{what}");
    }
}

#[test]
fn reading_a_manifest_checks_it() {
    // Both sides lacking the same artifact would compare clean.
    let dir = Scratch::new("manifest-read");
    let mut manifest = complete();
    entry(&mut manifest, "run/a").remove("hir");
    let path = dir.path().join("m.json");
    manifest.write(&path).expect("write the manifest");
    assert!(Manifest::read(&path).is_err());
    complete().write(&path).expect("write the manifest");
    assert_eq!(Manifest::read(&path).ok(), Some(complete()));
}

/// Whether `manifest`, written and read back, is accepted.
fn reads(manifest: &Manifest, name: &str) -> bool {
    let dir = Scratch::new(&format!("manifest-{name}"));
    let path = dir.path().join("m.json");
    manifest.write(&path).expect("write the manifest");
    Manifest::read(&path).is_ok()
}

#[test]
fn a_run_entry_with_the_artifacts_of_a_failure_is_rejected_on_read() {
    // The head of this change, with `run/semicolon_accepted` claiming to
    // fail, its module unparsed and only native diagnostics: an added
    // entry is compared as a whole, so only reading it can catch this.
    let mut manifest = complete();
    let mut add = |name: &str, set: &[(&str, &str)]| {
        manifest.entries.insert(name.to_string(), artifacts(set));
    };
    add("run/semicolon_terminators", &RUN);
    add("fail/semicolon_after_field", &FAIL);
    add("run/semicolon_accepted", &RUN);
    assert!(reads(&manifest, "accepted-ok"));
    entry(&mut manifest, "run/semicolon_accepted").clear();
    entry(&mut manifest, "run/semicolon_accepted").extend(artifacts(&FAIL));
    assert!(!reads(&manifest, "accepted-fails"));
}

#[test]
fn a_module_left_out_of_both_sides_is_rejected_on_read() {
    // `tests/run/modules_imports/main.ty:8-11` imports `geo.shapes`; a
    // manifest that dumps `main` alone would compare clean against another
    // that does the same.
    let mut manifest = complete();
    let mut imports = artifacts(&RUN);
    imports.extend(artifacts(&[
        ("modules", "geo.shapes\nmain"),
        ("ast geo.shapes", "Module"),
    ]));
    manifest
        .entries
        .insert("run/modules_imports".to_string(), imports);
    assert!(reads(&manifest, "imports-ok"));
    entry(&mut manifest, "run/modules_imports").remove("ast geo.shapes");
    assert!(!reads(&manifest, "imports-lost"));
}
