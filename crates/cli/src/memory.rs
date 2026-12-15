//! The compiler's memory limit (DESIGN §6.4).
//!
//! The binary installs [`Capped`] as its global allocator, so every byte the
//! compilation allocates is counted against one limit. By default the limit
//! grows with the program: the loader reads every file through [`MeteredFs`],
//! which raises the limit by [`CLI_BUDGET`]'s share of each file before
//! reading it. `TYPHOON_MEMORY_LIMIT` replaces it with a fixed number of MiB,
//! or removes it.
//!
//! Crossing the limit ends the process from inside the allocator: an error
//! and a help line on stderr, written with `write(2)` from a stack buffer,
//! then `_exit(1)`. Nothing on that path allocates, unwinds or runs a
//! destructor, so it works however deep in the compiler the allocation was.

use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};

use typhoon_driver::{DirEntry, FsProvider, SourceProvider};
use typhoon_memlimit::{Budget, CLI_BUDGET, Capped, MIB, Message};

use crate::EXIT_ERROR;

// SAFETY: on Unix, `exceeded` neither unwinds nor allocates: it formats into
// a stack buffer, writes with `write(2)` and ends the process with `_exit`.
#[global_allocator]
static ALLOCATOR: Capped = unsafe { Capped::new(exceeded) };

/// The environment variable that replaces the default limit.
const LIMIT_ENV: &str = "TYPHOON_MEMORY_LIMIT";

/// The line printed under the error.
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
    /// The limit `TYPHOON_MEMORY_LIMIT` asks for: unset or empty for the
    /// default, a positive number of MiB, or `off`.
    ///
    /// # Errors
    ///
    /// The usage error for any other value.
    pub(crate) fn from_env() -> Result<Limit, String> {
        let Some(raw) = std::env::var_os(LIMIT_ENV) else {
            return Ok(Limit::Grows);
        };
        let value = raw.to_string_lossy();
        let value = value.trim();
        if value.is_empty() {
            return Ok(Limit::Grows);
        }
        if value.eq_ignore_ascii_case("off") {
            return Ok(Limit::Off);
        }
        match value.parse::<usize>() {
            Ok(mib) if mib > 0 => Ok(Limit::Fixed(mib.saturating_mul(MIB))),
            _ => Err(format!(
                "{LIMIT_ENV} must be a positive number of MiB, or `off`, not `{value}`"
            )),
        }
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
            budget,
            read: Cell::new(0),
            entry: RefCell::new(None),
        }
    }
}

/// The file system, as the loader reads it, raising the limit by each file's
/// share before reading it when the limit grows with the program.
#[derive(Debug)]
pub(crate) struct MeteredFs {
    /// What the limit grows by; `None` when it is fixed or off.
    budget: Option<Budget>,
    /// Bytes of source read so far.
    read: Cell<usize>,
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

    fn read(&self, path: &Path) -> io::Result<String> {
        let Some(budget) = self.budget else {
            return FsProvider.read_file(path);
        };
        // Raised before reading, so that reading a large file cannot cross
        // the limit on its own; topped up afterwards if the file grew.
        let expected = std::fs::metadata(path)
            .map_or(0, |meta| usize::try_from(meta.len()).unwrap_or(usize::MAX));
        self.grant(budget, expected);
        let text = FsProvider.read_file(path)?;
        self.grant(budget, text.len().saturating_sub(expected));
        Ok(text)
    }

    fn grant(&self, budget: Budget, bytes: usize) {
        let read = self.read.get().saturating_add(bytes);
        self.read.set(read);
        typhoon_memlimit::set_limit(budget.limit_for(read));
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

/// Reports the limit and ends the process. It runs inside the allocator, so
/// it allocates nothing: the message is formatted into a stack buffer.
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

/// Writes all of `bytes` to the unbuffered stderr handle.
#[cfg(not(unix))]
fn write_stderr(bytes: &[u8]) {
    use std::io::Write;
    let _ = io::stderr().write_all(bytes);
}

/// Ends the process with `code` without running destructors or flushing
/// buffers, either of which could allocate.
#[cfg(unix)]
fn exit_now(code: u8) -> ! {
    // SAFETY: `_exit` is async-signal-safe and touches no Rust state.
    unsafe { libc::_exit(i32::from(code)) }
}

/// Ends the process with `code`.
#[cfg(not(unix))]
fn exit_now(code: u8) -> ! {
    std::process::exit(i32::from(code))
}
