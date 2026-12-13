//! Tests that `# stdin-file:` reads only from its case directory, through a
//! symbolic link too, and that a run checks this itself rather than relying
//! on the manifest check (RFC-0006 §4.12 #1).

use libtest_mimic::{Failed, Trial};

/// Registers the `# stdin-file:` meta-tests.
pub(crate) fn trials() -> Vec<Trial> {
    vec![Trial::test("harness/stdin_file/symlinks", symlink_check).with_kind("golden")]
}

/// A link to a file of the case is read; a link out of the case directory
/// is refused by the run.
#[cfg(unix)]
fn symlink_check() -> Result<(), Failed> {
    use std::os::unix::fs::symlink;

    use super::common::Scratch;
    use super::directives::Directives;
    use super::{Case, Kind};

    let scratch = Scratch::new("stdin-file");
    let dir = scratch.join("case");
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("main.ty"), "fn main() {}\n")?;
    std::fs::write(dir.join("input.txt"), "inside\n")?;
    std::fs::write(scratch.join("secret.txt"), "outside\n")?;
    symlink(dir.join("input.txt"), dir.join("near.txt"))?;
    symlink(scratch.join("secret.txt"), dir.join("far.txt"))?;
    let case = |file: &str| Case {
        name: "run/stdin_file".to_string(),
        path: dir.join("main.ty"),
        kind: Kind::Run,
        directives: Directives {
            stdin_files: vec![file.to_string()],
            ..Directives::default()
        },
        dir: true,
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
