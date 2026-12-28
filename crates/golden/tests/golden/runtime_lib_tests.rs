//! Checks of how the runtime archive is found. They build none.

use std::path::Path;

use libtest_mimic::{Failed, Trial};

use super::check;
use super::compiler::RUNTIME_LIB;
use super::runtime_lib::{FILE_NAME, built_archive, find, json_strings, named};
use super::scratch::Scratch;

/// Registers the checks of the runtime archive.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("runtime_lib/setting", setting_check),
        check("runtime_lib/built", built_check),
        check("runtime_lib/escapes", escapes_check),
        check("runtime_lib/search", search_check),
    ]
}

/// The setting may start at the repository root, and has to name a file.
fn setting_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-runtime-setting");
    let lib = scratch.join(FILE_NAME);
    std::fs::create_dir_all(scratch.join("lib"))?;
    std::fs::write(&lib, "")?;
    std::fs::write(scratch.join("lib").join(FILE_NAME), "")?;

    let relative = Path::new("lib").join(FILE_NAME);
    for (setting, wanted) in [
        (lib.clone(), &lib),
        (relative.clone(), &scratch.join(&relative.to_string_lossy())),
    ] {
        let found = named(setting, scratch.path())?;
        if found.canonicalize()? != wanted.canonicalize()? {
            return Err(Failed::from(format!("found {found:?}, not {wanted:?}")));
        }
    }
    for missing in [scratch.join("none.a"), scratch.join("lib")] {
        match named(missing.clone(), scratch.path()) {
            Err(err) if err.contains(RUNTIME_LIB) && err.contains("does not exist") => {}
            other => {
                return Err(Failed::from(format!("{missing:?} gave {other:?}")));
            }
        }
    }
    Ok(())
}

