//! `typhoon-migrate`: the comparison tool of RFC-0015 (§4.13 #1).
//!
//! ```text
//! typhoon-migrate manifest --out FILE
//! typhoon-migrate compare BASE HEAD --exceptions FILE [--summary FILE]
//! ```
//!
//! `manifest` records what every program compiles to, and `compare` fails
//! on any difference between two manifests that the comparison exceptions
//! do not list (§4.12). Run every command from the repository root. The
//! `semicolons` rewriter that added `;` to the repository was removed when
//! `;` became required (§4.13 #2.3); these two commands stay until the last
//! RFC-0015 PR has landed.
//!
//! Exit codes: `0` success, `1` a comparison found problems, `2` the
//! command could not run.

mod compare;
mod error;
mod manifest;
#[cfg(test)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use error::Error;

#[derive(Parser)]
#[command(name = "typhoon-migrate", about = "The RFC-0015 comparison tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Record what every program of the repository compiles to.
    Manifest {
        #[arg(long)]
        out: PathBuf,
    },
    /// Compare two manifests.
    Compare {
        base: PathBuf,
        head: PathBuf,
        /// The differences this change is expected to make, with reasons.
        #[arg(long)]
        exceptions: PathBuf,
        /// Also append the report to this file (such as a CI step summary).
        #[arg(long)]
        summary: Option<PathBuf>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let outcome = match cli.command {
        Command::Manifest { out } => run_manifest(&out),
        Command::Compare {
            base,
            head,
            exceptions,
            summary,
        } => run_compare(&base, &head, &exceptions, summary.as_deref()),
    };
    match outcome {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::from(1),
        Err(err) => {
            eprintln!("error: {err}");
            ExitCode::from(2)
        }
    }
}

fn current_dir() -> Result<PathBuf, Error> {
    std::env::current_dir().map_err(|source| Error::Io {
        path: PathBuf::from("."),
        source,
    })
}

fn run_manifest(out: &std::path::Path) -> Result<bool, Error> {
    let manifest = manifest::build(&current_dir()?)?;
    manifest.write(out)?;
    println!(
        "{} entries written to {}",
        manifest.entries.len(),
        out.display()
    );
    Ok(true)
}

fn run_compare(
    base: &std::path::Path,
    head: &std::path::Path,
    exceptions: &std::path::Path,
    summary: Option<&std::path::Path>,
) -> Result<bool, Error> {
    let base = manifest::Manifest::read(base)?;
    let head = manifest::Manifest::read(head)?;
    let exceptions = compare::read_exceptions(exceptions)?;
    let outcome = compare::judge(compare::differences(&base, &head), &exceptions);
    let report = compare::report(&outcome, &exceptions, head.entries.len());
    print!("{report}");
    if let Some(path) = summary {
        let io = |source| Error::Io {
            path: path.to_path_buf(),
            source,
        };
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .map_err(io)?;
        file.write_all(report.as_bytes()).map_err(io)?;
    }
    Ok(outcome.is_clean())
}
