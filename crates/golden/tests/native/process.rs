//! Tests of RFC-0017 `std.process`, synchronous subprocess execution (§4.11 #2,
//! §7 #3–#4):
//! 1 MiB stdin/stdout/stderr deadlock stress, `SIGPIPE` restoration, known-fd
//! `FD_CLOEXEC` hygiene, pre-spawn stdout flush, `EPIPE` on `stdin`, `status()`
//! `SIGINT` guard (`SIG_DFL`, `SIG_IGN`, `signal.catch_shutdown()`), `PATH`
//! isolation / unset `PATH` / `ENOEXEC` / `000`-mode `PATH` dir, arguments that
//! are not UTF-8 through several processes, and the shared libraries of a
//! program.

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::build::clang;
use crate::compiler::Compiler;
use crate::deps;
use crate::proc::{KillOnDrop, run_raw, run_text, unprivileged};
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::streams::{recv_line, spawn_line_reader};

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        deadlock_stress_1mib_stdin_stdout_stderr,
        sigpipe_restored_in_child,
        runtime_fd_not_inherited_by_child,
        pre_spawn_stdout_flushed_before_status_child,
        epipe_on_stdin_returns_ok_with_child_stderr,
        status_sigint_guard_dfl,
        status_sigint_guard_ign,
        status_sigint_guard_catch_shutdown,
        path_isolation_and_unset_path,
        path_enoexec_direct_and_bare_name,
        path_unsearchable_dir_errno_parity,
        raw_arguments_pass_through_every_process_unchanged,
        raw_arguments_with_a_nul_start_nothing,
        std_process_binary_has_no_extra_dynamic_dependencies,
    ]
}

const HARD_TIMEOUT: Duration = Duration::from_secs(15);

fn run_bin(
    bin: &Path,
    args: &[&str],
    env_overrides: &[(&str, Option<&str>)],
) -> (i32, String, String) {
    let mut cmd = Command::new(bin);
    cmd.args(args);
    for &(k, v) in env_overrides {
        match v {
            Some(val) => {
                cmd.env(k, val);
            }
            None => {
                cmd.env_remove(k);
            }
        }
    }
    run_text(&mut cmd, HARD_TIMEOUT)
}

/// Compiles the C program `source` to `dir/name`.
fn build_c(name: &str, source: &str, dir: &Path) -> PathBuf {
    let file = dir.join(format!("{name}.c"));
    std::fs::write(&file, source).expect("write the C source");
    let bin = dir.join(name);
    let mut cc = clang();
    let status = cc.arg(&file).arg("-o").arg(&bin).status();
    assert!(
        status.expect("run clang").success(),
        "clang failed to compile {name}.c"
    );
    bin
}

// -- 1. Deadlock stress: >= 1 MiB simultaneous stdin / stdout / stderr ------

/// Reads 4 KiB chunks from stdin and writes each chunk immediately to both
/// stdout and stderr before reading the next chunk, forcing true concurrent
/// 3-way pipe multiplexing over >16x OS pipe buffers.
const STREAM_BOTH_C: &str = r#"
#include <errno.h>
#include <unistd.h>
static int write_all(int fd, const char *buf, ssize_t len) {
    ssize_t off = 0;
    while (off < len) {
        ssize_t n = write(fd, buf + off, (size_t)(len - off));
        if (n < 0) {
            if (errno == EINTR) continue;
            return -1;
        }
        off += n;
    }
    return 0;
}
int main(void) {
    char buf[4096];
    for (;;) {
        ssize_t n = read(0, buf, sizeof(buf));
        if (n == 0) return 0;
        if (n < 0) {
            if (errno == EINTR) continue;
            return 1;
        }
        if (write_all(1, buf, n) != 0) return 2;
        if (write_all(2, buf, n) != 0) return 3;
    }
}
"#;

