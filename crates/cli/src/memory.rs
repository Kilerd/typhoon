//! The compiler's memory limit (DESIGN §6.4).
//!
//! On Unix the binary installs [`typhoon_memlimit::Capped`] as its global
//! allocator, so every byte the compilation allocates is counted against one
//! limit. By default the limit grows with the program: the loader reads every
//! file through [`MeteredFs`], which raises the limit by [`CLI_BUDGET`]'s
//! share of each file before reading it. `TYPHOON_MEMORY_LIMIT` replaces it
//! with a fixed number of MiB, or removes it.
//!
//! The limit covers the compiler's work in memory only: reading the program,
//! loading, checking, and generating the IR or the wasm module. As soon as
//! that returns, [`MeteredFs::lift`] removes it, before the CLI writes a file,
//! makes a scratch directory or starts `clang`. So crossing it can only end a
//! compilation that has written nothing and started nothing, and reading the
//! linked executable back for the dependency check is not counted.
//!
//! Crossing the limit ends the process from inside the allocator: it writes
//! an error and a help line to stderr with `write(2)` from a stack buffer,
//! then calls `_exit(1)`. Nothing on that path allocates, unwinds or runs a
//! destructor, so it works however deep in the compiler the allocation was.
//! Other platforms have no way out known to stay off the heap — `std`'s
//! stderr handle and `process::exit` make no such promise — so there the
//! binary installs no allocator and compiles without a limit;
//! `TYPHOON_MEMORY_LIMIT` is still checked, but changes nothing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::io;
use std::path::{Path, PathBuf};

use typhoon_driver::{DirEntry, FsProvider, SourceProvider};
use typhoon_memlimit::{Budget, CLI_BUDGET, MIB};
#[cfg(unix)]
use typhoon_memlimit::{Capped, Message};

#[cfg(unix)]
use crate::EXIT_ERROR;

// SAFETY: `exceeded` neither unwinds nor touches the heap: it formats into a
// stack buffer, writes it with `write(2)` and ends the process with `_exit`,
// none of which allocates, frees or re-enters the allocator.
#[cfg(unix)]
#[global_allocator]
static ALLOCATOR: Capped = unsafe { Capped::new(exceeded) };

/// The environment variable that replaces the default limit.
const LIMIT_ENV: &str = "TYPHOON_MEMORY_LIMIT";

/// The line printed under the error.
#[cfg(unix)]
const HELP: &str =
    "help: set TYPHOON_MEMORY_LIMIT to a larger number of MiB, or to `off`, to allow more\n";

/// How much memory a compilation may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Limit {
    /// [`CLI_BUDGET`] for the bytes of source read so far.
    Grows,
    /// A fixed number of bytes.
    Fixed(usize),
    /// No limit at all.
    Off,
}

impl Limit {
    /// The limit `TYPHOON_MEMORY_LIMIT` asks for; see [`Limit::parse`].
    ///
    /// # Errors
    ///
    /// The usage error for a value it does not accept.
    pub(crate) fn from_env() -> Result<Limit, String> {
        Limit::parse(std::env::var_os(LIMIT_ENV).as_deref())
    }

    /// The limit a value of `TYPHOON_MEMORY_LIMIT` asks for: unset or empty
    /// for the default; `off`, in any case, for none; or a whole number of
    /// MiB in ASCII digits alone, at least 1 and at most what a `usize`
    /// counts in bytes. Nothing else is accepted: no sign, no spaces, no
    /// fraction, no unit.
    ///
    /// # Errors
    ///
    /// The usage error for any other value.
    pub(crate) fn parse(value: Option<&OsStr>) -> Result<Limit, String> {
        let value = value.map(OsStr::to_string_lossy).unwrap_or_default();
        if value.is_empty() {
            return Ok(Limit::Grows);
        }
        if value.eq_ignore_ascii_case("off") {
            return Ok(Limit::Off);
        }
        if !value.bytes().all(|byte| byte.is_ascii_digit())
            || value.bytes().all(|byte| byte == b'0')
        {
            return Err(format!(
                "{LIMIT_ENV} must be a positive whole number of MiB, or `off`, not `{value}`"
            ));
        }
        // Digits alone, not all zeroes: a positive number, if it fits.
        value
            .parse::<usize>()
            .ok()
            .and_then(|mib| mib.checked_mul(MIB))
            .map(Limit::Fixed)
            .ok_or_else(|| {
                format!(
                    "{LIMIT_ENV} is too large: `{value}` MiB, where the most is {} MiB",
                    usize::MAX / MIB
                )
            })
    }

    /// Sets the limit for a compilation that has read no source yet, and
    /// returns the file access that raises it as the source is read.
    pub(crate) fn arm(self) -> MeteredFs {
        let budget = match self {
            Limit::Grows => {
                typhoon_memlimit::set_limit(CLI_BUDGET.limit_for(0));
                Some(CLI_BUDGET)
            }
            Limit::Fixed(bytes) => {
                typhoon_memlimit::set_limit(bytes);
                None
            }
            Limit::Off => {
                typhoon_memlimit::clear_limit();
                None
            }
        };
        MeteredFs {
            budget: Cell::new(budget),
            ledger: RefCell::new(Ledger::default()),
            entry: RefCell::new(None),
        }
    }
}

