//! The memory limit of a compilation (DESIGN §6.4).
//!
//! A program that would take far more memory to compile than its size
//! explains ends with the limit's error, exit status 1 and nothing else on
//! stderr, from a process whose peak resident memory stayed near the limit,
//! and having written nothing: no output, no scratch directory. Writing the
//! build, and the tools it starts, are not limited. `TYPHOON_MEMORY_LIMIT`
//! replaces or removes the limit.
//!
//! The expected limits are worked out here from DESIGN §6.4's numbers rather
//! than taken from the compiler's constants.
//!
//! Unix only: the peak resident memory comes from `wait4`, and the stand-in
//! for `clang` is a shell script.

#![cfg(unix)]

#[path = "../../../tests/support/scratch.rs"]
mod scratch;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};

use scratch::Scratch;

const MIB: usize = 1 << 20;

/// The help line under the error.
const HELP: &str =
    "help: set TYPHOON_MEMORY_LIMIT to a larger number of MiB, or to `off`, to allow more\n";

/// The default limit for `source_bytes` bytes of the program's own source:
/// 256 MiB, plus 1 KiB for every byte.
fn default_limit(source_bytes: usize) -> usize {
    256 * MIB + 1024 * source_bytes
}

/// Generic functions `f0` to `f{levels}`, each calling the one below with a
/// tuple of two copies of its argument: some fifty bytes a level, while the
/// type `f0` is instantiated at doubles with every level. Twenty-two levels
/// need gigabytes to compile.
fn doubling(levels: usize, public: bool) -> String {
    let vis = if public { "pub " } else { "" };
    let mut src = format!("{vis}fn f0<T>(x: T) -> int {{\n    return 0;\n}}\n");
    for level in 1..=levels {
        src += &format!(
            "\n{vis}fn f{level}<T>(x: T) -> int {{\n    return f{}((x, x));\n}}\n",
            level - 1
        );
    }
    src
}

/// [`doubling`], with a `main` that calls the top level.
fn doubling_program(levels: usize) -> String {
    doubling(levels, false) + &format!("\nfn main() {{\n    print(f{levels}(1));\n}}\n")
}

/// About `bytes` of comment lines, which count towards the size of a file but
/// cost the compiler next to nothing.
fn padding(bytes: usize) -> String {
    let line = "# padding: a comment the limit counts like any other source\n";
    line.repeat(bytes / line.len() + 1)
}

/// Writes `text` to `name` in `dir`, and returns its size in bytes.
fn write(dir: &Scratch, name: &str, text: &str) -> usize {
    fs::write(dir.join(name), text).expect("write a file");
    text.len()
}

/// How one run of `typhoon` ended.
struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
    /// Peak resident memory of the process, in bytes.
    max_rss: usize,
}

/// Runs `typhoon args` in `dir` with `env` set, and `TYPHOON_MEMORY_LIMIT`
/// unset unless `env` sets it, and measures its peak resident memory. Its
/// temp directory is `dir`'s `tmp`, empty to begin with.
fn typhoon(dir: &Scratch, args: &[&str], env: &[(&str, &str)]) -> Outcome {
    let tmp = dir.join("tmp");
    let _ = fs::remove_dir_all(&tmp);
    fs::create_dir(&tmp).expect("create tmp");
    let stdout_path = dir.join("stdout.txt");
    let stderr_path = dir.join("stderr.txt");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_typhoon"));
    cmd.args(args)
        .current_dir(dir.path())
        .stdin(Stdio::null())
        .stdout(fs::File::create(&stdout_path).expect("create stdout.txt"))
        .stderr(fs::File::create(&stderr_path).expect("create stderr.txt"))
        .env_remove("TYPHOON_MEMORY_LIMIT")
        .env("TMPDIR", &tmp)
        .envs(env.iter().copied());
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
    let waited = loop {
        // SAFETY: `pid` is our child and has not been waited for; `status`
        // and `usage` are valid for writes.
        let waited = unsafe { libc::wait4(pid, &mut status, 0, &mut usage) };
        if waited != -1 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted
        {
            break waited;
        }
    };
    assert_eq!(waited, pid, "wait4: {}", std::io::Error::last_os_error());
    assert!(
        libc::WIFEXITED(status),
        "typhoon died from a signal: status {status:#x}"
    );
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    let max_rss = usize::try_from(usage.ru_maxrss).expect("a size fits usize") * unit;
    assert!(max_rss > 0, "wait4 reported no resident memory");
    (libc::WEXITSTATUS(status), max_rss)
}

