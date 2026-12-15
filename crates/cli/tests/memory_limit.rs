//! The memory limit of a compilation (DESIGN §6.4).
//!
//! A program that would take far more memory to compile than its size
//! explains ends with the limit's error, exit status 1 and nothing else on
//! stderr, from a process whose peak resident memory stayed near the limit;
//! `TYPHOON_MEMORY_LIMIT` replaces or removes the limit.
//!
//! Unix only: the peak resident memory comes from `wait4`.

#![cfg(unix)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use typhoon_memlimit::{CLI_BUDGET, MIB, Message};

/// The help line under the error.
const HELP: &str =
    "help: set TYPHOON_MEMORY_LIMIT to a larger number of MiB, or to `off`, to allow more\n";

/// Generic functions `f0` to `f{levels}`, each calling the one below with a
/// tuple of two copies of its argument, and a `main` that calls the top one:
/// some fifty bytes a level, while the type `f0` is instantiated at doubles
/// with every level. Twenty-two levels need gigabytes to compile.
fn doubling(levels: usize, public: bool) -> String {
    let vis = if public { "pub " } else { "" };
    let mut src = format!("{vis}fn f0<T>(x: T) -> int {{\n    return 0\n}}\n");
    for level in 1..=levels {
        src += &format!(
            "\n{vis}fn f{level}<T>(x: T) -> int {{\n    return f{}((x, x))\n}}\n",
            level - 1
        );
    }
    src
}

/// About `bytes` of comment lines, which count towards the size of a file but
/// cost the compiler next to nothing.
fn padding(bytes: usize) -> String {
    let line = "# padding: a comment the limit counts like any other source\n";
    line.repeat(bytes / line.len() + 1)
}

/// A directory of its own under the temp directory, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new(label: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!(
            "typhoon-memory-limit-{label}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create the scratch directory");
        Scratch(dir)
    }

    /// Writes `text` to `name` in the directory and returns its size.
    fn write(&self, name: &str, text: &str) -> usize {
        fs::write(self.0.join(name), text).expect("write a source file");
        text.len()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// How one run of `typhoon` ended.
struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
    /// Peak resident memory of the process, in bytes.
    max_rss: usize,
}

/// Runs `typhoon args` in `dir` with `TYPHOON_MEMORY_LIMIT` set to `limit`
/// (unset for `None`), and measures its peak resident memory.
fn typhoon(dir: &Path, args: &[&str], limit: Option<&str>) -> Outcome {
    let stdout_path = dir.join("stdout.txt");
    let stderr_path = dir.join("stderr.txt");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_typhoon"));
    cmd.args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout_path).expect("create stdout.txt"))
        .stderr(fs::File::create(&stderr_path).expect("create stderr.txt"))
        .env_remove("TYPHOON_MEMORY_LIMIT");
    if let Some(limit) = limit {
        cmd.env("TYPHOON_MEMORY_LIMIT", limit);
    }
    let child = cmd.spawn().expect("run the typhoon binary");
    let (code, max_rss) = wait_with_rss(child);
    Outcome {
        code,
        stdout: fs::read_to_string(&stdout_path).expect("read stdout.txt"),
        stderr: fs::read_to_string(&stderr_path).expect("read stderr.txt"),
        max_rss,
    }
}

/// Waits for `child` with `wait4`, which reports the peak resident memory of
/// that one process: kilobytes on Linux, bytes on macOS.
fn wait_with_rss(child: std::process::Child) -> (i32, usize) {
    let pid = libc::pid_t::try_from(child.id()).expect("a pid fits pid_t");
    let mut status = 0;
    // SAFETY: `rusage` is plain data, so all zeroes is a valid value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `pid` is our child and has not been waited for; `status` and
    // `usage` are valid for writes.
    let waited = unsafe { libc::wait4(pid, &mut status, 0, &mut usage) };
    assert_eq!(waited, pid, "wait4: {}", std::io::Error::last_os_error());
    assert!(
        libc::WIFEXITED(status),
        "typhoon died from a signal: status {status:#x}"
    );
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    let max_rss = usize::try_from(usage.ru_maxrss).expect("a size fits usize") * unit;
    (libc::WEXITSTATUS(status), max_rss)
}

