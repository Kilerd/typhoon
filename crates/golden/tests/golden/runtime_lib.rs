//! The runtime archive, `libtyphoon_runtime.a`, that every program links.
//!
//! It is a `staticlib`, so it cannot be a Cargo dependency of this crate and
//! Cargo will neither build nor rebuild it for us: without
//! `TYPHOON_RUNTIME_LIB` the harness runs `cargo build -p typhoon-runtime`, a
//! no-op when the archive is already current.

use std::ffi::OsStr;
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

/// Builds the archive from the sources in the repository `root`, into the
/// target directory of this test, and returns its path.
pub(super) fn build(root: &Path) -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|err| format!("cannot find this test: {err}"))?;
    let target = target_dir(&exe).ok_or_else(|| {
        format!(
            "{} is not in a target directory of Cargo; set {RUNTIME_LIB} to the runtime archive",
            exe.display()
        )
    })?;
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let built = Command::new(cargo)
        .args(["build", "--locked", "-p", "typhoon-runtime"])
        .arg("--manifest-path")
        .arg(root.join("Cargo.toml"))
        .arg("--target-dir")
        .arg(target)
        .output();
    match built {
        Ok(out) if !out.status.success() => Err(format!(
            "`cargo build -p typhoon-runtime` failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        )),
        // Without a Cargo to run, whatever archive is there has to do.
        _ => find(target),
    }
}

/// The target directory that Cargo put the test `exe` in: the test is in
/// `<target>/<profile>/deps/`, or since Cargo 1.100 in
/// `<target>/<profile>/build/<package>/<hash>/out/`.
fn target_dir(exe: &Path) -> Option<&Path> {
    [(1, "deps"), (4, "build")]
        .iter()
        .filter_map(|&(up, name)| Some((exe.ancestors().nth(up)?, name)))
        .find(|(dir, name)| dir.file_name() == Some(OsStr::new(name)))
        .and_then(|(dir, _)| dir.parent()?.parent())
}

/// Finds the archive in `target`. The one of [`build`] comes first: the one of
/// a release build may be older than its source.
fn find(target: &Path) -> Result<PathBuf, String> {
    let [debug, release] = ["debug", "release"].map(|profile| target.join(profile).join(FILE_NAME));
    if debug.is_file() {
        Ok(debug)
    } else if release.is_file() {
        Ok(release)
    } else {
        Err(format!(
            "cannot find the Typhoon runtime: neither {} nor {} exists\n\
             help: run `cargo build -p typhoon-runtime`, or set {RUNTIME_LIB} to the archive",
            debug.display(),
            release.display()
        ))
    }
}

/// Registers the checks of this module.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("runtime_lib/setting", setting_check),
        check("runtime_lib/target_dir", target_dir_check),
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

/// Both layouts of Cargo are known, for any profile, and nothing else is.
fn target_dir_check() -> Result<(), Failed> {
    for (exe, wanted) in [
        ("/r/target/debug/deps/golden-1", Some("/r/target")),
        (
            "/r/target/debug/build/golden/1/out/golden-1",
            Some("/r/target"),
        ),
        ("/build/t/ci/deps/golden-1", Some("/build/t")),
        ("/r/target/debug/golden", None),
        ("/r/build/debug/x/golden", None),
        ("/golden", None),
    ] {
        let found = target_dir(Path::new(exe));
        if found != wanted.map(Path::new) {
            return Err(Failed::from(format!(
                "{exe}: expected {wanted:?}, found {found:?}"
            )));
        }
    }
    Ok(())
}

/// The archive that was just built is preferred to that of a release build.
fn search_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-runtime-search");
    match find(scratch.path()) {
        Err(err)
            if err.contains("cargo build -p typhoon-runtime")
                && ["debug", "release"]
                    .iter()
                    .all(|profile| err.contains(&*scratch.join(profile).to_string_lossy())) => {}
        other => return Err(Failed::from(format!("no archive gave {other:?}"))),
    }
    for profile in ["release", "debug"] {
        let lib = scratch.join(profile).join(FILE_NAME);
        std::fs::create_dir_all(scratch.join(profile))?;
        std::fs::write(&lib, "")?;
        let found = find(scratch.path())?;
        if found != lib {
            return Err(Failed::from(format!("expected {lib:?}, found {found:?}")));
        }
    }
    Ok(())
}