fn deadlock_stress_1mib_stdin_stdout_stderr(cc: &Compiler) {
    let scratch = Scratch::new("proc-deadlock");
    let helper_bin = build_c("stream_both", STREAM_BOTH_C, scratch.path());
    let parent_src = r#"
import std.env;
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let helper = env.args()[0];
    let chunk = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let mut payload = b"";
    let mut i = 0;
    while i < 16384 {
        payload.extend(chunk);
        i += 1;
    }
    let out = process.command(helper).stdin(payload).output()?;
    let so = out.stdout();
    let se = out.stderr();
    print(out.status().success(), len(so), len(se), so == payload, se == payload);
    return Ok(None);
}
"#;
    let parent_bin = cc.build_source("stress_parent", parent_src, scratch.path());
    let helper_str = helper_bin.to_str().expect("utf8 path");
    let (code, stdout, stderr) = run_bin(&parent_bin, &[helper_str], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "True 1048576 1048576 True True\n");
}

// -- 2. SIGPIPE restored to SIG_DFL in spawned children ---------------------

/// Writes to a closed pipe: guaranteed to deliver SIGPIPE immediately if
/// SIGPIPE == SIG_DFL.
const PIPE_WRITER_C: &str = r#"
#include <unistd.h>
int main(void) {
    int fds[2];
    if (pipe(fds) != 0) return 99;
    close(fds[0]);
    char c = 'x';
    ssize_t n = write(fds[1], &c, 1);
    return n < 0 ? 42 : 43;
}
"#;

fn sigpipe_restored_in_child(cc: &Compiler) {
    let scratch = Scratch::new("proc-sigpipe");
    let writer_bin = build_c("pipe_writer", PIPE_WRITER_C, scratch.path());
    let parent_src = r#"
import std.env;
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let bin = env.args()[0];
    let out = process.command(bin).output()?;
    let st = out.status();
    print(st.success(), st.code(), st.signal(), st.exit_code());
    return Ok(None);
}
"#;
    let parent_bin = cc.build_source("sigpipe_parent", parent_src, scratch.path());
    let (code, stdout, stderr) = run_bin(&parent_bin, &[writer_bin.to_str().unwrap()], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    let sigpipe = libc::SIGPIPE;
    assert_eq!(
        stdout,
        format!("False None {sigpipe} {}\n", 128 + sigpipe),
        "child must die by SIGPIPE (not ignore it)"
    );
}

// -- 3. FD hygiene: known runtime fd is not inherited by child --------------

fn runtime_fd_not_inherited_by_child(cc: &Compiler) {
    let scratch = Scratch::new("proc-fd-hygiene");
    let probe_c = scratch.join("fd_probe.c");
    std::fs::write(
        &probe_c,
        r#"
#include <errno.h>
#include <fcntl.h>
#include <unistd.h>

int probe_peek_next_fd(void) {
    int fd = dup(0);
    if (fd >= 0) close(fd);
    return fd;
}

int probe_fd_is_open(int fd) {
    return fcntl(fd, F_GETFD) >= 0 ? 1 : 0;
}
"#,
    )
    .expect("write fd_probe.c");

    let main_ty = scratch.join("main.ty");
    std::fs::write(
        &main_ty,
        r#"
import std.io;
import std.net;
import std.process;

@link("fd_probe.c")
extern probe {
    fn probe_peek_next_fd() -> c_int;
    fn probe_fd_is_open(fd: c_int) -> c_int;
}

fn main() -> Result<None, io.IoError> {
    let expected_fd = probe.probe_peek_next_fd();
    let ln = net.listen("127.0.0.1:0")?;
    let parent_open = probe.probe_fd_is_open(expected_fd);
    let out = process.command("/bin/sh")
        .args(["-c", f"if (exec 9>&{expected_fd}) 2>/dev/null; then printf OPEN; else printf CLOSED; fi"])
        .output()?;
    ln.close();
    print(parent_open, out.status().success(), out.stdout().decode_lossy());
    return Ok(None);
}
"#,
    )
    .expect("write main.ty");
    let bin = scratch.join("fd_hygiene");
    cc.build(&main_ty, &bin, &[]).expect("compile fd_hygiene");
    let (code, stdout, stderr) = run_bin(&bin, &[], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "1 True CLOSED\n");
}

// -- 4. Pre-spawn stdout flush before status() ------------------------------

