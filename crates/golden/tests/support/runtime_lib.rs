//! The runtime archive, `libtyphoon_runtime.a`, that every program links.
//!
//! It is a `staticlib`, so it cannot be a Cargo dependency of this crate and
//! Cargo will neither build nor rebuild it for us: without
//! `TYPHOON_RUNTIME_LIB` these tests run `cargo build -p typhoon-runtime`, a
//! no-op when the archive is already current.

use std::ffi::OsStr;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::str::Chars;

use super::compiler::{RUNTIME_LIB, resolve_path};

pub(super) const FILE_NAME: &str = "libtyphoon_runtime.a";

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
pub(super) fn built_archive(messages: &str) -> Result<Option<PathBuf>, String> {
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
pub(super) fn json_strings(list: &str) -> Result<Vec<String>, String> {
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
pub(super) fn find(exe: &Path) -> Result<PathBuf, String> {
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
