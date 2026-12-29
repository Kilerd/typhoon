//! Diagnostics in colour, as a user gets them: what `--color`, `NO_COLOR`,
//! `CLICOLOR_FORCE` and `TERM` decide, on a pipe and on a real terminal, and
//! that colour adds escape sequences to the plain text and changes nothing else.
//!
//! The layouts are tested by the compiler itself (`compiler/diag/`), and so are
//! the rules for every combination of the settings (`compiler/driver/`).

use std::fs::File;
use std::io::{self, ErrorKind, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::compiler::{Compiler, RUNTIME_LIB};
use crate::proc::{effective_status, finish, run_text, spawn_with_default_signals};
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::streams::text;

/// How long one command may take.
const LIMIT: Duration = Duration::from_secs(60);

/// What starts every escape sequence.
const ESC: char = '\x1b';

pub(super) fn tests() -> Vec<Test> {
    tests![
        a_pipe_gets_plain_text,
        always_adds_nothing_but_colours,
        source_that_does_not_parse_is_coloured_too,
        escape_characters_of_the_input_are_shown,
        no_color_only_counts_for_auto,
        clicolor_force_only_counts_for_auto,
        empty_and_zero_settings_ask_for_nothing,
        an_unknown_choice_is_a_usage_error,
        only_diagnostics_are_coloured,
        a_terminal_gets_colours,
        only_the_terminal_of_stderr_counts,
        a_screen_is_read_up_to_a_zero_byte_and_no_longer_than_allowed,
        fmt_follows_the_same_rules,
    ]
}

/// A program with errors that need every part of the layout: wide characters,
/// a label over several lines, help, and labels in two files.
const MAIN: &str = r#"import shapes;

fn main() {
    let name = "中文✅"; print(name, totl);
    shapes.add_to([1], [2]);
    let n = match 1 {
        _ => { return; }
    };
    print(n);
}
"#;
const SHAPES: &str = "pub fn add_to<T>(mut x: T, y: T) {\n    x += y;\n}\n";

/// A directory with that program.
fn rejected_program() -> Scratch {
    let dir = Scratch::new("diag-color");
    std::fs::write(dir.join("main.ty"), MAIN).expect("write main.ty");
    std::fs::write(dir.join("shapes.ty"), SHAPES).expect("write shapes.ty");
    dir
}

/// The compiler with `args`, in `dir`. Of the settings that decide on colour, it
/// has only those in `vars`, and the name of a terminal that can show it.
fn command(cc: &Compiler, dir: &Scratch, vars: &[(&str, &str)], args: &[&str]) -> Command {
    let mut command = cc.command();
    command.args(args).current_dir(dir.path());
    command.env_remove("TYPHOON_TIMINGS");
    command.env(RUNTIME_LIB, &cc.runtime_lib);
    command.env_remove("NO_COLOR").env_remove("CLICOLOR_FORCE");
    command.env("TERM", "xterm-256color");
    command.envs(vars.iter().copied());
    command
}

/// Runs [`command`] with pipes, expects it to fail with `code` and to print
/// nothing on stdout, and returns its stderr.
fn stderr_of(
    cc: &Compiler,
    dir: &Scratch,
    vars: &[(&str, &str)],
    args: &[&str],
    code: i32,
) -> String {
    let (status, stdout, stderr) = run_text(&mut command(cc, dir, vars, args), LIMIT);
    assert_eq!((status, &*stdout), (code, ""), "{args:?}: {stderr}");
    stderr
}

/// `text` without its colours: every `ESC [ ... m` of digits and `;`.
fn strip(text: &str) -> String {
    let mut parts = text.split("\x1b[");
    let mut plain = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (codes, rest) = part.split_once('m').expect("the end of a colour");
        let is_colour = codes.bytes().all(|b| b.is_ascii_digit() || b == b';');
        assert!(is_colour, "not a colour: {codes:?} in {text:?}");
        plain.push_str(rest);
    }
    assert!(!plain.contains(ESC), "another escape sequence in {text:?}");
    plain
}