fn pre_spawn_stdout_flushed_before_status_child(cc: &Compiler) {
    let scratch = Scratch::new("proc-flush");
    let src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    print("BEFORE");
    let st = process.command("/bin/sh").args(["-c", "printf 'AFTER\\n'"]).status()?;
    print(st.exit_code());
    return Ok(None);
}
"#;
    let bin = cc.build_source("flush_test", src, scratch.path());
    let (code, stdout, stderr) = run_bin(&bin, &[], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "BEFORE\nAFTER\n0\n");
}

// -- 5. EPIPE on stdin returns Ok(Output) with stderr intact ----------------

fn epipe_on_stdin_returns_ok_with_child_stderr(cc: &Compiler) {
    let scratch = Scratch::new("proc-epipe");
    let src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let chunk = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let mut big = b"";
    let mut i = 0;
    while i < 16384 {
        big.extend(chunk);
        i += 1;
    }
    let out = process.command("/bin/sh")
        .args(["-c", "printf 'early-diag' >&2; exit 7"])
        .stdin(big)
        .output()?;
    print(out.status().code(), out.stderr().decode_lossy());
    return Ok(None);
}
"#;
    let bin = cc.build_source("epipe_test", src, scratch.path());
    let (code, stdout, stderr) = run_bin(&bin, &[], &[]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "7 early-diag\n");
}

// -- 6. status() SIGINT guard: SIG_DFL, SIG_IGN, and catch_shutdown() -------

fn spawn_pgrp_sigint_dfl(bin: &Path) -> KillOnDrop {
    let mut cmd = Command::new(bin);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // SAFETY: `pre_exec` calls only async-signal-safe `libc::signal`.
    unsafe {
        cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            Ok(())
        });
    }
    KillOnDrop::new_pgrp(cmd.spawn().expect("spawn pgrp child"), false)
}

fn status_sigint_guard_dfl(cc: &Compiler) {
    let scratch = Scratch::new("proc-sigint-dfl");
    let dfl_src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let st = process.command("/bin/sh")
        .args(["-c", "printf 'READY\\n'; sleep 10"])
        .status()?;
    print("DONE", st.code(), st.signal(), st.exit_code());
    return Ok(None);
}
"#;
    let dfl_bin = cc.build_source("sigint_dfl", dfl_src, scratch.path());
    let mut child = spawn_pgrp_sigint_dfl(&dfl_bin);
    let out_rx = spawn_line_reader(child.child.stdout.take().expect("stdout"));
    assert_eq!(recv_line(&out_rx, HARD_TIMEOUT, "READY"), "READY\n");
    let neg_pgid = -(child.child.id() as libc::pid_t);
    // SAFETY: `neg_pgid` is the child's own process group created via `process_group(0)`.
    assert_eq!(unsafe { libc::kill(neg_pgid, libc::SIGINT) }, 0);
    let done = recv_line(&out_rx, HARD_TIMEOUT, "DONE");
    let st = child.wait_within(HARD_TIMEOUT);
    assert!(st.success(), "parent must survive SIGINT and exit 0");
    out_rx.assert_end(HARD_TIMEOUT);
    assert_eq!(
        done,
        format!("DONE None {} {}\n", libc::SIGINT, 128 + libc::SIGINT)
    );
}

fn status_sigint_guard_ign(cc: &Compiler) {
    let scratch = Scratch::new("proc-sigint-ign");
    let ign_src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let st = process.command("/bin/sh")
        .args(["-c", "kill -INT $$; printf 'SURVIVED\\n'"])
        .status()?;
    print("IGN", st.code());
    return Ok(None);
}
"#;
    let ign_bin = cc.build_source("sigint_ign", ign_src, scratch.path());
    let mut ign_cmd = Command::new(&ign_bin);
    ign_cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: `pre_exec` calls only async-signal-safe `libc::signal`.
    unsafe {
        ign_cmd.pre_exec(|| {
            libc::signal(libc::SIGINT, libc::SIG_IGN);
            Ok(())
        });
    }
    let mut ign_child = KillOnDrop::new(ign_cmd.spawn().expect("spawn sigint_ign"));
    let ign_rx = spawn_line_reader(ign_child.child.stdout.take().expect("stdout"));
    let ign_st = ign_child.wait_within(HARD_TIMEOUT);
    assert!(ign_st.success());
    let ign_out = ign_rx.rest(HARD_TIMEOUT);
    assert_eq!(ign_out, b"SURVIVED\nIGN 0\n", "{}", ign_out.escape_ascii());
}

