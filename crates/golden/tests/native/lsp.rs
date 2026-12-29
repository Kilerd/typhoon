//! `typhoon lsp` as a process: how it starts and ends, what goes over the pipes,
//! and when it checks what has changed. What it says about the documents is
//! tested in `lsp_documents.rs`.

use std::time::{Duration, Instant};

use crate::compiler::Compiler;
use crate::json::{Json, quote};
use crate::lsp_client::{
    Client, Files, LIMIT, Options, change, frame, initialize_params, notification, outcome, request,
};
use crate::proc::{run_raw, run_text};
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        help_and_version_do_not_start_the_server,
        other_arguments_are_usage_errors,
        the_options_that_change_nothing_change_nothing,
        requests_are_answered_according_to_the_state,
        the_exit_code_tells_how_the_session_ended,
        a_broken_frame_ends_the_server,
        frames_may_come_in_any_pieces,
        a_message_that_is_no_json_is_not_the_end,
        messages_over_the_limits_are_refused,
        many_frames_in_a_row_are_all_read,
        a_client_that_closes_stdout_ends_the_server,
        a_client_that_closes_stderr_does_not,
        a_client_that_closes_both_ends_the_server,
        closed_pipes_after_shutdown_are_no_error,
        changes_in_a_burst_are_checked_together,
        typing_without_a_pause_does_not_hold_back_results,
        input_without_an_end_does_not_hold_back_results,
        the_log_never_has_the_text_of_a_document,
        the_log_never_has_a_uri_that_can_be_a_text,
        what_was_logged_is_not_remembered_for_ever,
    ]
}

/// Runs `typhoon` with `args` and without any input.
fn typhoon(compiler: &Compiler, args: &[&str]) -> (i32, String, String) {
    run_text(compiler.command().args(args), LIMIT)
}

/// What the server does with `input`, all of which is there from the start:
/// its exit code, the messages, and the log.
fn serve(compiler: &Compiler, args: &[&str], input: &[u8]) -> (i32, String, String) {
    let mut cmd = compiler.command();
    let out = run_raw(cmd.args(args).env_remove("TYPHOON_LSP_LOG"), input, LIMIT);
    let text = |bytes| String::from_utf8(bytes).expect("UTF-8");
    let code = out.status.code().expect("the server is not killed");
    (code, text(out.stdout), text(out.stderr))
}

fn frames(bodies: &[&str]) -> Vec<u8> {
    bodies
        .iter()
        .flat_map(|body| frame(body.as_bytes()))
        .collect()
}

fn initialize() -> String {
    request(1, "initialize", &initialize_params(&[], &[]))
}

fn shutdown() -> String {
    request(2, "shutdown", "null")
}

fn exit() -> String {
    notification("exit", "null")
}

// --- the command line ---

fn help_and_version_do_not_start_the_server(compiler: &Compiler) {
    let (code, help, log) = typhoon(compiler, &["lsp", "--help"]);
    assert_eq!((code, log.as_str()), (0, ""));
    assert!(
        help.contains("Messages use stdout, logs use stderr; diagnostics are never coloured"),
        "{help}"
    );
    assert!(help.contains("--stdio"), "{help}");
    for args in [["lsp", "-h"], ["help", "lsp"]] {
        assert_eq!(typhoon(compiler, &args), (0, help.clone(), String::new()));
    }
    assert_eq!(
        typhoon(compiler, &["lsp", "--version"]),
        typhoon(compiler, &["--version"])
    );
}

fn other_arguments_are_usage_errors(compiler: &Compiler) {
    for (args, why) in [
        (
            &["lsp", "--color", "always"][..],
            "unexpected argument '--color' found",
        ),
        (&["lsp", "a.ty"], "unexpected argument 'a.ty' found"),
        (
            &["lsp", "--stdio", "a.ty"],
            "unexpected argument 'a.ty' found",
        ),
    ] {
        let (code, stdout, stderr) = typhoon(compiler, args);
        assert_eq!((code, stdout.as_str()), (2, ""), "{args:?}");
        assert!(stderr.contains(why), "{args:?}: {stderr}");
    }
}