/// Checks that `out` is the limit's error for `limit` bytes and nothing else,
/// and that the process stayed near the limit.
///
/// The limit counts the bytes the compiler asks for; resident memory adds the
/// system allocator's bookkeeping around them and the binary itself, which on
/// these programs came to at most 1.14 times the limit.
fn assert_stopped_at(out: &Outcome, limit: usize) {
    let expected = format!("{}\n{HELP}", Message::new(limit).as_str());
    assert_eq!(out.stderr, expected);
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "");
    let allowed = limit + limit / 4 + 32 * MIB;
    assert!(
        out.max_rss <= allowed,
        "peak resident memory {} MiB, over the {} MiB allowed for a {} MiB limit",
        out.max_rss / MIB,
        allowed / MIB,
        limit / MIB
    );
    eprintln!(
        "limit {} MiB, peak resident memory {} MiB",
        limit / MIB,
        out.max_rss / MIB
    );
}

#[test]
fn check_stops_at_the_limit_for_the_entry_file() {
    let dir = Scratch::new("check");
    let source = padding(20_000) + &doubling(22, false) + "\nfn main() {\n    print(f22(1))\n}\n";
    let bytes = dir.write("main.ty", &source);
    let out = typhoon(&dir.0, &["check", "main.ty"], None);
    assert_stopped_at(&out, CLI_BUDGET.limit_for(bytes));
}

#[test]
fn build_stops_at_the_limit_before_linking() {
    let dir = Scratch::new("build");
    let source = doubling(22, false) + "\nfn main() {\n    print(f22(1))\n}\n";
    let bytes = dir.write("main.ty", &source);
    let out = typhoon(&dir.0, &["build", "main.ty", "-o", "main"], None);
    assert_stopped_at(&out, CLI_BUDGET.limit_for(bytes));
    assert!(!dir.0.join("main").exists(), "no executable is written");
}

#[test]
fn imported_modules_raise_the_limit() {
    let dir = Scratch::new("modules");
    let entry = dir.write(
        "main.ty",
        "import doubling\n\nfn main() {\n    print(doubling.f22(1))\n}\n",
    );
    let module = dir.write("doubling.ty", &(padding(40_000) + &doubling(22, true)));
    let out = typhoon(&dir.0, &["check", "main.ty"], None);
    assert_stopped_at(&out, CLI_BUDGET.limit_for(entry + module));
}

#[test]
fn environment_sets_a_fixed_limit() {
    let dir = Scratch::new("fixed");
    dir.write(
        "main.ty",
        &(doubling(22, false) + "\nfn main() {\n    print(f22(1))\n}\n"),
    );
    let out = typhoon(&dir.0, &["check", "main.ty"], Some("48"));
    assert_stopped_at(&out, 48 * MIB);
}

#[test]
fn environment_turns_the_limit_off() {
    let dir = Scratch::new("off");
    // Fourteen levels compile in a few megabytes.
    dir.write(
        "main.ty",
        &(doubling(14, false) + "\nfn main() {\n    print(f14(1))\n}\n"),
    );
    let tight = typhoon(&dir.0, &["check", "main.ty"], Some("1"));
    assert_stopped_at(&tight, MIB);
    let off = typhoon(&dir.0, &["check", "main.ty"], Some("off"));
    assert_eq!(off.code, 0, "stderr: {}", off.stderr);
    assert_eq!(off.stderr, "");
    let default = typhoon(&dir.0, &["check", "main.ty"], Some(""));
    assert_eq!(default.code, 0, "stderr: {}", default.stderr);
}

#[test]
fn unusable_limit_is_a_usage_error() {
    let dir = Scratch::new("usage");
    dir.write("main.ty", "fn main() {\n    print(1)\n}\n");
    for value in ["lots", "0", "-5", "1.5"] {
        let out = typhoon(&dir.0, &["check", "main.ty"], Some(value));
        assert_eq!(out.code, 2, "TYPHOON_MEMORY_LIMIT={value}");
        assert_eq!(
            out.stderr,
            format!(
                "error: TYPHOON_MEMORY_LIMIT must be a positive number of MiB, or `off`, \
                 not `{value}`\n"
            )
        );
    }
}

#[test]
fn help_describes_the_limit() {
    let dir = Scratch::new("help");
    let out = typhoon(&dir.0, &["--help"], None);
    assert_eq!(out.code, 0);
    assert!(
        out.stdout.contains("TYPHOON_MEMORY_LIMIT"),
        "{}",
        out.stdout
    );
}