/// Checks that `out` is the limit's error for `limit` bytes and nothing else,
/// that the process stayed near the limit, and that it left nothing in its
/// temp directory.
///
/// The limit counts the bytes the compiler asks for; resident memory adds the
/// system allocator's bookkeeping around them and the binary itself, which on
/// these programs came to at most 1.15 times the limit.
fn assert_stopped_at(dir: &Scratch, out: &Outcome, limit: usize) {
    let expected = format!(
        "error: compiling this program would take more than {} MiB of memory\n{HELP}",
        limit / MIB
    );
    assert_eq!(out.stderr, expected);
    assert_eq!(out.code, 1, "stderr: {}", out.stderr);
    assert_eq!(out.stdout, "");
    assert_eq!(entries(&dir.join("tmp")), Vec::<String>::new());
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

/// The names in the directory `dir`, sorted.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read a directory")
        .map(|entry| {
            entry
                .expect("read a directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn check_stops_at_the_limit_for_the_entry_file() {
    let dir = Scratch::new("memory-check");
    let source = padding(20_000) + &doubling_program(22);
    let bytes = write(&dir, "main.ty", &source);
    let out = typhoon(&dir, &["check", "main.ty"], &[]);
    assert_stopped_at(&dir, &out, default_limit(bytes));
}

#[test]
fn imported_modules_raise_the_limit() {
    let dir = Scratch::new("memory-modules");
    let entry = write(
        &dir,
        "main.ty",
        "import doubling;\n\nfn main() {\n    print(doubling.f22(1));\n}\n",
    );
    let module = write(
        &dir,
        "doubling.ty",
        &(padding(40_000) + &doubling(22, true)),
    );
    let out = typhoon(&dir, &["check", "main.ty"], &[]);
    assert_stopped_at(&dir, &out, default_limit(entry + module));
}

#[test]
fn std_modules_do_not_raise_the_limit() {
    let dir = Scratch::new("memory-std");
    let source = "import std.json;\n\n".to_string() + &doubling_program(22);
    let bytes = write(&dir, "main.ty", &source);
    let out = typhoon(&dir, &["check", "main.ty"], &[]);
    assert_stopped_at(&dir, &out, default_limit(bytes));
}

#[test]
fn build_over_the_limit_writes_nothing() {
    let dir = Scratch::new("memory-build");
    let bytes = write(&dir, "main.ty", &doubling_program(22));
    write(&dir, "main", "an earlier build\n");
    write(&dir, "main.ll", "an earlier build's IR\n");
    fs::create_dir(dir.join("web")).expect("create web");
    write(&dir, "web/keep.txt", "an earlier wasm build\n");

    let native = typhoon(&dir, &["build", "main.ty", "-o", "main", "--emit-ir"], &[]);
    assert_stopped_at(&dir, &native, default_limit(bytes));
    let wasm = typhoon(
        &dir,
        &["build", "main.ty", "--target", "wasm", "-o", "web"],
        &[],
    );
    assert_stopped_at(&dir, &wasm, default_limit(bytes));
    let ir = typhoon(&dir, &["emit-ir", "main.ty", "-o", "main.ll"], &[]);
    assert_stopped_at(&dir, &ir, default_limit(bytes));

    assert_eq!(
        fs::read_to_string(dir.join("main")).expect("read main"),
        "an earlier build\n"
    );
    assert_eq!(
        fs::read_to_string(dir.join("main.ll")).expect("read main.ll"),
        "an earlier build's IR\n"
    );
    assert_eq!(entries(&dir.join("web")), ["keep.txt"]);
}

#[test]
fn run_over_the_limit_leaves_no_scratch_directory() {
    let dir = Scratch::new("memory-run");
    let bytes = write(&dir, "main.ty", &doubling_program(22));
    // `assert_stopped_at` finds the temp directory empty: no
    // `typhoon-build-*` was made.
    let out = typhoon(&dir, &["run", "main.ty"], &[]);
    assert_stopped_at(&dir, &out, default_limit(bytes));
}

/// Makes `dir` a toolchain whose `clang` writes `bytes` bytes of diagnostics
/// and fails, and returns the environment that selects it. The runtime and
/// Boehm GC archives are empty files: this `clang` never reads them.
fn noisy_toolchain(dir: &Scratch, bytes: usize) -> Vec<(&'static str, String)> {
    let clang = dir.join("clang");
    fs::write(
        &clang,
        format!("#!/bin/sh\nhead -c {bytes} /dev/zero | tr '\\000' x >&2\nexit 1\n"),
    )
    .expect("write the stand-in clang");
    fs::set_permissions(&clang, fs::Permissions::from_mode(0o755)).expect("make it executable");
    write(dir, "libtyphoon_runtime.a", "");
    write(dir, "libgc.a", "");
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    vec![
        ("TYPHOON_CLANG", path("clang")),
        ("TYPHOON_RUNTIME_LIB", path("libtyphoon_runtime.a")),
        (
            "TYPHOON_GC_LIB_DIR",
            dir.path().to_string_lossy().into_owned(),
        ),
    ]
}

#[test]
fn what_clang_prints_is_not_limited() {
    let dir = Scratch::new("memory-clang");
    write(&dir, "main.ty", "fn main() {\n    print(1);\n}\n");
    // 32 MiB of diagnostics, read into the compiler's memory under a limit of
    // 8 MiB: the limit is gone by the time `clang` starts.
    let mut env = noisy_toolchain(&dir, 32 * MIB);
    env.push(("TYPHOON_MEMORY_LIMIT", "8".to_string()));
    let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
    for args in [&["build", "main.ty", "-o", "main"][..], &["run", "main.ty"]] {
        let out = typhoon(&dir, args, &env);
        assert_eq!(out.code, 1, "{args:?}");
        assert!(
            out.stderr.starts_with("linking failed:\nxxxx"),
            "{args:?}: {:.200}",
            out.stderr
        );
        assert_eq!(out.stderr.len(), "linking failed:\n".len() + 32 * MIB + 1);
        assert_eq!(entries(&dir.join("tmp")), Vec::<String>::new(), "{args:?}");
    }
}

#[test]
fn environment_sets_a_fixed_limit() {
    let dir = Scratch::new("memory-fixed");
    write(&dir, "main.ty", &doubling_program(22));
    let out = typhoon(
        &dir,
        &["check", "main.ty"],
        &[("TYPHOON_MEMORY_LIMIT", "48")],
    );
    assert_stopped_at(&dir, &out, 48 * MIB);
}

#[test]
fn environment_turns_the_limit_off() {
    let dir = Scratch::new("memory-off");
    // Nineteen levels take some 400 MiB: past the default limit, which stops
    // them, and well within what a test may use.
    let bytes = write(&dir, "main.ty", &doubling_program(19));
    let default = typhoon(&dir, &["check", "main.ty"], &[]);
    assert_stopped_at(&dir, &default, default_limit(bytes));
    let empty = typhoon(&dir, &["check", "main.ty"], &[("TYPHOON_MEMORY_LIMIT", "")]);
    assert_stopped_at(&dir, &empty, default_limit(bytes));
    for off in ["off", "OFF"] {
        let out = typhoon(
            &dir,
            &["check", "main.ty"],
            &[("TYPHOON_MEMORY_LIMIT", off)],
        );
        assert_eq!(out.code, 0, "{off}: {}", out.stderr);
        assert_eq!(out.stderr, "");
    }
}

#[test]
fn unusable_limit_is_a_usage_error() {
    let dir = Scratch::new("memory-usage");
    write(&dir, "main.ty", "fn main() {\n    print(1);\n}\n");
    for value in ["lots", "0", "-5", "+5", " 5", "5 ", "1.5", " off"] {
        let out = typhoon(
            &dir,
            &["check", "main.ty"],
            &[("TYPHOON_MEMORY_LIMIT", value)],
        );
        assert_eq!(out.code, 2, "TYPHOON_MEMORY_LIMIT={value:?}");
        assert_eq!(
            out.stderr,
            format!(
                "error: TYPHOON_MEMORY_LIMIT must be a positive whole number of MiB, or `off`, \
                 not `{value}`\n"
            )
        );
    }
    if cfg!(target_pointer_width = "64") {
        let out = typhoon(
            &dir,
            &["check", "main.ty"],
            &[("TYPHOON_MEMORY_LIMIT", "17592186044416")],
        );
        assert_eq!(out.code, 2);
        assert_eq!(
            out.stderr,
            "error: TYPHOON_MEMORY_LIMIT is too large: `17592186044416` MiB, where the most is \
             17592186044415 MiB\n"
        );
    }
}

#[test]
fn help_describes_the_limit() {
    let dir = Scratch::new("memory-help");
    let out = typhoon(&dir, &["--help"], &[]);
    assert_eq!(out.code, 0);
    assert!(
        out.stdout.contains(
            "TYPHOON_MEMORY_LIMIT  The most memory compiling may take, on Unix: a positive \
             whole number of MiB, or `off` for no limit [default: grows with the size of the \
             program]"
        ),
        "{}",
        out.stdout
    );
}
