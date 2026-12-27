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
            built_archive(&messages).ok_or_else(|| {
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
fn built_archive(messages: &str) -> Option<PathBuf> {
    messages
        .lines()
        .filter(|line| line.contains(r#""reason":"compiler-artifact""#))
        .filter_map(|line| line.split_once(r#""filenames":["#))
        .flat_map(|(_, names)| json_strings(names))
        .map(PathBuf::from)
        .find(|path| path.file_name() == Some(OsStr::new(FILE_NAME)))
}

/// The strings of a JSON list, from the text after its `[`. Of the escapes
/// only those of `"` and `\` are decoded; Cargo writes any other character of
/// a path as it is, but for control characters.
fn json_strings(list: &str) -> Vec<String> {
    let mut strings = Vec::new();
    let mut chars = list.chars();
    while chars.next() == Some('"') {
        let mut string = String::new();
        loop {
            match chars.next() {
                None => return strings,
                Some('"') => break,
                Some('\\') => string.extend(chars.next()),
                Some(c) => string.push(c),
            }
        }
        strings.push(string);
        // A comma, or the end of the list.
        chars.next();
    }
    strings
}

/// Finds an archive that is already there for the test `exe`: next to it, or
/// where Cargo puts what it builds along with a test, which itself is in
/// `<profile>/deps/`, or since Cargo 1.100 in
/// `<profile>/build/<package>/<hash>/out/`. The `<profile>` is a directory such
/// as `target/debug`, or `target/<triple>/debug` for a given target. The other
/// one of `debug` and `release` comes last.
fn find(exe: &Path) -> Result<PathBuf, String> {
    let above = |levels| exe.ancestors().nth(levels);
    let profile = match above(4) {
        Some(build) if build.file_name() == Some(OsStr::new("build")) => above(5),
        _ => above(2),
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
        (
            r#""/a \"b\" [é],\\c/libtyphoon_runtime.a""#,
            Some(r#"/a "b" [é],\c/libtyphoon_runtime.a"#),
        ),
        (r#""/t/debug/libtyphoon_runtime.a.d""#, None),
        (r#""/t/debug/libtyphoon_runtime.a"#, None),
        ("", None),
    ] {
        let messages = [&libm, script, &artifact(names), finished].join("\n");
        let found = built_archive(&messages);
        if found.as_deref() != wanted.map(Path::new) {
            return Err(Failed::from(format!(
                "{names}: expected {wanted:?}, found {found:?}"
            )));
        }
    }
    Ok(())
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