/// The file system, as the loader reads it, raising the limit by each file's
/// share before reading it when the limit grows with the program.
#[derive(Debug)]
pub(crate) struct MeteredFs {
    /// What the limit grows by; `None` when it is fixed, off, or lifted.
    budget: Cell<Option<Budget>>,
    /// The bytes of source counted so far.
    ledger: RefCell<Ledger>,
    /// The entry file, read by [`MeteredFs::read_entry`] before the loader
    /// asks for it.
    entry: RefCell<Option<(PathBuf, String)>>,
}

impl MeteredFs {
    /// Reads the entry file ahead of the loader, so that an unreadable one is
    /// reported as a usage error; the loader is then handed the same text.
    pub(crate) fn read_entry(&self, path: &Path) -> io::Result<()> {
        let text = self.read(path)?;
        *self.entry.borrow_mut() = Some((path.to_path_buf(), text));
        Ok(())
    }

    /// Removes the limit for the rest of the process, whatever it was: called
    /// as soon as the compiler's work in memory returns, before anything is
    /// written or started.
    pub(crate) fn lift(&self) {
        self.budget.set(None);
        typhoon_memlimit::clear_limit();
    }

    fn read(&self, path: &Path) -> io::Result<String> {
        let Some(budget) = self.budget.get() else {
            return FsProvider.read_file(path);
        };
        let size = std::fs::metadata(path)
            .map_or(0, |meta| usize::try_from(meta.len()).unwrap_or(usize::MAX));
        self.ledger.borrow_mut().read(
            path,
            size,
            || FsProvider.read_file(path),
            |total| typhoon_memlimit::set_limit(budget.limit_for(total)),
        )
    }
}

impl SourceProvider for MeteredFs {
    fn read_file(&self, path: &Path) -> io::Result<String> {
        let ahead = self.entry.borrow_mut().take_if(|(entry, _)| entry == path);
        match ahead {
            Some((_, text)) => Ok(text),
            None => self.read(path),
        }
    }

    fn list_dir(&self, path: &Path) -> io::Result<Vec<DirEntry>> {
        FsProvider.list_dir(path)
    }
}

/// The bytes of source counted for each file, by the path it was read at,
/// and their total.
///
/// A file read twice — the loader reads one again to explain a bad import —
/// counts once, at the larger of its sizes, since the first text may still be
/// in memory. A read that fails adds nothing.
#[derive(Debug, Default)]
pub(crate) struct Ledger {
    files: HashMap<PathBuf, usize>,
    /// What `files` counts in all, saturating at `usize::MAX`. A file's count
    /// only ever grows, so the total is kept as it grows rather than summed
    /// again.
    total: usize,
}

impl Ledger {
    /// Reads `path` with `read`. While it reads, `size` bytes count for the
    /// file, or what an earlier read counted if that is more, so that reading
    /// a large file cannot cross the limit on its own; afterwards, the length
    /// of the text read, or again only what an earlier read counted if the
    /// read failed. `apply` hears the total for all files before and after
    /// the read.
    pub(crate) fn read(
        &mut self,
        path: &Path,
        size: usize,
        read: impl FnOnce() -> io::Result<String>,
        mut apply: impl FnMut(usize),
    ) -> io::Result<String> {
        let before = self.files.get(path).copied().unwrap_or(0);
        apply(self.total.saturating_add(size.saturating_sub(before)));
        let text = read();
        let grown = match &text {
            Ok(text) => text.len().saturating_sub(before),
            Err(_) => 0,
        };
        if grown > 0 {
            self.files.insert(path.to_path_buf(), before + grown);
            self.total = self.total.saturating_add(grown);
        }
        apply(self.total);
        text
    }
}

/// Reports the limit and ends the process. It runs inside the allocator, so
/// it allocates nothing: the message is formatted into a stack buffer.
#[cfg(unix)]
fn exceeded(limit: usize) {
    let message = Message::new(limit);
    write_stderr(message.as_str().as_bytes());
    write_stderr(b"\n");
    write_stderr(HELP.as_bytes());
    exit_now(EXIT_ERROR);
}

/// Writes all of `bytes` to stderr with `write(2)`, retrying on `EINTR` and
/// giving up on any other error: there is nowhere left to report it.
#[cfg(unix)]
fn write_stderr(mut bytes: &[u8]) {
    while !bytes.is_empty() {
        // SAFETY: `bytes` is a live slice of `bytes.len()` initialised bytes.
        let written =
            unsafe { libc::write(libc::STDERR_FILENO, bytes.as_ptr().cast(), bytes.len()) };
        match usize::try_from(written) {
            Ok(n) if n > 0 => bytes = bytes.get(n..).unwrap_or_default(),
            Err(_) if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted => {}
            _ => return,
        }
    }
}

/// Ends the process with `code` without running destructors or flushing
/// buffers, either of which could allocate.
#[cfg(unix)]
fn exit_now(code: u8) -> ! {
    // SAFETY: `_exit` is async-signal-safe and touches no Rust state.
    unsafe { libc::_exit(i32::from(code)) }
}

#[cfg(test)]
#[path = "memory_tests.rs"]
mod tests;