/// `colored` is `plain` in colour, and has the colours of an error.
fn assert_colored(colored: &str, plain: &str) {
    assert_eq!(strip(colored), plain);
    assert!(!plain.contains(ESC), "{plain:?}");
    for part in [
        "\x1b[1;31merror\x1b[0m\x1b[1m: ",
        "\x1b[1;34m--> \x1b[0m",
        "\x1b[1;34m|\x1b[0m",
        "\x1b[1;31m^",
    ] {
        assert!(colored.contains(part), "no {part:?} in {colored:?}");
    }
    for line in colored.lines() {
        let (starts, ends) = (line.matches("\x1b[1").count(), line.matches("\x1b[0m"));
        assert_eq!(starts, ends.count(), "colours not in pairs: {line:?}");
    }
}

/// Runs `check` on the rejected program with `vars` and `--color` as `choice`,
/// if there is one, and tells whether the output is in colour.
fn is_colored(cc: &Compiler, vars: &[(&str, &str)], choice: Option<&str>) -> bool {
    let dir = rejected_program();
    let plain = stderr_of(cc, &dir, &[], &["check", "main.ty"], 1);
    let option = choice.map(|choice| format!("--color={choice}"));
    let args: Vec<&str> = ["check", "main.ty"]
        .into_iter()
        .chain(option.as_deref())
        .collect();
    let shown = stderr_of(cc, &dir, vars, &args, 1);
    if shown == plain {
        return false;
    }
    assert_colored(&shown, &plain);
    true
}

// -- pipes ------------------------------------------------------------------

fn a_pipe_gets_plain_text(cc: &Compiler) {
    let dir = rejected_program();
    for name in ["check", "build", "run", "emit-ir", "dump-hir"] {
        let plain = stderr_of(cc, &dir, &[], &[name, "main.ty"], 1);
        assert!(plain.starts_with("error: "), "{name}: {plain}");
        assert!(!plain.contains(ESC), "{name}: {plain:?}");
        let auto = stderr_of(cc, &dir, &[], &[name, "--color=auto", "main.ty"], 1);
        assert_eq!(auto, plain, "{name}");
    }
}

fn always_adds_nothing_but_colours(cc: &Compiler) {
    let dir = rejected_program();
    for name in ["check", "build", "run", "emit-ir", "dump-hir"] {
        let plain = stderr_of(cc, &dir, &[], &[name, "main.ty", "--color=never"], 1);
        for args in [
            &[name, "--color=always", "main.ty"][..],
            &[name, "main.ty", "--color", "always"],
            &["--color=always", name, "main.ty"],
            &["--color", "always", name, "main.ty"],
        ] {
            let colored = stderr_of(cc, &dir, &[], args, 1);
            assert_colored(&colored, &plain);
            // The source is in the colour of the terminal, down to the last
            // character, with the marks of the second label and the note below.
            for part in [
                "|\x1b[0m     let name = \"中文✅\"; print(name, totl);\n",
                "\x1b[1;34m::: \x1b[0mmain.ty:5:",
                "\x1b[1;34m-",
                "\x1b[1;31m|_____^\x1b[0m",
                "\x1b[1;34m= \x1b[0m\x1b[1;36mhelp\x1b[0m: ",
            ] {
                assert!(colored.contains(part), "no {part:?} in {colored}");
            }
        }
    }
}

fn source_that_does_not_parse_is_coloured_too(cc: &Compiler) {
    let dir = Scratch::new("diag-color-broken");
    std::fs::write(dir.join("lexical.ty"), "fn main() {\n    print(\"a);\n}\n").expect("write");
    std::fs::write(dir.join("syntax.ty"), "fn main() {\n    print(1 2);\n}\n").expect("write");
    let commands = [
        "check", "build", "run", "emit-ir", "fmt", "dump-hir", "dump-ast",
    ];
    let lexical = commands.iter().chain(&["dump-tokens"]);
    let cases = lexical
        .map(|name| (name, "lexical.ty"))
        .chain(commands.iter().map(|name| (name, "syntax.ty")));
    for (name, file) in cases {
        let plain = stderr_of(cc, &dir, &[], &[name, file], 1);
        let colored = stderr_of(cc, &dir, &[], &[name, file, "--color=always"], 1);
        assert_colored(&colored, &plain);
        let never = stderr_of(
            cc,
            &dir,
            &[("CLICOLOR_FORCE", "1")],
            &[name, file, "--color=never"],
            1,
        );
        assert_eq!(never, plain, "{name} {file}");
    }
}

