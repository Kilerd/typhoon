//! Locating the external pieces of the toolchain.
//!
//! Every lookup can be overridden with an environment variable, which is what
//! CI and packagers use:
//!
//! | variable | overrides |
//! |---|---|
//! | `TYPHOON_CLANG` | the `clang` used to optimise and link `.ll` files |
//! | `TYPHOON_RUNTIME_LIB` | the path of `libtyphoon_runtime.a` |
//! | `TYPHOON_GC_LIB_DIR` | the directory holding static Boehm GC (`libgc.a`) |

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;

use crate::DriverError;

/// File name of the Typhoon runtime archive produced by `cargo build`.
pub const RUNTIME_LIB_NAME: &str = "libtyphoon_runtime.a";

/// File name of the static Boehm GC archive linked into native executables.
pub const GC_STATIC_LIB_NAME: &str = "libgc.a";

/// Reads an environment variable, treating an empty value as unset.
fn env_var(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The `clang` executable used for optimisation and linking.
///
/// `TYPHOON_CLANG` wins; otherwise `clang` is resolved through `PATH` by the
/// operating system when the process is spawned.
pub fn clang() -> PathBuf {
    env_var("TYPHOON_CLANG").map_or_else(|| PathBuf::from("clang"), PathBuf::from)
}

/// Locates `libtyphoon_runtime.a`.
///
/// Search order:
///
/// 1. `TYPHOON_RUNTIME_LIB` (must exist, otherwise an error is reported);
/// 2. next to the running executable — `target/debug/typhoon`;
/// 3. its parent directory — `target/debug/deps/<test-binary>`;
/// 4. the profile directory above Cargo's `build/<pkg>/<hash>/out/<test-binary>`
///    layout used by Cargo 1.100+.
pub fn runtime_lib() -> Result<PathBuf, DriverError> {
    resolve_runtime_lib(
        env_var("TYPHOON_RUNTIME_LIB").as_deref(),
        std::env::current_exe().ok(),
    )
}

/// The pure core of [`runtime_lib`], parameterised over the environment so it
/// can be tested without mutating process-global state.
pub(crate) fn resolve_runtime_lib(
    explicit: Option<&str>,
    current_exe: Option<PathBuf>,
) -> Result<PathBuf, DriverError> {
    if let Some(explicit) = explicit {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Ok(path);
        }
        return Err(DriverError::Toolchain(format!(
            "TYPHOON_RUNTIME_LIB points at `{}`, which does not exist",
            path.display()
        )));
    }

    let mut searched = Vec::new();
    if let Some(exe) = current_exe {
        let dir = exe.parent().map(Path::to_path_buf);
        let parent = dir.as_deref().and_then(Path::parent).map(Path::to_path_buf);
        // Cargo 1.100+ places test binaries in `<profile>/build/<pkg>/<hash>/out/<bin>`.
        let cargo_profile = exe
            .ancestors()
            .nth(4)
            .filter(|p| p.file_name().and_then(|n| n.to_str()) == Some("build"))
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        for candidate in [dir, parent, cargo_profile].into_iter().flatten() {
            let lib = candidate.join(RUNTIME_LIB_NAME);
            if lib.is_file() {
                return Ok(lib);
            }
            searched.push(lib);
        }
    }

    Err(DriverError::Toolchain(format!(
        "cannot find the Typhoon runtime `{RUNTIME_LIB_NAME}`\n\
         searched: {}\n\
         help: run `cargo build -p typhoon-runtime`, or set TYPHOON_RUNTIME_LIB to the archive",
        searched
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join(", ")
    )))
}

/// Directories searched for `libgc.a` when `TYPHOON_GC_LIB_DIR` is unset.
const GC_FALLBACK_DIRS: &[&str] = &[
    "/opt/homebrew/opt/bdw-gc/lib",
    "/opt/homebrew/lib",
    "/usr/local/opt/bdw-gc/lib",
    "/usr/local/lib",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/usr/lib64",
    "/usr/lib",
];

fn static_libgc_path(dir: &Path) -> Option<PathBuf> {
    let archive = dir.join(GC_STATIC_LIB_NAME);
    archive.is_file().then_some(archive)
}

/// Cached result of `brew --prefix bdw-gc`; `brew` is only invoked lazily as a
/// last resort when fixed library directories do not contain `libgc.a`.
fn brew_gc_static_lib() -> Option<&'static Path> {
    static CACHE: OnceLock<Option<PathBuf>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let out = Command::new("brew")
                .args(["--prefix", "bdw-gc"])
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let prefix = String::from_utf8(out.stdout).ok()?;
            let dir = PathBuf::from(prefix.trim()).join("lib");
            static_libgc_path(&dir)
        })
        .as_deref()
}

/// Locates the static Boehm GC archive (`libgc.a`).
///
/// Search order:
///
/// 1. `TYPHOON_GC_LIB_DIR` (must be a directory containing `libgc.a`);
/// 2. the usual Homebrew and system library directories;
/// 3. `brew --prefix bdw-gc`, invoked lazily only if none of the fixed
///    directories contain `libgc.a`.
pub fn gc_static_lib() -> Result<PathBuf, DriverError> {
    resolve_gc_static_lib(
        env_var("TYPHOON_GC_LIB_DIR").as_deref(),
        GC_FALLBACK_DIRS,
        || brew_gc_static_lib().map(Path::to_path_buf),
    )
}

