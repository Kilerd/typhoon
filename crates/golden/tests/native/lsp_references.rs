//! Where a name is used, `textDocument/references`, as an editor asks for it, and
//! what happens to a request that takes several steps. What counts as a use has
//! self-tests in `compiler/lsp/references_tests.ty`.

use std::os::unix::fs::symlink;
use std::time::Duration;

use crate::compiler::Compiler;
use crate::json::{Json, quote};
use crate::lsp_client::{Client, Files, Options, change, frame, notification, outcome, request};
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        uses_are_found_in_files_that_are_not_open,
        requests_with_errors_are_refused,
        every_request_has_one_answer,
        a_change_overtakes_requests,
        the_end_of_a_session_ends_requests,
        only_so_many_requests_wait,
        a_request_goes_on_while_a_client_writes,
        an_answer_that_is_too_long_fails_as_a_whole,
        the_log_has_no_names,
    ]
}

const REFERENCES: &str = "textDocument/references";
const CANCEL: &str = "$/cancelRequest";

/// The parameters of a question about `mark` in `text`, which has a `|` where the
/// cursor is, with `rest` after them.
fn at(uri: &str, text: &str, mark: &str, rest: &str) -> String {
    let start = text
        .find(&mark.replace('|', ""))
        .unwrap_or_else(|| panic!("there is no {mark}"));
    let before = &text[..start + mark.find('|').expect("a cursor")];
    let line = before.matches('\n').count();
    let column = before.rsplit('\n').next().unwrap_or_default();
    format!(
        r#"{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{}}}{rest}}}"#,
        quote(uri),
        column.encode_utf16().count()
    )
}

const ALL: &str = r#","context":{"includeDeclaration":true}"#;

/// Each place as `name line:from-to`, where the name is what follows `base`.
fn shown(answer: &Json, base: &str) -> Vec<String> {
    let place = |item: &Json| {
        let number = |name: &str| item.at(name).int().expect("a number");
        assert_eq!(number("range.start.line"), number("range.end.line"));
        let uri = item.get("uri").str();
        format!(
            "{} {}:{}-{}",
            uri.strip_prefix(base).unwrap_or(uri),
            number("range.start.line"),
            number("range.start.character"),
            number("range.end.character")
        )
    };
    answer.get("result").items().iter().map(place).collect()
}

/// The `id` of each of `count` answers with its result or the code of its error.
/// What a request finds is only told by how much it is.
fn answers(client: &mut Client, count: usize) -> Vec<String> {
    (0..count)
        .map(|_| {
            let answer = client.answer();
            let told = match answer.find("result") {
                Some(Json::Null) => "null".to_owned(),
                Some(result) => format!("{} uses", result.items().len()),
                None => outcome(&answer),
            };
            format!("{:?} {told}", answer.get("id"))
        })
        .collect()
}

/// Several messages in one go: the server reads all of them before it goes on with
/// a request.
fn together(client: &mut Client, bodies: &[String]) {
    let frames: Vec<u8> = bodies.iter().flat_map(|b| frame(b.as_bytes())).collect();
    client.write(&frames);
}

fn uses_are_found_in_files_that_are_not_open(compiler: &Compiler) {
    let main = "import alpha;\nfn main() { let 😀 = 1; }\n";
    // No name has such a character, but a text may, and it takes two units.
    let main = main.replace("let 😀 = 1;", "print(\"😀\", alpha.f());");
    let files = Files::new(&[
        ("lib/real.ty", "pub fn f() -> int { return 1; }\n"),
        ("one/main.ty", &main),
        (
            "two/main.ty",
            "import beta.f as g;\nfn main() { print(g()); }\n",
        ),
        ("three.ty", "fn f() {}\nfn main() { f(); }\n"),
    ]);
    symlink("../lib/real.ty", files.root.join("one/alpha.ty")).expect("a link");
    symlink("../lib/real.ty", files.root.join("two/beta.ty")).expect("a link");
    let mut client = files.start(compiler, &["one/main.ty", "two/main.ty", "three.ty"]);
    let doc = files.uri("one/main.ty");
    client.open(&doc, 1, &main);
    let answer = client.ask(REFERENCES, &at(&doc, &main, "|f()", ALL));
    let uses = [
        "one/main.ty 1:30-31",
        "two/main.ty 0:12-13",
        "two/main.ty 0:17-18",
        "two/main.ty 1:18-19",
    ];
    let declared = "lib/real.ty 0:7-8";
    assert_eq!(
        shown(&answer, &files.base()),
        [&[declared][..], &uses].concat()
    );
    for context in [
        "",
        r#","context":null"#,
        r#","context":[]"#,
        r#","context":{}"#,
        r#","context":{"includeDeclaration":null}"#,
        r#","context":{"includeDeclaration":false}"#,
        r#","context":{},"workDoneToken":1,"partialResultToken":[]"#,
    ] {
        let answer = client.ask(REFERENCES, &at(&doc, &main, "|f()", context));
        assert_eq!(shown(&answer, &files.base()), uses, "{context}");
    }
    // A file that nobody has told about, and a name without a declaration.
    files.write(
        "three.ty",
        "import lib.real;\nfn main() { print(real.f()); }\n",
    );
    let answer = client.ask(REFERENCES, &at(&doc, &main, "|f()", ""));
    let more = [&uses[..1], &["three.ty 1:23-24"], &uses[1..]].concat();
    assert_eq!(shown(&answer, &files.base()), more);
    let answer = client.ask(REFERENCES, &at(&doc, &main, "|print", ALL));
    assert_eq!(outcome(&answer), "Null");
    client.stop();
}