fn status_sigint_guard_catch_shutdown(cc: &Compiler) {
    let scratch = Scratch::new("proc-sigint-catch");
    let catch_src = r#"
import std.io;
import std.process;
import std.signal;

fn main() -> Result<None, io.IoError> {
    signal.catch_shutdown();
    let st = process.command("/bin/sh")
        .args(["-c", "printf 'READY\\n'; sleep 10"])
        .status()?;
    print("CATCH", signal.shutdown_requested(), st.signal(), st.exit_code());
    return Ok(None);
}
"#;
    let catch_bin = cc.build_source("sigint_catch", catch_src, scratch.path());
    let mut catch_child = spawn_pgrp_sigint_dfl(&catch_bin);
    let catch_rx = spawn_line_reader(catch_child.child.stdout.take().expect("stdout"));
    assert_eq!(recv_line(&catch_rx, HARD_TIMEOUT, "READY"), "READY\n");
    let neg_pgid = -(catch_child.child.id() as libc::pid_t);
    // SAFETY: `neg_pgid` is the child's own process group.
    assert_eq!(unsafe { libc::kill(neg_pgid, libc::SIGINT) }, 0);
    let line = recv_line(&catch_rx, HARD_TIMEOUT, "CATCH");
    let catch_st = catch_child.wait_within(HARD_TIMEOUT);
    assert!(catch_st.success());
    catch_rx.assert_end(HARD_TIMEOUT);
    assert_eq!(
        line,
        format!("CATCH True {} {}\n", libc::SIGINT, 128 + libc::SIGINT)
    );
}

// -- 7. PATH isolation, unset PATH, ENOEXEC, and 000 PATH directory ---------

fn path_isolation_and_unset_path(cc: &Compiler) {
    let scratch = Scratch::new("proc-path-iso");
    let bin_dir = scratch.join("bin");
    std::fs::create_dir(&bin_dir).expect("mkdir bin");
    let tool_src = r#"
import std.env;

fn main() {
    print(env.get("PATH"), env.get("PARENT_TAG"));
}
"#;
    let _tool = cc.build_source("ty_probe_tool", tool_src, &bin_dir);

    let src = r#"
import std.env;
import std.process;

fn main() {
    let mode = env.args()[0];
    if mode == "override" {
        let o1 = process.command("ty_probe_tool").env("PATH", "/child-only").output();
        if o1 is Ok {
            print("o1", o1.stdout().decode_lossy().strip());
        } else {
            print("o1-err", o1.message());
        }
        let o2 = process.command("ty_probe_tool").env_clear().output();
        if o2 is Ok {
            print("o2", o2.stdout().decode_lossy().strip());
        } else {
            print("o2-err", o2.message());
        }
    } else {
        let o = process.command("sh").args(["-c", "printf 'UNSET_OK'"]).output();
        if o is Ok {
            print("unset", o.stdout().decode_lossy());
        } else {
            print("unset-err", o.message());
        }
    }
}
"#;
    let bin = cc.build_source("path_iso", src, scratch.path());
    let path_str = format!("{}:/bin:/usr/bin", bin_dir.display());
    let (code, stdout, stderr) = run_bin(
        &bin,
        &["override"],
        &[("PATH", Some(&path_str)), ("PARENT_TAG", Some("yes"))],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "o1 /child-only yes\no2 None None\n");

    let (code, stdout, stderr) = run_bin(&bin, &["unset"], &[("PATH", None)]);
    assert_eq!(code, 0, "stderr: {stderr}");
    assert_eq!(stdout, "unset UNSET_OK\n");
}