/// An escape sequence in a file name, in the source, in an argument or in the
/// environment reaches no terminal: its first character is shown as `␛`, with
/// colour and without.
fn escape_characters_of_the_input_are_shown(cc: &Compiler) {
    let dir = Scratch::new("diag-color-escape");
    let file = "a\x1b[31m.ty";
    let source = "fn main() {\n    print(\"\x1b[32m\", totl);\n}\n";
    std::fs::write(dir.join(file), source).expect("write");
    let plain = stderr_of(cc, &dir, &[], &["check", file], 1);
    let colored = stderr_of(cc, &dir, &[], &["check", file, "--color=always"], 1);
    assert_colored(&colored, &plain);
    for part in ["a␛[31m.ty:2:", "print(\"␛[32m\", totl);"] {
        assert!(plain.contains(part), "no {part:?} in {plain:?}");
        assert!(colored.contains(part), "no {part:?} in {colored:?}");
    }
    let limit = ("TYPHOON_MEMORY_LIMIT", "\x1b[31m");
    for (vars, args, start) in [
        (
            &[][..],
            ["check", file, "--color=\x1b[31m"],
            "error: invalid value '␛[31m' for ",
        ),
        (
            &[],
            ["build", file, "--target=\x1b[31m"],
            "error: unknown target `␛[31m`: ",
        ),
        (
            &[],
            ["check", "--color=auto", "missing\x1b[31m.ty"],
            "error: cannot read `missing␛[31m.ty`: ",
        ),
        (
            &[limit],
            ["check", "--color=auto", file],
            "error: TYPHOON_MEMORY_LIMIT ",
        ),
    ] {
        let vars = [vars, &[("CLICOLOR_FORCE", "1")]].concat();
        let stderr = stderr_of(cc, &dir, &vars, &args, 2);
        assert!(stderr.starts_with(start), "{args:?}: {stderr:?}");
        assert!(stderr.contains("␛[31m"), "{args:?}: {stderr:?}");
        assert!(!stderr.contains(ESC), "{args:?}: {stderr:?}");
    }
}

fn no_color_only_counts_for_auto(cc: &Compiler) {
    let no_color = ("NO_COLOR", "1");
    let force = ("CLICOLOR_FORCE", "1");
    assert!(!is_colored(cc, &[no_color], None));
    assert!(!is_colored(cc, &[no_color, force], None));
    assert!(!is_colored(cc, &[no_color, force], Some("auto")));
    // Any value but the empty one counts, even `0`.
    assert!(!is_colored(cc, &[("NO_COLOR", "0"), force], None));
    assert!(is_colored(cc, &[no_color], Some("always")));
    assert!(is_colored(
        cc,
        &[no_color, ("TERM", "dumb")],
        Some("always")
    ));
}

fn clicolor_force_only_counts_for_auto(cc: &Compiler) {
    let force = ("CLICOLOR_FORCE", "1");
    assert!(is_colored(cc, &[force], None));
    assert!(is_colored(cc, &[force], Some("auto")));
    assert!(is_colored(cc, &[force, ("TERM", "dumb")], None));
    assert!(!is_colored(cc, &[force], Some("never")));
}

fn empty_and_zero_settings_ask_for_nothing(cc: &Compiler) {
    assert!(!is_colored(cc, &[("CLICOLOR_FORCE", "0")], None));
    assert!(!is_colored(cc, &[("CLICOLOR_FORCE", "")], None));
    assert!(!is_colored(cc, &[("NO_COLOR", "")], None));
    let force = ("CLICOLOR_FORCE", "1");
    assert!(is_colored(cc, &[("NO_COLOR", ""), force], None));
}

