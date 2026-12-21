//! `typhoon-migrate`: the one-time migration tool of RFC-0015 (§4.13 #1).
//!
//! ```text
//! typhoon-migrate semicolons [--check] [--locked FILE] [PATH...]
//! typhoon-migrate manifest --out FILE
//! typhoon-migrate compare BASE HEAD --exceptions FILE [--summary FILE]
//! ```
//!
//! `semicolons` adds the `;` that ends every simple statement, `import`,
//! `const`, and bodiless signature in the repository's Typhoon sources, and
//! reports what it cannot migrate; with `--check` it changes nothing and
//! fails when an edit is due, when a source it cannot migrate is not on the
//! locked list (`crates/migrate/exceptions.toml`), or when an entry of that
//! list covers nothing. `manifest` records what every program compiles to,
//! and `compare` fails on any difference between two manifests that the
//! comparison exceptions do not list (§4.12). Run every command from the
//! repository root.
//!
//! Exit codes: `0` success, `1` a check or comparison found problems, `2`
//! the command could not run.

mod compare;
mod edits;
mod error;
mod locked;
mod manifest;
mod probe;
mod rust_lits;
mod rust_roles;
#[cfg(test)]
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
mod semicolons;
mod sinks;
mod units;

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};

use error::Error;
use locked::LockedList;

/// The locked list, relative to the repository root.
const LOCKED_LIST: &str = "crates/migrate/exceptions.toml";

#[derive(Parser)]
#[command(name = "typhoon-migrate", about = "The RFC-0015 migration tool")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Add `;` to every statement that lacks one.
    Semicolons {
        /// Change nothing; fail when anything would change or is not listed.
        #[arg(long)]
        check: bool,
        /// The locked list of sources the rewriter does not handle.
        #[arg(long, default_value = LOCKED_LIST)]
        locked: PathBuf,
        /// Files and directories to migrate; the whole repository if none.
        paths: Vec<PathBuf>,
    },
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
        Command::Semicolons {
            check,
            locked,
            paths,
        } => run_semicolons(check, &locked, paths),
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

fn run_semicolons(
    check: bool,
    locked: &std::path::Path,
    paths: Vec<PathBuf>,
) -> Result<bool, Error> {
    let root = current_dir()?;
    let opts = semicolons::Options {
        paths: paths.into_iter().map(|p| root.join(p)).collect(),
        root,
        check,
        locked: LockedList::read(locked)?,
    };
    let report = semicolons::run(&opts)?;
    let verb = if check { "needs" } else { "gained" };
    let mut total = 0;
    for (path, count) in &report.edited {
        println!("{path}: {verb} {count} `;`");
        total += count;
    }
    for problem in &report.problems {
        let status = if problem.locked.is_some() {
            "locked"
        } else {
            "not on the locked list"
        };
        println!(
            "{}:{}: {} [{} {}] [{status}]",
            problem.path,
            problem.line,
            problem.what,
            problem.kind.as_str(),
            problem.source
        );
    }
    for (index, why) in &report.stale {
        if let Some(entry) = opts.locked.entries.get(*index) {
            let line = entry.line.map_or(String::new(), |l| format!(":{l}"));
            println!("stale locked entry {}{line}: {why}", entry.path);
        }
    }
    let unlisted = report
        .problems
        .iter()
        .filter(|p| p.locked.is_none())
        .count();
    println!(
        "{} files {verb} {total} `;`; {} sources to migrate by hand, {unlisted} not on the locked list; {} stale locked entries",
        report.edited.len(),
        report.problems.len(),
        report.stale.len()
    );
    Ok(!check || report.is_clean())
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