fn requests_with_errors_are_refused(compiler: &Compiler) {
    let files = Files::new(&[]);
    let doc = files.uri("a.ty");
    let mut client = Client::spawn(compiler, &Options::default());
    let answer = client.ask(REFERENCES, "{}");
    assert_eq!(outcome(&answer), "-32002");
    let answer = client.initialize(&[&files.root], &[]);
    let given = answer.at("result.capabilities.referencesProvider");
    assert_eq!(*given, Json::Bool(true));
    let text = "fn f() { f(); }\n";
    client.open(&doc, 1, text);
    let good = at(&doc, text, "|f(); ", ALL);
    for params in [
        "null".to_owned(),
        "[]".to_owned(),
        "7".to_owned(),
        "{}".to_owned(),
        good.replace(&quote(&doc), "1"),
        good.replace(&quote(&doc), "\"untitled:1\""),
        good.replace("\"line\":0", "\"line\":-1"),
        good.replace("\"line\":0", "\"line\":0.5"),
        good.replace("\"character\"", "\"column\""),
        at(&doc, text, "|f(); ", r#","context":1"#),
        at(&doc, text, "|f(); ", r#","context":[1]"#),
        at(
            &doc,
            text,
            "|f(); ",
            r#","context":{"includeDeclaration":1}"#,
        ),
    ] {
        let answer = client.ask(REFERENCES, &params);
        assert_eq!(outcome(&answer), "-32602", "{params}");
    }
    let answer = client.ask(REFERENCES, &good);
    assert_eq!(shown(&answer, &files.base()), ["a.ty 0:3-4", "a.ty 0:9-10"]);
    client.close(&doc);
    assert_eq!(outcome(&client.ask(REFERENCES, &good)), "-32602");
    client.stop();
}

/// A request with the `id` as it is written.
fn asked(id: &str, params: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{REFERENCES}","params":{params}}}"#)
}

fn cancelled(id: &str) -> String {
    notification(CANCEL, &format!(r#"{{"id":{id}}}"#))
}

fn every_request_has_one_answer(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = "fn f() { f(); }\n";
    client.open(&doc, 1, text);
    let good = at(&doc, text, "|f(); ", ALL);
    // A number and a text are two names, and one that is not known is ignored.
    let bodies = [
        asked("1", &good),
        asked("\"1\"", &good),
        asked("2", &good),
        cancelled("\"2\""),
        cancelled("3"),
        cancelled("null"),
        cancelled("[]"),
        notification(CANCEL, "[]"),
        notification(CANCEL, "7"),
        cancelled("1"),
        asked("2", &good),
        asked("2", "{}"),
        asked(&quote(&"x".repeat(1001)), &good),
        asked("4", &good),
    ];
    together(&mut client, &bodies);
    let long = format!("Str({:?}) -32803", "x".repeat(1001));
    let mut told = answers(&mut client, 7);
    assert_eq!(
        told[..4],
        ["Int(1) -32800", "Int(2) -32600", "Int(2) -32602", &long]
    );
    told.drain(..4);
    assert_eq!(
        told,
        ["Str(\"1\") 2 uses", "Int(2) 2 uses", "Int(4) 2 uses"]
    );
    client.stop();
}

fn a_change_overtakes_requests(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = "fn f() { f(); }\n";
    client.open(&doc, 1, text);
    let good = at(&doc, text, "|f(); ", ALL);
    let saved = format!(r#"{{"textDocument":{{"uri":{}}}}}"#, quote(&doc));
    let open = format!(
        r#"{{"textDocument":{{"uri":{},"languageId":"typhoon","version":9,"text":{}}}}}"#,
        quote(&doc),
        quote(text)
    );
    for (method, params) in [
        ("textDocument/didChange", change(&doc, 2, text)),
        ("textDocument/didSave", saved.clone()),
        (
            "workspace/didChangeWatchedFiles",
            r#"{"changes":[]}"#.to_owned(),
        ),
        ("textDocument/didClose", saved),
        // The document is another one, though it looks like the first.
        ("textDocument/didOpen", open),
    ] {
        if method == "textDocument/didOpen" {
            client.open(&doc, 9, text);
        }
        let bodies = [
            request(100, REFERENCES, &good),
            request(101, REFERENCES, &good),
            notification(method, &params),
        ];
        together(&mut client, &bodies);
        assert_eq!(
            answers(&mut client, 2),
            ["Int(100) -32801", "Int(101) -32801"],
            "{method}"
        );
    }
    // A change that comes too late changes nothing.
    let bodies = [
        request(102, REFERENCES, &good),
        notification("textDocument/didChange", &change(&doc, 9, "")),
    ];
    together(&mut client, &bodies);
    assert_eq!(answers(&mut client, 1), ["Int(102) 2 uses"]);
    client.stop();
}

fn the_end_of_a_session_ends_requests(compiler: &Compiler) {
    let files = Files::new(&[]);
    let doc = files.uri("a.ty");
    let text = "fn f() { f(); }\n";
    let good = at(&doc, text, "|f(); ", ALL);
    let mut client = files.start(compiler, &[]);
    client.open(&doc, 1, text);
    let bodies = [
        asked("7", &good),
        asked("8", &good),
        request(9, "shutdown", "null"),
        asked("10", &good),
    ];
    together(&mut client, &bodies);
    let told = answers(&mut client, 4);
    assert_eq!(
        told,
        [
            "Int(7) -32800",
            "Int(8) -32800",
            "Int(9) null",
            "Int(10) -32600"
        ]
    );
    client.notify("exit", "null");
    assert_eq!(client.wait().code(), Some(0));

    // Nobody waits for an answer any more: `wait` finds that there is none.
    let mut client = files.start(compiler, &[]);
    client.open(&doc, 1, text);
    let bodies = [asked("7", &good), notification("exit", "null")];
    together(&mut client, &bodies);
    assert_eq!(client.wait().code(), Some(1));
    let mut client = files.start(compiler, &[]);
    client.open(&doc, 1, text);
    together(&mut client, &[asked("7", &good)]);
    client.close_stdin();
    client.wait_for_end();
}

fn only_so_many_requests_wait(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = "fn f() { f(); }\n";
    client.open(&doc, 1, text);
    let good = at(&doc, text, "|f(); ", ALL);
    let bodies: Vec<String> = (0..67).map(|id| request(id, REFERENCES, &good)).collect();
    together(&mut client, &bodies);
    let mut told = answers(&mut client, 67);
    let refused: Vec<String> = (64..67).map(|id| format!("Int({id}) -32803")).collect();
    assert_eq!(told[..3], refused);
    told.drain(..3);
    let found: Vec<String> = (0..64).map(|id| format!("Int({id}) 2 uses")).collect();
    assert_eq!(told, found);
    client.stop();
}

fn a_request_goes_on_while_a_client_writes(compiler: &Compiler) {
    let files = Files::new(&[]);
    let options = Options {
        wide_stdin: true,
        ..Options::default()
    };
    let mut client = Client::spawn(compiler, &options);
    client.initialize(&[&files.root], &[]);
    let doc = files.uri("a.ty");
    let text = "fn f() { f(); }\n";
    client.open(&doc, 1, text);
    client.send(&request(5, REFERENCES, &at(&doc, text, "|f(); ", ALL)));
    let nothing = notification("$/nothing", "{}");
    client.flood_until_answered(&nothing, Duration::from_secs(20));
    client.stop();
}

fn an_answer_that_is_too_long_fails_as_a_whole(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = format!("untitled:{}", "u".repeat(20_000));
    let text = format!("fn f() {{ {}}}\n", "f(); ".repeat(1000));
    client.open(&doc, 1, &text);
    let params = at(&doc, &text, "|f() {", ALL);
    let answer = client.ask(REFERENCES, &params);
    assert_eq!(outcome(&answer), "-32803");
    assert_eq!(answer.at("error.message").str(), "the answer is too large");
    client.change(&doc, 2, "fn f() { f(); }\n");
    let answer = client.ask(REFERENCES, &params);
    assert_eq!(answer.get("result").items().len(), 2);
    client.stop();
}

fn the_log_has_no_names(compiler: &Compiler) {
    let text = "pub fn quince() {}\nfn main() { quince(); let medlar = 1; print(medlar); }\n";
    let files = Files::new(&[("main.ty", text), ("broken.ty", "import main;\nfn (")]);
    let mut client = files.start(compiler, &["main.ty", "broken.ty"]);
    let doc = files.uri("main.ty");
    client.open(&doc, 1, text);
    for mark in ["|quince();", "|medlar)", "|print"] {
        let _ = client.ask(REFERENCES, &at(&doc, text, mark, ALL));
    }
    client.wait_for_log("did references Answer, ");
    let log = client.log();
    for part in [
        "did settle, ",
        "did references Locate, ",
        "did references Collect, 5 entries, ",
    ] {
        assert!(log.contains(part), "no {part:?} in the log: {log}");
    }
    assert!(!log.contains("quince") && !log.contains("medlar"), "{log}");
    client.stop();
}