fn an_unknown_choice_is_a_usage_error(cc: &Compiler) {
    let dir = rejected_program();
    let message = "error: invalid value 'bogus' for '--color <WHEN>': \
                   expected auto, always or never\n";
    for args in [
        &["check", "main.ty", "--color=bogus"][..],
        &["check", "--color", "bogus", "main.ty"],
        &["--color=bogus", "check", "main.ty"],
        &["build", "main.ty", "--color=bogus"],
        &["run", "main.ty", "--color=bogus"],
        &["emit-ir", "main.ty", "--color=bogus"],
        &["fmt", "main.ty", "--color=bogus"],
    ] {
        let stderr = stderr_of(cc, &dir, &[], args, 2);
        assert!(stderr.starts_with(message), "{args:?}: {stderr}");
    }
    for args in [
        &["check", "main.ty", "--color"][..],
        &["check", "main.ty", "--color="],
    ] {
        let stderr = stderr_of(cc, &dir, &[], args, 2);
        assert!(stderr.starts_with("error: a value is required"), "{stderr}");
    }
}

/// Messages without a place in a source file are plain text, and what goes to
/// stdout never has colours.
fn only_diagnostics_are_coloured(cc: &Compiler) {
    let dir = rejected_program();
    std::fs::write(dir.join("hello.ty"), "fn main() {\n    print(1);\n}\n").expect("write");
    for args in [
        &["check", "absent.ty"][..],
        &["check", "main.ty", "--nope"],
        &["fmt", "--check", "--stdout", "main.ty"],
    ] {
        let plain = stderr_of(cc, &dir, &[], args, 2);
        let forced = stderr_of(cc, &dir, &[("CLICOLOR_FORCE", "1")], args, 2);
        assert_eq!(forced, plain, "{args:?}");
    }
    // `--help` ends the command line, so the option has to come before it.
    for args in [
        &["check", "--color=always", "--help"][..],
        &["--color=always", "--help"],
        &["--color=always", "help", "check"],
        &["emit-ir", "hello.ty", "--color=always"],
        &["dump-ast", "hello.ty", "--color=always"],
    ] {
        let (code, stdout, stderr) = run_text(&mut command(cc, &dir, &[], args), LIMIT);
        assert_eq!((code, &*stderr), (0, ""), "{args:?}");
        assert!(!stdout.contains(ESC), "{args:?}: {stdout:?}");
    }
}

// -- terminals --------------------------------------------------------------

/// The end of a terminal that a program gets, while a thread reads the other end.
/// When it is dropped, also by a test that fails, it writes the zero byte at which
/// [`read_screen`] stops.
struct Stream(File);

impl Drop for Stream {
    fn drop(&mut self) {
        // It cannot wait for ever: `read_screen` empties the terminal, and once
        // that has given up, the other end is closed and this is an error.
        let _ = self.0.write_all(&[0]);
    }
}

/// Makes the programs that this process starts close `fd`, or tells that it
/// cannot.
fn close_on_exec(fd: RawFd) -> bool {
    // SAFETY: `F_GETFD` takes no argument and `F_SETFD` one `c_int`; a bad
    // descriptor is an error.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) == 0
    }
}