/// Locates the directory containing the static Boehm GC archive (`libgc.a`).
pub fn gc_lib_dir() -> Result<PathBuf, DriverError> {
    let archive = gc_static_lib()?;
    archive.parent().map(Path::to_path_buf).ok_or_else(|| {
        DriverError::Toolchain(format!(
            "resolved Boehm GC archive `{}` has no parent directory",
            archive.display()
        ))
    })
}

/// The pure core of [`gc_static_lib`], parameterised over the environment and
/// Homebrew lookup so it can be tested without mutating process-global state or
/// spawning subprocesses.
pub(crate) fn resolve_gc_static_lib<P, F>(
    explicit: Option<&str>,
    fallback_dirs: &[P],
    brew: F,
) -> Result<PathBuf, DriverError>
where
    P: AsRef<Path>,
    F: FnOnce() -> Option<PathBuf>,
{
    if let Some(explicit) = explicit {
        let dir = PathBuf::from(explicit);
        if !dir.is_dir() {
            return Err(DriverError::Toolchain(format!(
                "TYPHOON_GC_LIB_DIR points at `{}`, which is not a directory",
                dir.display()
            )));
        }
        return static_libgc_path(&dir).ok_or_else(|| {
            DriverError::Toolchain(format!(
                "TYPHOON_GC_LIB_DIR points at `{}`, which does not contain `{GC_STATIC_LIB_NAME}`\n\
                 help: install the static Boehm GC archive (`brew install bdw-gc` / \
                 `apt-get install libgc-dev`), or set TYPHOON_GC_LIB_DIR to the directory \
                 containing {GC_STATIC_LIB_NAME}",
                dir.display()
            ))
        });
    }

    for candidate in fallback_dirs {
        if let Some(archive) = static_libgc_path(candidate.as_ref()) {
            return Ok(archive);
        }
    }

    if let Some(archive) = brew() {
        return Ok(archive);
    }

    let searched = fallback_dirs
        .iter()
        .map(|d| d.as_ref().display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(DriverError::Toolchain(format!(
        "cannot find the static Boehm GC archive `{GC_STATIC_LIB_NAME}`\n\
         searched: {searched}\n\
         help: install it (`brew install bdw-gc` / `apt-get install libgc-dev`), \
         or set TYPHOON_GC_LIB_DIR to the directory containing {GC_STATIC_LIB_NAME}"
    )))
}

/// The platform libraries that `libtyphoon_runtime.a` needs at the final link.
///
/// Obtained from `cargo rustc -p typhoon-runtime --lib -- --print
/// native-static-libs`; `libgc.a` is passed explicitly as a static archive by
/// [`crate::link_ll`].
pub fn native_static_libs() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        // native-static-libs: -lSystem -lc -lm -lgc
        &["-lSystem", "-lc", "-lm"]
    } else if cfg!(target_os = "linux") {
        &[
            "-lgcc_s",
            "-lutil",
            "-lrt",
            "-lpthread",
            "-lm",
            "-ldl",
            "-lc",
        ]
    } else {
        &[]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_runtime_lib_must_exist() {
        let err = resolve_runtime_lib(Some("/definitely/not/here.a"), None).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("/definitely/not/here.a"), "{msg}");
        assert!(msg.contains("TYPHOON_RUNTIME_LIB"), "{msg}");
    }

    #[test]
    fn explicit_runtime_lib_is_used_verbatim() {
        let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
        let lib = dir.path().join(RUNTIME_LIB_NAME);
        std::fs::write(&lib, b"!<arch>\n").unwrap();
        let found = resolve_runtime_lib(Some(lib.to_str().unwrap()), None).unwrap();
        assert_eq!(found, lib);
    }

    #[test]
    fn runtime_lib_is_found_next_to_the_executable() {
        let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
        let lib = dir.path().join(RUNTIME_LIB_NAME);
        std::fs::write(&lib, b"!<arch>\n").unwrap();
        let fake_exe = dir.path().join("typhoon");
        assert_eq!(resolve_runtime_lib(None, Some(fake_exe)).unwrap(), lib);
    }

    #[test]
    fn runtime_lib_is_found_one_directory_up() {
        // This is the `target/debug/deps/<test-binary>` layout.
        let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
        let lib = dir.path().join(RUNTIME_LIB_NAME);
        std::fs::write(&lib, b"!<arch>\n").unwrap();
        let deps = dir.path().join("deps");
        std::fs::create_dir_all(&deps).unwrap();
        assert_eq!(
            resolve_runtime_lib(None, Some(deps.join("golden-abc123"))).unwrap(),
            lib
        );
    }

    #[test]
    fn runtime_lib_is_found_under_cargo_build_out_layout() {
        // Cargo 1.100+ `target/debug/build/<pkg>/<hash>/out/<test-binary>` layout.
        let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
        let lib = dir.path().join(RUNTIME_LIB_NAME);
        std::fs::write(&lib, b"!<arch>\n").unwrap();
        let out_dir = dir.path().join("build/typhoon-driver/abc123/out");
        std::fs::create_dir_all(&out_dir).unwrap();
        assert_eq!(
            resolve_runtime_lib(None, Some(out_dir.join("golden-abc123"))).unwrap(),
            lib
        );
    }

    #[test]
    fn missing_runtime_lib_message_is_actionable() {
        let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
        let err = resolve_runtime_lib(None, Some(dir.path().join("deps/t"))).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("cargo build -p typhoon-runtime"), "{msg}");
        assert!(msg.contains("TYPHOON_RUNTIME_LIB"), "{msg}");
    }

    #[test]
    fn explicit_gc_dir_must_be_a_directory() {
        let err = resolve_gc_static_lib(Some("/definitely/not/a/dir"), &[] as &[&Path], || {
            panic!("brew must not be called when TYPHOON_GC_LIB_DIR is set")
        })
        .unwrap_err();
        assert!(err.to_string().contains("TYPHOON_GC_LIB_DIR"), "{err}");
    }

    #[test]
    fn explicit_gc_dir_must_contain_static_archive() {
        let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
        // A shared library alone is not sufficient for static linking.
        std::fs::write(dir.path().join("libgc.so"), b"").unwrap();
        let err =
            resolve_gc_static_lib(Some(dir.path().to_str().unwrap()), &[] as &[&Path], || {
                panic!("brew must not be called when TYPHOON_GC_LIB_DIR is set")
            })
            .unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("TYPHOON_GC_LIB_DIR"), "{msg}");
        assert!(msg.contains(GC_STATIC_LIB_NAME), "{msg}");
        assert!(msg.contains("libgc-dev"), "{msg}");
        assert!(msg.contains("brew install bdw-gc"), "{msg}");
    }

    #[test]
    fn explicit_gc_dir_wins_without_invoking_brew() {
        let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
        let archive = dir.path().join(GC_STATIC_LIB_NAME);
        std::fs::write(&archive, b"!<arch>\n").unwrap();
        let found =
            resolve_gc_static_lib(Some(dir.path().to_str().unwrap()), &[] as &[&Path], || {
                panic!("brew must not be called when TYPHOON_GC_LIB_DIR is set")
            })
            .unwrap();
        assert_eq!(found, archive);
    }

    #[test]
    fn fallback_dir_wins_without_invoking_brew() {
        let shared_only = crate::temp::TempDir::new("typhoon-toolchain-so").unwrap();
        std::fs::write(shared_only.path().join("libgc.dylib"), b"").unwrap();
        let with_static = crate::temp::TempDir::new("typhoon-toolchain-a").unwrap();
        let archive = with_static.path().join(GC_STATIC_LIB_NAME);
        std::fs::write(&archive, b"!<arch>\n").unwrap();

        let found = resolve_gc_static_lib(None, &[shared_only.path(), with_static.path()], || {
            panic!("brew must not be called when a fallback directory has libgc.a")
        })
        .unwrap();
        assert_eq!(found, archive);
    }

    #[test]
    fn brew_fallback_is_used_only_when_fixed_dirs_miss() {
        let empty = crate::temp::TempDir::new("typhoon-toolchain-empty").unwrap();
        let brew_archive = PathBuf::from("/some/brew/prefix/lib/libgc.a");
        let mut called = false;
        let found = resolve_gc_static_lib(None, &[empty.path()], || {
            called = true;
            Some(brew_archive.clone())
        })
        .unwrap();
        assert!(called, "brew fallback should run when fixed dirs miss");
        assert_eq!(found, brew_archive);
    }

    #[test]
    fn missing_gc_static_lib_message_is_actionable() {
        let empty = crate::temp::TempDir::new("typhoon-toolchain-none").unwrap();
        let err = resolve_gc_static_lib(None, &[empty.path()], || None).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains(GC_STATIC_LIB_NAME), "{msg}");
        assert!(msg.contains("brew install bdw-gc"), "{msg}");
        assert!(msg.contains("libgc-dev"), "{msg}");
        assert!(msg.contains("TYPHOON_GC_LIB_DIR"), "{msg}");
    }

    #[test]
    fn gc_static_lib_is_discoverable_on_this_machine() {
        // The build already links Boehm GC, so libgc.a must be findable.
        let archive = gc_static_lib().expect("bdw-gc static archive should be installed");
        assert!(archive.is_file(), "{} is not a file", archive.display());
        assert_eq!(
            archive.file_name().and_then(|n| n.to_str()),
            Some(GC_STATIC_LIB_NAME)
        );
        let dir = gc_lib_dir().expect("gc_lib_dir should succeed");
        assert_eq!(Some(dir.as_path()), archive.parent());
    }

    #[test]
    fn clang_defaults_to_path_lookup() {
        // Without TYPHOON_CLANG this is a bare name resolved through PATH.
        if std::env::var_os("TYPHOON_CLANG").is_none() {
            assert_eq!(clang(), Path::new("clang"));
        }
    }
}
