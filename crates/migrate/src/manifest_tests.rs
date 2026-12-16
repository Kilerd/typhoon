use std::collections::BTreeMap;

use super::{FORMAT, Manifest, directives, entries, normalized_ast, strip_spans};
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
fn a_semicolon_leaves_the_normalized_ast_unchanged() {
    let old = normalized_ast("fn main() {\n    let x = 1\n    print(x)\n}\n");
    let new = normalized_ast("fn main() {\n    let x = 1;\n    print(x);\n}\n");
    assert_eq!(old, new);
    assert!(old.contains("FnDecl `main`"), "{old}");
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

/// A scratch repository with the three directories of golden cases.
fn golden_tree(name: &str) -> Scratch {
    let dir = Scratch::new(&format!("manifest-{name}"));
    for sub in ["tests/run", "tests/fail", "examples"] {
        std::fs::create_dir_all(dir.join(sub)).expect("create a directory");
    }
    dir
}

fn write(dir: &Scratch, rel: &str) {
    let path = dir.join(rel);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("create a directory");
    }
    std::fs::write(path, "fn main() {}\n").expect("write a case");
}

#[test]
fn cases_are_named_as_the_golden_harness_names_them() {
    let dir = golden_tree("names");
    write(&dir, "tests/run/a.one/main.ty");
    write(&dir, "tests/run/a.two/main.ty");
    write(&dir, "tests/run/b.ty");
    let found = entries(dir.path()).expect("the cases are listed");
    let names: Vec<&str> = found.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["run/a.one", "run/a.two", "run/b"]);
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

const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn artifacts(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

/// A complete manifest of one `run` entry, one native-only `run` entry,
/// one `fail` entry, and one `build` entry that compiles natively only.
fn complete() -> Manifest {
    let runtimes = [
        typhoon_driver::wasm::RUNTIME_WASM_NAME,
        typhoon_driver::toolchain::RUNTIME_LIB_NAME,
    ];
    let module = ("ast main", "Module");
    let run = [
        ("expect", "run"),
        ("directives", ""),
        module,
        ("hir", "h"),
        ("native ir", "ir"),
        ("wasm sha256", HASH),
    ];
    let native_only = [
        ("expect", "run"),
        ("directives", "# wasm: error unsupported"),
        module,
        ("hir", "h"),
        ("native ir", "ir"),
        ("wasm diagnostics", "error: unsupported"),
    ];
    let fail = [
        ("expect", "fail"),
        ("directives", "# error: x"),
        ("ast main", "<does not parse>"),
        ("native diagnostics", "error: x"),
    ];
    let build = [
        ("expect", "build"),
        ("directives", ""),
        module,
        ("hir", "h"),
        ("native ir", "ir"),
        ("wasm diagnostics", "error: no sockets"),
    ];
    Manifest {
        format: FORMAT,
        runtimes: runtimes
            .iter()
            .map(|n| (n.to_string(), HASH.to_string()))
            .collect(),
        entries: [
            ("run/a", artifacts(&run)),
            ("run/ffi", artifacts(&native_only)),
            ("fail/b", artifacts(&fail)),
            ("site/server", artifacts(&build)),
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
    let broken: [(&str, Break); 7] = [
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