/// A new terminal: the end that shows what a program writes, and the end that a
/// program gets, which leaves line breaks alone.
fn open_terminal() -> (File, File) {
    let (mut screen, mut stream) = (-1, -1);
    let name = std::ptr::null_mut();
    // SAFETY: both descriptors are written to variables of this function, and
    // the name, the settings and the size of the terminal may be null.
    let rc = unsafe {
        libc::openpty(
            &raw mut screen,
            &raw mut stream,
            name,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
    // `openpty` cannot set the flag itself, so this comes before anything else.
    let private = [screen, stream].map(close_on_exec);
    // SAFETY: `openpty` succeeded, so both are open and nobody else owns them.
    let (screen, stream) = unsafe { (File::from_raw_fd(screen), File::from_raw_fd(stream)) };
    assert_eq!(private, [true, true], "fcntl(FD_CLOEXEC) failed");
    let mut settings = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `stream` is an open terminal, and `tcgetattr` fills in `settings`
    // when it succeeds, which is checked before they are read.
    unsafe {
        let fd = stream.as_raw_fd();
        assert_eq!(libc::tcgetattr(fd, settings.as_mut_ptr()), 0);
        libc::cfmakeraw(settings.as_mut_ptr());
        assert_eq!(libc::tcsetattr(fd, libc::TCSANOW, settings.as_ptr()), 0);
    }
    (screen, stream)
}

/// Waits until there is something to read from `screen`, but no longer than
/// `limit`, and tells whether there is. A signal can end the wait early.
fn wait_for_output(screen: &File, limit: Duration) -> io::Result<bool> {
    let mut waiting = libc::pollfd {
        fd: screen.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // Less than a millisecond is rounded up: 0 would not wait at all.
    let millis = i32::try_from(limit.as_millis()).unwrap_or(i32::MAX).max(1);
    // SAFETY: `waiting` is the one entry, and lives longer than the call.
    match unsafe { libc::poll(&raw mut waiting, 1, millis) } {
        0 => Ok(false),
        1 => Ok(true),
        _ => match io::Error::last_os_error() {
            err if err.kind() == ErrorKind::Interrupted => Ok(false),
            err => Err(err),
        },
    }
}

/// What a terminal shows up to the first zero byte, as [`Stream`] writes one at
/// the end. From `deadline` on, nothing more is read.
fn read_screen(mut screen: File, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut shown = Vec::new();
    let mut chunk = [0; 4096];
    loop {
        let left = deadline.checked_duration_since(Instant::now());
        let Some(left) = left.filter(|left| !left.is_zero()) else {
            return Err(ErrorKind::TimedOut.into());
        };
        if !wait_for_output(&screen, left)? {
            continue;
        }
        let read = screen.read(&mut chunk)?;
        if read == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        let end = chunk[..read].iter().position(|&byte| byte == 0);
        shown.extend_from_slice(&chunk[..end.unwrap_or(read)]);
        if end.is_some() {
            return Ok(shown);
        }
    }
}

/// Runs `command` with its stderr on a terminal and its stdout on a pipe, and
/// returns its status and what the terminal shows.
fn on_terminal(command: &mut Command) -> (i32, String) {
    let (screen, stream) = open_terminal();
    // Whatever fails in here, `stream` is dropped before the scope waits for the
    // thread, which then ends. Nothing is compared before that.
    let (out, shown) = std::thread::scope(|scope| {
        let stream = Stream(stream);
        let deadline = Instant::now() + 2 * LIMIT;
        let reader = scope.spawn(move || read_screen(screen, deadline));
        let stderr = stream
            .0
            .try_clone()
            .expect("another handle of the terminal");
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(stderr);
        let out = finish(spawn_with_default_signals(command, None), LIMIT);
        drop(stream);
        (out, reader.join().expect("the reader does not panic"))
    });
    let shown = shown.expect("read from the terminal");
    assert_eq!(text(out.stdout), "", "a failure is reported on stderr");
    (effective_status(out.status), text(shown))
}

fn a_terminal_gets_colours(cc: &Compiler) {
    let dir = rejected_program();
    let plain = stderr_of(cc, &dir, &[], &["check", "main.ty"], 1);
    let shown = |vars: &[(&str, &str)], options: &[&str]| {
        let mut command = command(cc, &dir, vars, &["check", "main.ty"]);
        let (code, shown) = on_terminal(command.args(options));
        assert_eq!(code, 1, "{shown}");
        shown
    };
    for (vars, options) in [
        (&[][..], &[][..]),
        (&[], &["--color=auto"]),
        (&[("NO_COLOR", "")], &[]),
        (&[("CLICOLOR_FORCE", "0")], &[]),
        (&[("NO_COLOR", "1")], &["--color=always"]),
        (&[("TERM", "dumb")], &["--color=always"]),
    ] {
        assert_colored(&shown(vars, options), &plain);
    }
    for (vars, options) in [
        (&[("NO_COLOR", "1")][..], &[][..]),
        (&[("NO_COLOR", "1"), ("CLICOLOR_FORCE", "1")], &[]),
        (&[("TERM", "dumb")], &[]),
        (&[], &["--color=never"]),
        (&[("CLICOLOR_FORCE", "1")], &["--color=never"]),
    ] {
        assert_eq!(shown(vars, options), plain, "{vars:?} {options:?}");
    }
}

/// A terminal on stdin and stdout, as in `typhoon check main.ty 2> log`, does
/// not make the log coloured.
fn only_the_terminal_of_stderr_counts(cc: &Compiler) {
    let dir = rejected_program();
    let plain = stderr_of(cc, &dir, &[], &["check", "main.ty"], 1);
    let (_screen, stream) = open_terminal();
    let handle = || stream.try_clone().expect("another handle of the terminal");
    let mut command = command(cc, &dir, &[], &["check", "main.ty"]);
    command
        .stdin(handle())
        .stdout(handle())
        .stderr(Stdio::piped());
    let out = finish(spawn_with_default_signals(&mut command, None), LIMIT);
    assert_eq!(effective_status(out.status), 1);
    assert_eq!(text(out.stderr), plain);
}

/// The rules of [`read_screen`], which the tests above rely on.
fn a_screen_is_read_up_to_a_zero_byte_and_no_longer_than_allowed(_: &Compiler) {
    let (screen, mut stream) = open_terminal();
    stream.write_all(b"hello\0trailing").expect("write");
    assert!(wait_for_output(&screen, LIMIT).expect("poll"));
    // There is something to read, but no time left, and it is still there after.
    let late = read_screen(screen.try_clone().expect("another handle"), Instant::now());
    assert_eq!(late.expect_err("too late").kind(), ErrorKind::TimedOut);
    let shown = read_screen(screen, Instant::now() + LIMIT);
    assert_eq!(shown.expect("read from the terminal"), b"hello");
}

// -- `fmt` ------------------------------------------------------------------

fn fmt_follows_the_same_rules(cc: &Compiler) {
    // `fmt` refuses a path through a symbolic link, but looks no further up
    // than the relative path it is given.
    let dir = Scratch::new("diag-color-fmt");
    let source = "fn main() {\n    print(\"中文\" 1);\n}\n";
    std::fs::write(dir.join("bad.ty"), source).expect("write bad.ty");
    let force = ("CLICOLOR_FORCE", "1");
    let no_color = ("NO_COLOR", "1");
    for mode in [&["fmt"][..], &["fmt", "--check"], &["fmt", "--stdout"]] {
        let run = |vars: &[(&str, &str)], options: &[&str]| {
            let args = [mode, options, &["bad.ty"]].concat();
            stderr_of(cc, &dir, vars, &args, 1)
        };
        let plain = run(&[], &[]);
        assert!(plain.starts_with("error: "), "{plain}");
        assert_eq!(run(&[force], &["--color=never"]), plain);
        assert_eq!(run(&[force, no_color], &[]), plain);
        assert_colored(&run(&[], &["--color=always"]), &plain);
        assert_colored(&run(&[no_color], &["--color", "always"]), &plain);
        assert_colored(&run(&[force], &[]), &plain);
    }
    let plain = stderr_of(cc, &dir, &[], &["fmt", "bad.ty"], 1);
    let (code, shown) = on_terminal(&mut command(cc, &dir, &[], &["fmt", "bad.ty"]));
    assert_eq!(code, 1);
    assert_colored(&shown, &plain);

    // The source on stdin, which the diagnostic calls `-`.
    let from_stdin = |options: &[&str]| {
        let mut command = command(cc, &dir, &[], &["fmt", "-"]);
        let out = crate::proc::run_raw(command.args(options), source.as_bytes(), LIMIT);
        assert_eq!(effective_status(out.status), 1);
        text(out.stderr)
    };
    let plain = from_stdin(&["--color=never"]);
    assert_eq!(from_stdin(&[]), plain);
    assert_colored(&from_stdin(&["--color=always"]), &plain);

    let left = std::fs::read_to_string(dir.join("bad.ty")).expect("read bad.ty");
    assert_eq!(left, source, "a rejected file is left alone");
}
