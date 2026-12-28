//! The runtime archive, `libtyphoon_runtime.a`, that every program links.
//!
//! It is a `staticlib`, so it cannot be a Cargo dependency of this crate and
//! Cargo will neither build nor rebuild it for us: without
//! `TYPHOON_RUNTIME_LIB` the harness runs `cargo build -p typhoon-runtime`, a
//! no-op when the archive is already current.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::Chars;

use libtest_mimic::{Failed, Trial};

use super::check;
use super::compiler::{RUNTIME_LIB, resolve_path};
use super::scratch::Scratch;

const FILE_NAME: &str = "libtyphoon_runtime.a";

/// The archive `path`, resolved like the path of the compiler.
pub(super) fn named(path: PathBuf, root: &Path) -> Result<PathBuf, String> {
    let path = resolve_path(path, root);
    if path.is_file() {
        return Ok(path);
    }
    Err(format!(
        "{RUNTIME_LIB} points at `{}`, which does not exist",
        path.display()
    ))
}

/// Builds the archive from the sources in the repository `root` and returns its
/// path. Where that is depends on settings of Cargo, such as
/// `CARGO_BUILD_TARGET`, so Cargo is asked for it.
pub(super) fn build(root: &Path) -> Result<PathBuf, String> {
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let built = Command::new(cargo)
        .args(["build", "--locked", "-p", "typhoon-runtime"])
        .arg("--message-format=json-render-diagnostics")
        // Where a relative `CARGO_TARGET_DIR` most likely starts.
        .current_dir(root)
        .output();
    match built {
        Ok(out) if out.status.success() => {
            let messages = String::from_utf8_lossy(&out.stdout);
            // Cargo leaves a few control characters out of what it writes.
            let archive = built_archive(&messages)?.filter(|path| path.is_file());
            archive.ok_or_else(|| {
                format!("`cargo build -p typhoon-runtime` made no {FILE_NAME}:\n{messages}")
            })
        }
        Ok(out) => Err(format!(
            "`cargo build -p typhoon-runtime` failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )),
        // Without a Cargo to run, an archive that is already there has to do.
        Err(err) if err.kind() == ErrorKind::NotFound => {
            let exe =
                std::env::current_exe().map_err(|err| format!("cannot find itself: {err}"))?;
            find(&exe)
        }
        Err(err) => Err(format!(
            "cannot run `cargo build -p typhoon-runtime`: {err}"
        )),
    }
}

/// The path of the archive in the JSON `messages` of Cargo, one to a line: in
/// that of the crate, which comes for an archive that was up to date as well,
/// it is a string of the list `filenames`.
fn built_archive(messages: &str) -> Result<Option<PathBuf>, String> {
    let artifacts = messages
        .lines()
        .filter(|line| line.contains(r#""reason":"compiler-artifact""#));
    for line in artifacts {
        let Some((_, names)) = line.split_once(r#""filenames":["#) else {
            continue;
        };
        let names = json_strings(names)
            .map_err(|err| format!("cannot read this message of Cargo: {err}\n{line}"))?;
        let mut paths = names.into_iter().map(PathBuf::from);
        let archive = paths.find(|path| path.file_name() == Some(OsStr::new(FILE_NAME)));
        if archive.is_some() {
            return Ok(archive);
        }
    }
    Ok(None)
}

/// The strings of a JSON list without any blanks, as Cargo writes it, from the
/// text after its `[`.
fn json_strings(list: &str) -> Result<Vec<String>, String> {
    let mut strings = Vec::new();
    if list.starts_with(']') {
        return Ok(strings);
    }
    let mut chars = list.chars();
    loop {
        if chars.next() != Some('"') {
            return Err("a list has something else than strings".to_string());
        }
        strings.push(json_string(&mut chars)?);
        match chars.next() {
            Some(',') => {}
            Some(']') => return Ok(strings),
            _ => return Err("a list is not closed".to_string()),
        }
    }
}

/// The text of a JSON string, from its `chars` after the opening quote through
/// the closing one.
fn json_string(chars: &mut Chars) -> Result<String, String> {
    let mut string = String::new();
    loop {
        match chars.next() {
            None => return Err("a string is not closed".to_string()),
            Some('"') => return Ok(string),
            Some('\\') => string.push(json_escape(chars)?),
            Some(c) if c < ' ' => return Err(format!("a string has a bare {c:?}")),
            Some(c) => string.push(c),
        }
    }
}

/// The character that an escape in a JSON string stands for (RFC 8259, section
/// 7), from the `chars` after its `\`.
fn json_escape(chars: &mut Chars) -> Result<char, String> {
    let rest = chars.as_str();
    let decoded = match chars.next() {
        Some(c @ ('"' | '\\' | '/')) => Some(c),
        Some('b') => Some('\u{8}'),
        Some('f') => Some('\u{c}'),
        Some('n') => Some('\n'),
        Some('r') => Some('\r'),
        Some('t') => Some('\t'),
        Some('u') => utf16_escape(chars),
        _ => None,
    };
    decoded.ok_or_else(|| {
        // As long as the longest one.
        let escape: String = rest.chars().take(11).collect();
        format!("a string has a wrong escape at `\\{escape}`")
    })
}

/// The character of a `\uXXXX`, or of two that are a surrogate pair, from the
/// `chars` after the first `\u`.
fn utf16_escape(chars: &mut Chars) -> Option<char> {
    let mut units = vec![utf16_unit(chars)?];
    if (0xD800..0xDC00).contains(&units[0]) {
        *chars = chars.as_str().strip_prefix("\\u")?.chars();
        units.push(utf16_unit(chars)?);
    }
    char::decode_utf16(units).next()?.ok()
}

/// The number that the next four `chars` are in hexadecimal.
fn utf16_unit(chars: &mut Chars) -> Option<u16> {
    let mut unit = 0;
    for _ in 0..4 {
        unit = unit << 4 | u16::try_from(chars.next()?.to_digit(16)?).ok()?;
    }
    Some(unit)
}

/// Finds an archive that is already there for the test `exe`: next to it, or
/// where Cargo puts what it builds along with a test, which itself is in
/// `<profile>/deps/`, or since Cargo 1.100 in
/// `<profile>/build/<package>/<hash>/out/`. The `<profile>` is a directory such
/// as `target/debug`, or `target/<triple>/debug` for a given target. The other
/// one of `debug` and `release` comes last.
fn find(exe: &Path) -> Result<PathBuf, String> {
    let above = |levels| exe.ancestors().nth(levels);
    let is_named = |levels, name| above(levels).and_then(Path::file_name) == Some(OsStr::new(name));
    // Any directory further up may have the name `build` as well.
    let profile = if is_named(1, "out") && is_named(4, "build") {
        above(5)
    } else {
        above(2)
    };
    let target = profile.and_then(Path::parent);
    let candidates: Vec<PathBuf> = [above(1), profile]
        .into_iter()
        .flatten()
        .map(Path::to_path_buf)
        .chain(
            target
                .into_iter()
                .flat_map(|dir| [dir.join("debug"), dir.join("release")]),
        )
        .map(|dir| dir.join(FILE_NAME))
        .collect();
    let found = candidates.iter().find(|path| path.is_file()).cloned();
    found.ok_or_else(|| {
        let searched: Vec<String> = candidates.iter().map(|p| p.display().to_string()).collect();
        format!(
            "cannot find the Typhoon runtime {FILE_NAME}, nor Cargo to build it\n\
             searched: {}\n\
             help: set {RUNTIME_LIB} to the archive",
            searched.join(", ")
        )
    })
}

/// Registers the checks of this module.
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
