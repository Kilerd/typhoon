//! Checks of what is a case, and of the directory and the input it runs with.

use std::collections::BTreeMap;
use std::path::Path;

use libtest_mimic::{Failed, Trial};

use super::case::{Case, Kind, collect, sorted_entries};
use super::check;
use super::scratch::Scratch;

/// Registers the checks of the cases.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("cases/collect", collect_check),
        check("cases/working_dir", working_dir_check),
        check("stdin_file/symlinks", symlink_check),
    ]
}

/// Writes `files` below `root`.
pub(super) fn write_files(root: &Path, files: &[(&str, &str)]) -> std::io::Result<()> {
    for (name, text) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().unwrap_or(root))?;
        std::fs::write(path, text)?;
    }
    Ok(())
}

/// Every `.ty` file and every directory with a `main.ty` is a case, named after
/// it. One that cannot be read is a case that cannot pass.
fn collect_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-collect");
    let run = "# milestone: M1\n# expect: 1\n";
    write_files(
        scratch.path(),
        &[
            ("tests/run/b.ty", run),
            ("tests/run/a/main.ty", run),
            ("tests/run/a/other.ty", ""),
            ("tests/run/a.b.ty", run),
            ("tests/run/no_case/other.ty", run),
            ("tests/run/notes.md", ""),
            ("tests/fail/b.ty", "# error: no\n"),
            ("examples/hello.ty", run),
            ("tests/other/c.ty", run),
        ],
    )?;
    std::fs::write(scratch.join("examples/bytes.ty"), b"# expect: \xff\n")?;

    let cases = collect(scratch.path());
    let found: Vec<_> = cases
        .iter()
        .map(|case| (case.name.as_str(), case.kind, case.dir))
        .collect();
    let expected = [
        ("run/a", Kind::Run, true),
        ("run/a.b", Kind::Run, false),
        ("run/b", Kind::Run, false),
        ("examples/bytes", Kind::Run, false),
        ("examples/hello", Kind::Run, false),
        ("fail/b", Kind::Fail, false),
    ];
    if found != expected {
        return Err(Failed::from(format!(
            "expected {expected:?}, found {found:?}"
        )));
    }
    if cases[0].path != scratch.join("tests/run/a/main.ty") || cases[0].directives.expect != ["1"] {
        return Err(Failed::from(format!("wrong entry file: {:?}", cases[0])));
    }
    match cases[3].directives.malformed.as_slice() {
        [problem] if problem.contains("cannot read") => Ok(()),
        other => Err(Failed::from(format!("an unreadable file gave {other:?}"))),
    }
}

/// A directory case runs in a copy of all its files, a single-file case in an
/// empty directory.
fn working_dir_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-working-dir");
    let files = [
        ("main.ty", "main"),
        ("data/deep/in.txt", "in"),
        ("lib.c", "c"),
    ];
    write_files(&scratch.join("case"), &files)?;
    for (dir, wanted) in [(true, BTreeMap::from(files)), (false, BTreeMap::new())] {
        let path = scratch.join("case/main.ty");
        let case = Case::new("run/case".to_string(), path, Kind::Run, dir, "");
        let run = Scratch::new("golden-working-dir-run");
        let cwd = case.working_dir(&run)?;
        let mut found = BTreeMap::new();
        let mut pending = sorted_entries(&cwd);
        while let Some(path) = pending.pop() {
            if path.is_dir() {
                pending.extend(sorted_entries(&path));
            } else {
                let name = path.strip_prefix(&cwd)?.to_string_lossy().into_owned();
                found.insert(name, std::fs::read_to_string(&path)?);
            }
        }
        let same = found.len() == wanted.len()
            && wanted
                .iter()
                .all(|(name, text)| found.get(*name).is_some_and(|found| found == text));
        if !same || !cwd.is_dir() || !cwd.starts_with(run.path()) {
            return Err(Failed::from(format!("dir: {dir}: {cwd:?} has {found:?}")));
        }
    }
    Ok(())
}

/// `# stdin-file:` reads only from its case directory, through a symbolic link
/// too, and a run checks this itself rather than relying on the manifest check
/// (RFC-0006 §4.12 #1): a link to a file of the case is read; a link out of the
/// case directory is refused.
#[cfg(unix)]
fn symlink_check() -> Result<(), Failed> {
    use std::os::unix::fs::symlink;

    let scratch = Scratch::new("stdin-file");
    let dir = scratch.join("case");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("main.ty"), "fn main() {}\n")?;
    std::fs::write(dir.join("input.txt"), "inside\n")?;
    std::fs::write(scratch.join("secret.txt"), "outside\n")?;
    symlink(dir.join("input.txt"), dir.join("near.txt"))?;
    symlink(scratch.join("secret.txt"), dir.join("far.txt"))?;
    let case = |file: &str| {
        Case::new(
            "run/stdin_file".to_string(),
            dir.join("main.ty"),
            Kind::Run,
            true,
            &format!("# stdin-file: {file}\n"),
        )
    };

    let near = case("near.txt").stdin()?;
    if near != b"inside\n" {
        return Err(Failed::from(format!(
            "a link inside the case directory read {near:?}"
        )));
    }
    match case("far.txt").stdin() {
        Err(_) => Ok(()),
        Ok(bytes) => Err(Failed::from(format!(
            "a link out of the case directory read {:?}",
            String::from_utf8_lossy(&bytes)
        ))),
    }
}

/// Symbolic links need privileges on Windows; the check is the same code.
#[cfg(not(unix))]
fn symlink_check() -> Result<(), Failed> {
    Ok(())
}