const PATH_EDGE_SRC: &str = r#"
import std.env;
import std.process;

fn main() {
    let o = process.command(env.args()[0]).output();
    if o is Ok {
        print("ok", o.stdout().decode_lossy());
    } else {
        print("err", o.message());
    }
}
"#;

fn path_enoexec_direct_and_bare_name(cc: &Compiler) {
    let scratch = Scratch::new("proc-path-enoexec");
    let bin_dir = scratch.join("bin");
    std::fs::create_dir(&bin_dir).expect("mkdir bin");
    let no_shebang = bin_dir.join("ty_no_shebang");
    std::fs::write(&no_shebang, "printf 'FALLBACK'\n").expect("write no_shebang");
    std::fs::set_permissions(&no_shebang, std::fs::Permissions::from_mode(0o755))
        .expect("chmod no_shebang");

    let bin = cc.build_source("path_enoexec", PATH_EDGE_SRC, scratch.path());
    let path_str = format!("{}:/bin:/usr/bin", bin_dir.display());

    // Direct path (contains '/', uses `posix_spawn`): ENOEXEC -> `other error` on both OSes.
    let (code, stdout, stderr) = run_bin(
        &bin,
        &[no_shebang.to_str().unwrap()],
        &[("PATH", Some(&path_str))],
    );
    assert_eq!(code, 0, "stderr: {stderr}");
    assert!(
        stdout.contains("err") && stdout.contains("other error"),
        "direct path without shebang must fail with ENOEXEC/other error, got: {stdout}"
    );

    // Bare name (no '/', uses `posix_spawnp`): Linux returns ENOEXEC (`other error`),
    // while macOS Darwin falls back to `/bin/sh` and executes the script (RFC-0017 §4.11 #3, §7 #3).
    let (code, stdout, stderr) = run_bin(&bin, &["ty_no_shebang"], &[("PATH", Some(&path_str))]);
    assert_eq!(code, 0, "stderr: {stderr}");
    #[cfg(target_os = "linux")]
    assert_eq!(stdout, "err run ty_no_shebang: other error\n");
    #[cfg(target_os = "macos")]
    assert_eq!(stdout, "ok FALLBACK\n");
}

fn path_unsearchable_dir_errno_parity(cc: &Compiler) {
    let scratch = Scratch::new("proc-path-000");
    let locked_dir = scratch.join("locked");
    std::fs::create_dir(&locked_dir).expect("mkdir locked");
    std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o000))
        .expect("chmod locked 000");

    let bin = cc.build_source("path_locked", PATH_EDGE_SRC, scratch.path());
    // Root would search the directory all the same.
    let mut cmd = Command::new(&bin);
    cmd.arg("nonexistent_probe_xyz").env("PATH", &locked_dir);
    let (code, stdout, stderr) = run_text(unprivileged(&mut cmd), HARD_TIMEOUT);
    let _ = std::fs::set_permissions(&locked_dir, std::fs::Permissions::from_mode(0o755));
    assert_eq!(code, 0, "stderr: {stderr}");
    // RFC-0017 §4.11 #3, §7 #3(d): glibc reports `EACCES`, macOS reports `ENOENT`.
    #[cfg(target_os = "linux")]
    assert_eq!(stdout, "err run nonexistent_probe_xyz: permission denied\n");
    #[cfg(target_os = "macos")]
    assert_eq!(stdout, "err run nonexistent_probe_xyz: not found\n");
}

// -- Arguments as bytes: `env.args_bytes`, `Command.arg_bytes` / `args_bytes` --

/// Prints every argument on a line of its own: its length and its bytes in hex.
const SHOW_ARGS_C: &str = r#"
#include <stdio.h>
#include <string.h>
int main(int argc, char **argv) {
    for (int i = 1; i < argc; i++) {
        printf("%zu:", strlen(argv[i]));
        for (const char *p = argv[i]; *p; p++) printf("%02x", (unsigned char)*p);
        printf("\n");
    }
    return 0;
}
"#;

