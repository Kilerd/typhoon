//! Checks of the client of `typhoon lsp` itself: that it does not take a server
//! for a good one that is none, and does not wait for ever for one that hangs.
//! The servers are scripts for the shell.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use libtest_mimic::Trial;

use super::lsp_client::{Client, Options, frame};
use super::lsp_edits::only_good_edits_are_made;
use super::proc::spawn_with_default_signals;

pub(super) fn trials() -> Vec<Trial> {
    vec![
        Trial::test("harness/lsp_client/endings", || {
            nothing_may_come_after_the_last_answer();
            Ok(())
        }),
        Trial::test("harness/lsp_client/answers", || {
            an_answer_has_a_result_or_an_error();
            Ok(())
        }),
        Trial::test("harness/lsp_client/deadline", || {
            a_server_that_does_not_read_is_killed();
            Ok(())
        }),
        Trial::test("harness/lsp_client/edits", || {
            only_good_edits_are_made();
            Ok(())
        }),
    ]
}

/// The client of a server that is `script`, which waits no longer than `limit`.
fn server(script: &str, limit: Duration) -> Client {
    let mut cmd = Command::new("/bin/sh");
    cmd.args(["-c", script])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_with_default_signals(&mut cmd, None);
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    let mut client = Client::with(child, stdin, stdout, &Options::default());
    client.limit = limit;
    client
}

/// A server that writes the frames `bodies`, and then `rest`.
fn writes(bodies: &[&str], rest: &str) -> Client {
    let frames: Vec<u8> = bodies
        .iter()
        .flat_map(|body| frame(body.as_bytes()))
        .collect();
    let text = String::from_utf8(frames).expect("UTF-8") + rest;
    // Everything is on stdout before the server ends.
    server(&format!("printf '%s' '{text}'"), Duration::from_secs(10))
}

/// Why `check` fails, which it has to.
fn failure<T>(check: impl FnOnce() -> T) -> String {
    let Err(why) = catch_unwind(AssertUnwindSafe(check)) else {
        panic!("this must fail");
    };
    let why = why.downcast::<String>().expect("a message");
    *why
}

const ANSWER: &str = r#"{"jsonrpc":"2.0","id":1,"result":null}"#;

fn nothing_may_come_after_the_last_answer() {
    let mut good = writes(&[ANSWER], "");
    good.answer();
    assert_eq!(good.wait().code(), Some(0));

    for (rest, why) in [
        ("x", "not the head of a frame: x"),
        ("\r\n", "not the head of a frame"),
        ("Content-Length: 2\r\n\r\n", "failed to fill whole buffer"),
        (
            "Content-Length: 38\r\n\r\n{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":null}",
            "one more message",
        ),
    ] {
        let mut client = writes(&[ANSWER], rest);
        client.answer();
        let said = failure(|| client.wait());
        assert!(said.contains(why), "{rest:?}: {said}");
    }
}

fn an_answer_has_a_result_or_an_error() {
    for body in [
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"jsonrpc":"2.0","id":1,"result":null,"error":{"code":1,"message":"x"}}"#,
        r#"{"jsonrpc":"2.0","result":null}"#,
        r#"{"id":1,"result":null}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"textDocument/publishDiagnostics","params":{}}"#,
        r#"{"jsonrpc":"2.0","method":"window/logMessage","params":{}}"#,
    ] {
        let mut client = writes(&[body], "");
        failure(|| client.answer());
    }
}

fn a_server_that_does_not_read_is_killed() {
    // Longer than any pipe can keep.
    let body = "x".repeat(2 << 20);
    let limit = Duration::from_millis(200);
    let writes: [fn(&mut Client, &str); 2] = [
        |client, body| client.send(body),
        |client, body| client.flood_until_published(body, Duration::from_millis(200)),
    ];
    for write in writes {
        let start = Instant::now();
        let mut client = server("exec sleep 60", limit);
        let said = failure(|| write(&mut client, &body));
        assert!(said.contains("the server does not read"), "{said}");
        // It is dead by now, which is also why the thread that wrote has ended.
        drop(client);
        assert!(start.elapsed() < Duration::from_secs(20), "too late");
    }
}