fn the_options_that_change_nothing_change_nothing(compiler: &Compiler) {
    let open = notification(
        "textDocument/didOpen",
        r#"{"textDocument":{"uri":"untitled:1","version":1,"text":"fn main() {"}}"#,
    );
    let input = frames(&[&initialize(), &open, &shutdown(), &exit()]);
    let plain = serve(compiler, &["lsp"], &input);
    assert_eq!(plain.0, 0, "{}", plain.2);
    assert!(plain.1.starts_with("Content-Length: "), "{}", plain.1);
    for args in [&["lsp", "--stdio"][..], &["--color", "always", "lsp"]] {
        assert_eq!(serve(compiler, args, &input), plain, "{args:?}");
    }
}

// --- the life of a server ---

fn requests_are_answered_according_to_the_state(compiler: &Compiler) {
    let mut client = Client::spawn(compiler, &Options::default());
    for method in ["textDocument/formatting", "shutdown", "nothing/known"] {
        assert_eq!(outcome(&client.ask(method, "{}")), "-32002", "{method}");
    }
    // Nothing has started with these either.
    for params in [
        "false",
        "null",
        "[]",
        "[{}]",
        r#"{"capabilities":false,"workspaceFolders":1}"#,
        r#"{"capabilities":{},"workspaceFolders":[{"uri":1}]}"#,
        r#"{"capabilities":{},"initializationOptions":{"entries":"a.ty"}}"#,
    ] {
        assert_eq!(
            outcome(&client.ask("initialize", params)),
            "-32602",
            "{params}"
        );
        assert_eq!(outcome(&client.ask("shutdown", params)), "-32002");
    }
    // Nobody has a document yet, so this is dropped.
    client.open("untitled:early", 1, "fn");
    let answer = client.initialize(&[], &[]);
    let capabilities = answer.at("result.capabilities");
    assert_eq!(capabilities.get("positionEncoding").str(), "utf-16");
    assert_eq!(capabilities.at("textDocumentSync.change").int(), Some(1));
    assert_eq!(
        capabilities.get("documentFormattingProvider"),
        &Json::Bool(true)
    );
    assert_eq!(answer.at("result.serverInfo.name").str(), "typhoon");

    let again = client.ask("initialize", &initialize_params(&[], &[]));
    assert_eq!(outcome(&again), "-32600");
    assert_eq!(outcome(&client.ask("nothing/known", "{}")), "-32601");
    // None of these has an answer.
    client.notify("$/cancelRequest", r#"{"id":1}"#);
    client.notify("$/setTrace", r#"{"value":"off"}"#);
    client.send(r#"{"jsonrpc":"2.0","id":9,"result":null}"#);
    let missing = r#"{"textDocument":{"uri":"untitled:1"}}"#;
    let answer = client.ask("textDocument/formatting", missing);
    assert_eq!(outcome(&answer), "-32602");
    client.send(r#"{"jsonrpc":"2.0","id":null,"method":"shutdown"}"#);
    let answer = client.answer();
    assert_eq!(
        (outcome(&answer).as_str(), answer.get("id")),
        ("-32600", &Json::Null)
    );

    // It goes on after a `shutdown` that is none.
    for params in ["false", "0", "\"\"", "[0]"] {
        assert_eq!(
            outcome(&client.ask("shutdown", params)),
            "-32602",
            "{params}"
        );
        assert_eq!(outcome(&client.ask("nothing/known", "{}")), "-32601");
    }

    assert_eq!(outcome(&client.ask("shutdown", "null")), "Null");
    for method in ["textDocument/formatting", "shutdown", "initialize"] {
        assert_eq!(outcome(&client.ask(method, "{}")), "-32600", "{method}");
    }
    client.notify("exit", "null");
    assert_eq!(client.wait().code(), Some(0));
    assert_eq!(client.published.len(), 0, "of a document from before");
}

/// The server ends with `code` after `input`, and its log says why with `why`.
fn ends(compiler: &Compiler, what: &str, input: &[u8], code: i32, why: &str) {
    let (found, _, said) = serve(compiler, &["lsp"], input);
    assert_eq!(found, code, "{what}: {said}");
    assert!(said.contains(why), "{what}: {said}");
    assert!(
        said.lines().all(|line| line.starts_with("typhoon lsp: ")),
        "{what}: {said}"
    );
}

fn the_exit_code_tells_how_the_session_ended(compiler: &Compiler) {
    let (init, shutdown, exit) = (initialize(), shutdown(), exit());
    let (closed, asked) = ("closed stdin", "asked for the end");
    for (what, bodies, code, why) in [
        ("nothing", &[][..], 0, closed),
        ("no session", &[&exit], 1, asked),
        ("an end without a shutdown", &[&init, &exit], 1, asked),
        ("the end of the input", &[&init], 0, closed),
        ("a shutdown", &[&init, &shutdown, &exit], 0, asked),
        ("a shutdown alone", &[&init, &shutdown], 0, closed),
    ] {
        let bodies: Vec<&str> = bodies.iter().map(|body| body.as_str()).collect();
        ends(compiler, what, &frames(&bodies), code, why);
    }
}

/// Nobody can tell where the next message starts, so that is the end. It is only
/// an error as long as the client still wants something.
fn a_broken_frame_ends_the_server(compiler: &Compiler) {
    let running = frames(&[&initialize()]);
    let stopping = frames(&[&initialize(), &shutdown()]);
    let long = format!("X: {}\r\nContent-Length: 2\r\n\r\n{{}}", "x".repeat(8192));
    for (what, frame, why) in [
        (
            "half a frame",
            "Content-Length: 9\r\n\r\n{",
            "inside a message",
        ),
        ("half a head", "Content-Le", "inside a message"),
        ("no length", "Content-Type: x\r\n\r\n{}", "Content-Length"),
        ("no head", "\r\n\r\n", "no `:`"),
        ("a long head", &long, "head"),
        (
            "a bad length",
            "Content-Length: -1\r\n\r\n",
            "Content-Length",
        ),
        (
            "a field without a name",
            ": x\r\nContent-Length: 2\r\n\r\n{}",
            "no field name",
        ),
        (
            "half a line break",
            "X: a\nb\r\nContent-Length: 2\r\n\r\n{}",
            "control character",
        ),
    ] {
        let after = |start: &[u8]| [start, frame.as_bytes()].concat();
        ends(compiler, what, &after(&running), 1, why);
        ends(compiler, what, &after(&stopping), 0, why);
    }
}

// --- frames ---

fn frames_may_come_in_any_pieces(compiler: &Compiler) {
    let input = frames(&[&initialize(), &request(3, "x", "{}"), &shutdown(), &exit()]);
    let whole = serve(compiler, &["lsp"], &input);
    assert_eq!(whole.0, 0, "{}", whole.2);

    let mut client = Client::spawn(compiler, &Options::default());
    for byte in &input {
        client.write(std::slice::from_ref(byte));
    }
    let answers: Vec<_> = (0..3).map(|_| outcome(&client.answer())).collect();
    assert_eq!(answers[1..], ["-32601", "Null"]);
    assert_eq!(client.wait().code(), Some(0));

    // Other fields, and names in another case.
    let body = initialize();
    let head = format!("content-type: x\r\nCONTENT-LENGTH:{}\r\n\r\n", body.len());
    let mut client = Client::spawn(compiler, &Options::default());
    client.write(&[head.as_bytes(), body.as_bytes()].concat());
    assert_eq!(client.answer().get("id").int(), Some(1));
}

fn a_message_that_is_no_json_is_not_the_end(compiler: &Compiler) {
    let mut client = Client::start(compiler, &[], &[]);
    for (body, code) in [
        (&b"{"[..], "-32700"),
        (b"", "-32700"),
        (b"\"\xff\"", "-32700"),
        (b"\"\0\"", "-32700"),
        (b"[]", "-32600"),
        (b"{}", "-32600"),
    ] {
        client.write(&frame(body));
        let answer = client.answer();
        assert_eq!(outcome(&answer), code, "{}", body.escape_ascii());
        assert_eq!(answer.get("id"), &Json::Null);
    }
    client.stop();
}

fn messages_over_the_limits_are_refused(compiler: &Compiler) {
    // The array counts as well, so one element less is as many as there may be.
    let array = |count: usize| format!("[{}0]", "0,".repeat(count - 1));
    let nested = |depth: usize| "[".repeat(depth) + &"]".repeat(depth);
    let mut client = Client::start(compiler, &[], &[]);
    for (body, code) in [
        (array(199_999), "-32600"),
        (array(200_000), "-32700"),
        (nested(64), "-32600"),
        (nested(65), "-32700"),
        // As long as a message may be.
        ("[]".to_owned() + &" ".repeat((16 << 20) - 2), "-32600"),
    ] {
        client.send(&body);
        assert_eq!(outcome(&client.answer()), code, "{} bytes", body.len());
    }
    // One byte more is refused before any of it has come.
    client.write(b"Content-Length: 16777217\r\n\r\n");
    assert_eq!(client.wait().code(), Some(1));
    client.wait_for_log("a message of 16777217 bytes is longer than 16777216");
}

fn many_frames_in_a_row_are_all_read(compiler: &Compiler) {
    let mut client = Client::start(compiler, &[], &[]);
    let text = "fn main() { wrong; }\n";
    client.open("untitled:a", 0, text);
    let mut bytes = Vec::new();
    for i in 1..=5000 {
        bytes.extend(frame(b"{\"jsonrpc\":\"2.0\",\"method\":\"$/nothing\"}"));
        if i % 100 == 0 {
            bytes.extend(frame(request(i, "nothing/known", "{}").as_bytes()));
        }
    }
    client.write(&bytes);
    for i in 1..=50 {
        assert_eq!(client.answer().get("id").int(), Some(i * 100));
    }
    client.expect(
        "",
        &["untitled:a@0: 0:12 cannot find value `wrong` in this scope"],
    );
    client.stop();
}

// --- pipes that nobody reads ---

/// A server that has been initialized, whose stderr is the test's to close, and
/// which closes the pipe of stdout after `frames` frames.
fn fragile(compiler: &Compiler, frames: Option<usize>) -> Client {
    let options = Options {
        frames,
        hold_stderr: true,
        ..Options::default()
    };
    let mut client = Client::spawn(compiler, &options);
    client.initialize(&[], &[]);
    client
}

// The server only notices a closed pipe when it writes, so each of these makes
// it write after that.

fn a_client_that_closes_stdout_ends_the_server(compiler: &Compiler) {
    let mut client = fragile(compiler, Some(1));
    client.wait_for_end();
    let status = client.wait_with(&request(5, "nothing/known", "{}"));
    assert_eq!(status.code(), Some(1), "{status}");
}

fn a_client_that_closes_stderr_does_not(compiler: &Compiler) {
    let mut client = fragile(compiler, None);
    client.close_stderr();
    // Each of these is logged, and answered.
    for _ in 0..10 {
        client.send("no JSON");
        assert_eq!(outcome(&client.answer()), "-32700");
        std::thread::sleep(Duration::from_millis(10));
    }
    client.open("untitled:a", 1, "fn");
    client.expect(
        "",
        &["untitled:a@1: 0:2 expected a function name, found end of file"],
    );
    assert_eq!(outcome(&client.ask("shutdown", "null")), "Null");
    client.notify("exit", "null");
    assert_eq!(client.wait().code(), Some(0));
}

fn a_client_that_closes_both_ends_the_server(compiler: &Compiler) {
    let mut client = fragile(compiler, Some(1));
    client.wait_for_end();
    client.close_stderr();
    let status = client.wait_with("no JSON");
    assert_eq!(status.code(), Some(1), "{status}");
}

fn closed_pipes_after_shutdown_are_no_error(compiler: &Compiler) {
    let mut client = fragile(compiler, Some(2));
    client.ask("shutdown", "null");
    client.wait_for_end();
    client.close_stderr();
    let status = client.wait_with(&request(5, "nothing/known", "{}"));
    assert_eq!(status.code(), Some(0), "{status}");
}

// --- when things are checked ---

fn changes_in_a_burst_are_checked_together(compiler: &Compiler) {
    let mut client = Client::start(compiler, &[], &[]);
    let text = |i: i64| format!("fn main() {{\n    print(v{i});\n}}\n");
    let bodies: Vec<String> = (1..=50)
        .map(|i| notification("textDocument/didChange", &change("untitled:a", i, &text(i))))
        .collect();
    client.write(&frames(
        &bodies.iter().map(String::as_str).collect::<Vec<_>>(),
    ));
    client.expect(
        "",
        &["untitled:a@50: 1:10 cannot find value `v50` in this scope"],
    );
    assert!(
        client.history.len() < 10,
        "{} results",
        client.history.len()
    );
    client.stop();
}

fn typing_without_a_pause_does_not_hold_back_results(compiler: &Compiler) {
    let mut client = Client::start(compiler, &[], &[]);
    let start = Instant::now();
    let mut version = 0;
    while start.elapsed() < Duration::from_secs(3) {
        version += 1;
        let text = format!("fn main() {{\n    print(v{version});\n}}\n");
        client.change("untitled:a", version, &text);
        let next = Instant::now() + Duration::from_millis(50);
        while client.next(next).is_some() {}
    }
    let during = client.history.len();
    assert!(during >= 2, "{during} results in three seconds");
    client.expect(
        "",
        &[&format!(
            "untitled:a@{version}: 1:10 cannot find value `v{version}` in this scope"
        )],
    );
    client.stop();
}

fn input_without_an_end_does_not_hold_back_results(compiler: &Compiler) {
    let options = Options {
        wide_stdin: true,
        ..Options::default()
    };
    let mut client = Client::spawn(compiler, &options);
    client.initialize(&[], &[]);
    client.open("untitled:a", 1, "fn main() { wrong; }\n");
    // A second is what the server allows itself. If it only checked when there is
    // nothing to read, it would take many times that until there is such a moment.
    client.flood_until_published(&notification("$/nothing", "{}"), Duration::from_secs(8));
    client.expect(
        "",
        &["untitled:a@1: 0:12 cannot find value `wrong` in this scope"],
    );
    client.stop();
}

fn the_log_never_has_the_text_of_a_document(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &["../secret"]);
    let doc = files.uri("a.ty");
    client.open(&doc, 1, "fn main() {\n    # hidden words\n    hidden;\n}\n");
    client.expect(
        &files.base(),
        &["a.ty@1: 2:4 cannot find value `hidden` in this scope"],
    );
    client.change(&doc, 2, "fn hidden( {\n");
    let params = format!(r#"{{"textDocument":{{"uri":{}}}}}"#, quote(&doc));
    let answer = client.ask("textDocument/formatting", &params);
    assert_eq!(answer.get("result").items().len(), 0);
    client.send(r#"{"hidden":"hidden""#);
    client.answer();
    client.notify(
        "textDocument/didOpen",
        r#"{"textDocument":{"text":"hidden"}}"#,
    );
    client.ask("shutdown", "null");
    client.close_stdin();
    assert_eq!(client.wait().code(), Some(0));
    client.wait_for_log("closed stdin");
    let log = client.log();
    for part in [
        "notification textDocument/didOpen",
        "checked ",
        "is ignored: ",
    ] {
        assert!(log.contains(part), "no {part:?} in {log}");
    }
    assert!(!log.contains("hidden"), "{log}");
}

/// Nor any part of what is not the address of a file: that may be the document.
fn the_log_never_has_a_uri_that_can_be_a_text(compiler: &Compiler) {
    for debug in [false, true] {
        let options = Options {
            debug,
            ..Options::default()
        };
        let mut client = Client::spawn(compiler, &options);
        client.initialize(&[], &[]);
        for (doc, name) in [
            ("data:text/plain,SECRET", "data:#1"),
            ("SECRET", "document #2"),
        ] {
            client.open(doc, 1, "SECRET");
            let published = client.wait_for_version(doc, 1);
            assert_eq!(published.items.len(), 1, "{published:?}");
            let params = format!(r#"{{"textDocument":{{"uri":{}}}}}"#, quote(doc));
            let answer = client.ask("textDocument/formatting", &params);
            assert_eq!(answer.get("result").items().len(), 0);
            client.change(doc, 0, "SECRET");
            client.notify("textDocument/didOpen", &params);
            client.wait_for_log(&format!("not formatted: {name}: "));
            client.close(doc);
        }
        client.close("data:,SECRET");
        client.ask("shutdown", "null");
        client.notify("exit", "null");
        assert_eq!(client.wait().code(), Some(0));
        client.wait_for_log("asked for the end");
        let log = client.log();
        assert_eq!(log.contains("checked "), debug, "{log}");
        assert!(!log.contains("SECRET"), "{log}");
    }
}

/// The same note is logged once, but a client can cause any number of them.
fn what_was_logged_is_not_remembered_for_ever(compiler: &Compiler) {
    let mut client = Client::spawn(compiler, &Options::default());
    client.initialize(&[], &[]);
    let host = |number: usize| format!("file://host{number}");
    for number in [0, 0].into_iter().chain(0..=1000).chain([1000, 0]) {
        client.open(&host(number), 1, "");
    }
    client.ask("shutdown", "null");
    client.notify("exit", "null");
    assert_eq!(client.wait().code(), Some(0));
    client.wait_for_log("asked for the end");
    let log = client.log();
    let count = |number| log.matches(&format!("{}: ", host(number))).count();
    assert_eq!([0, 1, 999, 1000].map(count), [2, 1, 1, 1]);
}