/// Started with a program and its arguments, it runs itself with all of them,
/// and that process runs the program: once through `args_bytes`, and once
/// through `arg_bytes`.
const RELAY_SRC: &str = r#"
import std.env;
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let raw = env.args_bytes();
    print(len(raw), [byte for byte in raw[1]], len(env.args()[1]));
    if env.get("RELAYED") is None {
        let again = process.command(env.current_exe()?).env("RELAYED", "1");
        process.exit(again.args_bytes(raw).status()?.exit_code());
    }
    let cmd = process.command(env.args()[0]);
    for i in range(1, len(raw)) {
        cmd.arg_bytes(raw[i]);
    }
    process.exit(cmd.status()?.exit_code());
}
"#;

fn raw_arguments_pass_through_every_process_unchanged(cc: &Compiler) {
    let scratch = Scratch::new("proc-raw-args");
    let show_args = build_c("show_args", SHOW_ARGS_C, scratch.path());
    let relay = cc.build_source("relay", RELAY_SRC, scratch.path());

    let every_byte: Vec<u8> = (1..=255).collect();
    let args: [&[u8]; 8] = [
        b"caf\xe9",
        b"",
        b"\xff\xfe\x80",
        b"\xed\xa0\x80\xf4\x90\x80\x80",
        "台风 café".as_bytes(),
        b"--",
        &every_byte,
        b"",
    ];
    let mut command = Command::new(&relay);
    command.arg(&show_args).args(args.map(OsStr::from_bytes));
    command.env_remove("RELAYED");
    let out = run_raw(&mut command, b"", HARD_TIMEOUT);

    // What both processes of the program read, of which `env.args` has U+FFFD
    // in place of the last byte, and then the arguments as C has them.
    let mut expected = "9 [99, 97, 102, 233] 4\n".repeat(2);
    for arg in args {
        let hex: String = arg.iter().map(|byte| format!("{byte:02x}")).collect();
        expected += &format!("{}:{hex}\n", arg.len());
    }
    out.assert_is(0, expected.as_bytes(), b"");
}

fn raw_arguments_with_a_nul_start_nothing(cc: &Compiler) {
    let src = r#"
import std.env;
import std.process;

fn show(what: str, cmd: process.Command) {
    let output = cmd.output();
    let first = if output is Ok { "ran" } else { output.message() };
    print(what, first);
    let status = cmd.status();
    let second = if status is Ok { "ran" } else { status.message() };
    print(what, second);
}

fn main() {
    let raw = env.args_bytes()[0];
    show("without", process.command("show_args").arg_bytes(raw));
    raw.append(0);
    show("arg_bytes", process.command("show_args").arg_bytes(raw));
    raw.extend(b"tail");
    show("args_bytes", process.command("show_args").args_bytes([b"first", raw]));
}
"#;
    let scratch = Scratch::new("proc-raw-args-nul");
    build_c("show_args", SHOW_ARGS_C, scratch.path());
    let bin = cc.build_source("nul_args", src, scratch.path());
    let mut command = Command::new(&bin);
    command.arg(OsStr::from_bytes(b"caf\xe9"));
    command.env("PATH", scratch.path());
    let refused = "other error\n";
    let out = run_raw(&mut command, b"", HARD_TIMEOUT);
    // `status` leaves the output of the program where it is; `output` takes it.
    let expected = format!(
        "without ran\n4:636166e9\nwithout ran\n\
         arg_bytes run show_args: {refused}arg_bytes run show_args: {refused}\
         args_bytes run show_args: {refused}args_bytes run show_args: {refused}"
    );
    out.assert_is(0, expected.as_bytes(), b"");
}

// -- 8. Shared libraries of a program ---------------------------------------

fn std_process_binary_has_no_extra_dynamic_dependencies(cc: &Compiler) {
    let scratch = Scratch::new("proc-deps");
    let src = r#"
import std.io;
import std.process;

fn main() -> Result<None, io.IoError> {
    let out = process.command("/bin/sh").args(["-c", "exit 0"]).output()?;
    print(out.status().success());
    return Ok(None);
}
"#;
    deps::assert_system_only(&cc.build_source("proc_deps", src, scratch.path()));
}