/// The path is the one that Cargo gives for the runtime itself, wherever that
/// is, and not that of a file with another name.
fn built_check() -> Result<(), Failed> {
    let artifact = |names: &str| {
        format!(
            r#"{{"reason":"compiler-artifact","target":{{"kind":["staticlib"]}},"filenames":[{names}],"executable":null,"fresh":true}}"#
        )
    };
    let libm = artifact(r#""/t/debug/deps/liblibm-1.rlib","/t/debug/deps/liblibm-1.rmeta""#);
    let script = r#"{"reason":"build-script-executed","linked_libs":[],"out_dir":"/t/libtyphoon_runtime.a"}"#;
    let finished = r#"{"reason":"build-finished","success":true}"#;
    for (names, wanted) in [
        (
            r#""/t/debug/libtyphoon_runtime.a""#,
            Some("/t/debug/libtyphoon_runtime.a"),
        ),
        // With `CARGO_BUILD_TARGET`, and after the file of another crate type.
        (
            r#""/t/x86_64-unknown-linux-gnu/debug/libtyphoon_runtime.rlib","/t/x86_64-unknown-linux-gnu/debug/libtyphoon_runtime.a""#,
            Some("/t/x86_64-unknown-linux-gnu/debug/libtyphoon_runtime.a"),
        ),
        // The brackets, quotes and commas of a path are not those of the list.
        (
            r#""/a \"b\" [é],\\c/libtyphoon_runtime.a""#,
            Some(r#"/a "b" [é],\c/libtyphoon_runtime.a"#),
        ),
        (
            r#""/a\tb/libtyphoon_runtime.a""#,
            Some("/a\tb/libtyphoon_runtime.a"),
        ),
        (r#""/t/debug/libtyphoon_runtime.a.d""#, None),
        ("", None),
    ] {
        let messages = [&libm, script, &artifact(names), finished].join("\n");
        let found = built_archive(&messages)?;
        if found.as_deref() != wanted.map(Path::new) {
            return Err(Failed::from(format!(
                "{names}: expected {wanted:?}, found {found:?}"
            )));
        }
    }
    Ok(())
}

/// Every escape is decoded; a wrong one, or a list that is cut off, is an error
/// and not another path.
fn escapes_check() -> Result<(), Failed> {
    for (list, expected) in [
        (r#"]"#, &[] as &[&str]),
        (r#""a","","b"]"#, &["a", "", "b"]),
        (r#""\"\\\/\b\f\n\r\t"]"#, &["\"\\/\u{8}\u{c}\n\r\t"]),
        (r#""\\t\\u0041"]"#, &[r"\t\u0041"]),
        (r#""\u0001\u00e9\u00E9\uffff1"]"#, &["\u{1}éé\u{ffff}1"]),
        (r#""\ud83d\ude00\uDBFF\uDFFF"]"#, &["\u{1f600}\u{10ffff}"]),
        (
            r#""\ud7ff\ue000","é\u007f"]"#,
            &["\u{d7ff}\u{e000}", "é\u{7f}"],
        ),
    ] {
        let found = json_strings(list)?;
        if found != expected {
            return Err(Failed::from(format!(
                "{list}: expected {expected:?}, found {found:?}"
            )));
        }
    }
    let escape = "wrong escape at `\\";
    for (list, problem) in [
        (r#""a\x41"]"#, escape),
        (r#""\U0041"]"#, escape),
        (r#""\'"]"#, escape),
        (r#""\0"]"#, escape),
        (r#""\"#, escape),
        (r#""\u"]"#, escape),
        (r#""\u004"]"#, escape),
        (r#""\u00g1"]"#, escape),
        (r#""\u+041"]"#, escape),
        // Half of a surrogate pair, or two that are none.
        (r#""\ud83d"]"#, escape),
        (r#""\ude00"]"#, escape),
        (r#""\ud83dude00"]"#, escape),
        (r#""\ud83d\n"]"#, escape),
        (r#""\ud83d\u0041"]"#, escape),
        (r#""\ud83d\ud83d"]"#, escape),
        ("\"a\tb\"]", r"a bare '\t'"),
        (r#""a"#, "a string is not closed"),
        (r#""a\""#, "a string is not closed"),
        (r#""a""#, "a list is not closed"),
        (r#""a" "b"]"#, "a list is not closed"),
        (r#""a",]"#, "something else than strings"),
        ("", "something else than strings"),
        ("null]", "something else than strings"),
    ] {
        match json_strings(list) {
            Err(err) if err.contains(problem) => {}
            other => {
                return Err(Failed::from(format!(
                    "{list}: expected {problem:?}, found {other:?}"
                )));
            }
        }
    }
    // The error says which message it is about.
    let message = r#"{"reason":"compiler-artifact","filenames":["/t\x/libtyphoon_runtime.a"]}"#;
    match built_archive(message) {
        Err(err) if err.contains(message) && err.contains(escape) => Ok(()),
        other => Err(Failed::from(format!("{message} gave {other:?}"))),
    }
}

/// Without Cargo, the archive is found from where any version of it puts the
/// test, also for a given target; the one of the same profile comes first.
fn search_check() -> Result<(), Failed> {
    let triple = "target/x86_64-unknown-linux-gnu";
    for (exe, places) in [
        (
            "target/debug/deps/golden-1".to_string(),
            ["target/debug/deps", "target/debug", "target/release"].map(String::from),
        ),
        (
            "target/release/build/golden/1/out/golden-1".to_string(),
            [
                "target/release/build/golden/1/out",
                "target/release",
                "target/debug",
            ]
            .map(String::from),
        ),
        // A `build` further up is not the one of the profile.
        (
            "build/target/debug/deps/golden-1".to_string(),
            ["debug/deps", "debug", "release"].map(|dir| format!("build/target/{dir}")),
        ),
        (
            "build/t/ci/deps/golden-1".to_string(),
            ["build/t/ci/deps", "build/t/ci", "build/t/debug"].map(String::from),
        ),
        (
            "build/t/ci/bin/golden-1".to_string(),
            ["build/t/ci/bin", "build/t/ci", "build/t/debug"].map(String::from),
        ),
        (
            "t/ci/a/out/golden-1".to_string(),
            ["t/ci/a/out", "t/ci/a", "t/ci/release"].map(String::from),
        ),
        (
            format!("{triple}/debug/deps/golden-1"),
            ["debug/deps", "debug", "release"].map(|dir| format!("{triple}/{dir}")),
        ),
        (
            format!("{triple}/debug/build/golden/1/out/golden-1"),
            ["debug/build/golden/1/out", "debug", "release"].map(|dir| format!("{triple}/{dir}")),
        ),
    ] {
        let scratch = Scratch::new("golden-runtime-search");
        let exe = scratch.join(&exe);
        match find(&exe) {
            Err(err) if err.contains("cannot find") && err.contains(RUNTIME_LIB) => {}
            other => return Err(Failed::from(format!("no archive gave {other:?}"))),
        }
        // From the last place to look to the first.
        for place in places.iter().rev() {
            let lib = scratch.join(place).join(FILE_NAME);
            std::fs::create_dir_all(scratch.join(place))?;
            std::fs::write(&lib, "")?;
            let found = find(&exe)?;
            if found != lib {
                return Err(Failed::from(format!("expected {lib:?}, found {found:?}")));
            }
        }
    }
    Ok(())
}
