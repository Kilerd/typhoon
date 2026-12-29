//! The compiler under test: the executable that `TYPHOON_COMPILER` names, and
//! the other settings from the environment, which all tests of this package
//! share.
//!
//! A compiler written in Typhoon reads `TYPHOON_GC_STRESS` itself, so a GC
//! pressure run slows it down along with the programs it builds. Set
//! `TYPHOON_COMPILER_GC_STRESS=0` to keep the pressure on those programs only.

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::Command;

use super::runtime_lib;

pub(super) const COMPILER: &str = "TYPHOON_COMPILER";

/// The runtime archive to link; the tests build one when it is not set.
pub(super) const RUNTIME_LIB: &str = "TYPHOON_RUNTIME_LIB";

/// Whether a run without [`COMPILER`] is an error rather than a run of those
/// checks alone that need none.
pub(super) const REQUIRE_COMPILER: &str = "TYPHOON_GOLDEN_REQUIRE_COMPILER";

/// The GC pressure mode switch of the native runtime (DESIGN §5.1.1).
pub(super) const GC_STRESS: &str = "TYPHOON_GC_STRESS";

/// Asks the compiler for diagnostics in colour even on a pipe.
const FORCE_COLOR: &str = "CLICOLOR_FORCE";

/// Whether [`GC_STRESS`] reaches the compiler too: `0` keeps it away.
pub(super) const COMPILER_GC_STRESS: &str = "TYPHOON_COMPILER_GC_STRESS";

/// The compiler under test and how it is run.
#[derive(Debug)]
pub(super) struct Compiler {
    pub(super) path: PathBuf,
    /// What the programs it builds are linked with.
    pub(super) runtime_lib: PathBuf,
    /// Whether it runs under the harness's own [`GC_STRESS`].
    pub(super) stressed: bool,
}

impl Compiler {
    /// The compiler that the environment names, or `None` when it names none.
    ///
    /// `var` reads an environment variable; relative paths may start at `root`,
    /// the repository root.
    ///
    /// # Errors
    ///
    /// When a setting has a value it cannot have, when [`REQUIRE_COMPILER`]
    /// asks for a compiler and there is none, or without a runtime library.
    pub(super) fn from_env(
        var: impl Fn(&str) -> Option<OsString>,
        root: &Path,
    ) -> Result<Option<Compiler>, String> {
        let set = |name| var(name).filter(|value| !value.is_empty());
        let required = switch(REQUIRE_COMPILER, set(REQUIRE_COMPILER).as_deref(), false)?;
        let Some(path) = set(COMPILER) else {
            if required {
                return Err(format!(
                    "{REQUIRE_COMPILER}=1, but {COMPILER} is not set: without a compiler no \
                     program would be tested"
                ));
            }
            return Ok(None);
        };
        Ok(Some(Compiler {
            path: resolve_path(PathBuf::from(path), root),
            stressed: switch(COMPILER_GC_STRESS, set(COMPILER_GC_STRESS).as_deref(), true)?,
            // Once, before any test thread needs it.
            runtime_lib: match set(RUNTIME_LIB) {
                Some(path) => runtime_lib::named(PathBuf::from(path), root)?,
                None => runtime_lib::build(root)?,
            },
        }))
    }

    /// A command that runs the compiler. It inherits the environment of the
    /// harness, but for [`GC_STRESS`] when the compiler is not to be stressed,
    /// and for [`FORCE_COLOR`], as the tests compare diagnostics without colour.
    pub(super) fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        if !self.stressed {
            command.env_remove(GC_STRESS);
        }
        command.env_remove(FORCE_COLOR);
        command
    }
}

/// The workspace root (`crates/golden/../..`).
pub(super) fn repo_root() -> &'static Path {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("crates/golden always has two ancestors")
}

/// Reads the on/off setting `name`: `1` is on, `0` is off, and it is `default`
/// when unset or empty. Anything else is refused, as a typo would otherwise
/// leave on what it was meant to turn off, or the other way around.
fn switch(name: &str, value: Option<&OsStr>, default: bool) -> Result<bool, String> {
    match value.map(OsStr::to_str) {
        None => Ok(default),
        Some(Some("1")) => Ok(true),
        Some(Some("0")) => Ok(false),
        Some(_) => Err(format!(
            "{name} must be `0` or `1` (or empty or unset, the same as `{}`), got {:?}",
            u8::from(default),
            value.unwrap_or_default()
        )),
    }
}

/// Resolves a path that comes from outside: tests run in the directory of their
/// package, so a relative path with a separator, such as
/// `target/release/typhoon`, may start at the repository root `root` as well.
pub(super) fn resolve_path(path: PathBuf, root: &Path) -> PathBuf {
    if path.is_absolute() || path.components().count() <= 1 {
        return path;
    }
    let path = if path.exists() { path } else { root.join(path) };
    path.canonicalize().unwrap_or(path)
}
