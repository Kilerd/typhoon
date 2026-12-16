//! The errors of `typhoon-migrate`.

use std::path::PathBuf;

/// Why a command could not run to the end. A command that ran but found
/// problems reports them and exits non-zero without an `Error`.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Error {
    #[error("{}: {source}", path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {source}", path.display())]
    Toml {
        path: PathBuf,
        source: Box<toml::de::Error>,
    },
    #[error("{}: {source}", path.display())]
    Json {
        path: PathBuf,
        source: serde_json::Error,
    },
    /// An entry of the locked list is not well formed.
    #[error("{}: entry {}: {problem}", path.display(), entry + 1)]
    Locked {
        path: PathBuf,
        entry: usize,
        problem: &'static str,
    },
    /// A manifest lacks what its entries need, or a program could not be
    /// measured.
    #[error("{what}: {problem}")]
    Manifest { what: String, problem: String },
    /// The rewritten file does not parse, or would be rewritten again.
    #[error("{}:{line}: the rewritten source {problem}", path.display())]
    Rewrite {
        path: PathBuf,
        line: usize,
        problem: &'static str,
    },
    /// The compiler could not be asked for an artifact.
    #[error("{what}: {message}")]
    Driver { what: String, message: String },
}
