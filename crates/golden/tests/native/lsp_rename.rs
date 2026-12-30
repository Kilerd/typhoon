//! Another name for something, `textDocument/rename` and `textDocument/prepareRename`,
//! as an editor asks for it and makes the edits. What has to change, and what may not,
//! has self-tests in `compiler/lsp/rename_tests.ty`; what is on the disk is looked at
//! in `lsp_rename_disk.rs`.

use std::os::unix::fs::symlink;
use std::time::Duration;

use crate::compiler::Compiler;
use crate::json::{Json, quote};
use crate::lsp_client::{
    Client, Files, Options, at, change, notification, outcome, params_of_client, request,
};
use crate::lsp_edits::{Edits, name_of, renaming};
use crate::proc::run_text;
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        a_name_changes_in_every_program_that_has_it,
        a_client_is_told_which_version_an_edit_is_for,
        a_client_that_asks_first,
        the_abilities_of_a_client_are_checked,
        requests_with_errors_are_refused,
        the_first_thing_that_is_wrong_counts,
        a_rename_is_answered_once,
        the_size_of_an_answer_is_known_before,
        names_that_have_nothing_to_do_with_it_are_no_reason,
        the_log_has_no_names,
    ]
}

const RENAME: &str = "textDocument/rename";
const PREPARE: &str = "textDocument/prepareRename";
const REFERENCES: &str = "textDocument/references";

/// How long a program or a check of one may take.
const LIMIT: Duration = Duration::from_secs(20);

/// Whether the program at `name` can be run, and what it prints.
fn output(compiler: &Compiler, files: &Files, name: &str) -> (i32, String, String) {
    let mut cmd = compiler.command();
    cmd.arg("run").arg(files.root.join(name));
    run_text(&mut cmd, LIMIT)
}

fn a_name_changes_in_every_program_that_has_it(compiler: &Compiler) {
    let main =
        "import alpha;\nfn main() { print(\"😀 far\", alpha.far(), f\"é {alpha.far():d}\"); }\n";
    let files = Files::new(&[
        (
            "lib/real.ty",
            "# far\npub fn far() -> int { return 1; }\npub fn near() -> int { return far() + 1; }\n",
        ),
        ("one/main.ty", main),
        (
            "two/main.ty",
            "import beta;\nimport beta.far as g;\nfn far() -> int { return 7; }\nfn main() { print(g(), far(), beta.near()); }\n",
        ),
        // Nobody has told the server of this program.
        (
            "three.ty",
            "import lib.real.far;\nfn main() { print(far()); }\n",
        ),
    ]);
    symlink("../lib/real.ty", files.root.join("one/alpha.ty")).expect("a link");
    symlink("../lib/real.ty", files.root.join("two/beta.ty")).expect("a link");
    let programs = ["one/main.ty", "two/main.ty"];
    let before = programs.map(|name| output(compiler, &files, name));
    assert_eq!(before[0].0, 0, "{before:?}");
    assert_eq!(before[1].1, "1 7 2\n");
    let mut client = files.start(compiler, &programs);
    let doc = files.uri("one/main.ty");
    client.open(&doc, 1, main);
    let answer = client.ask(RENAME, &renaming(&doc, main, "alpha.|far()", "quite_far"));
    let edits = Edits::of(&answer);
    assert_eq!(
        edits.shown(&files.base()),
        [
            "lib/real.ty 1:7-10",
            "lib/real.ty 2:30-33",
            "one/main.ty 1:34-37",
            "one/main.ty 1:52-55",
            "two/main.ty 1:12-15",
        ]
    );
    assert!(edits.all_are("quite_far"));
    edits.apply(&files);
    let text = std::fs::read_to_string(files.root.join("lib/real.ty")).expect("the module");
    assert_eq!(
        text,
        "# far\npub fn quite_far() -> int { return 1; }\npub fn near() -> int { return quite_far() + 1; }\n"
    );
    assert_eq!(
        programs.map(|name| output(compiler, &files, name)),
        before,
        "the programs are the same but for the name"
    );
    // A program that is none of the `entries` is not looked for.
    let mut cmd = compiler.command();
    cmd.arg("check").arg(files.root.join("three.ty"));
    assert_ne!(run_text(&mut cmd, LIMIT).0, 0);
    client.stop();
}

/// A server for `files` and a client with these abilities. Returns what it can do.
fn start(compiler: &Compiler, files: &Files, abilities: &str, entries: &[&str]) -> (Client, Json) {
    let mut client = Client::spawn(compiler, &Options::default());
    let params = params_of_client(abilities, &[&files.root], entries);
    let answer = client.ask("initialize", &params);
    client.notify("initialized", "{}");
    (client, answer)
}

fn a_client_is_told_which_version_an_edit_is_for(compiler: &Compiler) {
    let main = "import lib;\nfn main() { lib.far(); }\n";
    let files = Files::new(&[("lib.ty", "pub fn far() {}\n"), ("main.ty", main)]);
    let places = ["lib.ty 0:7-10", "main.ty 1:16-19"];
    for (abilities, versions) in [
        ("{}", None),
        (r#"{"workspace":{}}"#, None),
        (r#"{"workspace":null}"#, None),
        (r#"{"workspace":{"workspaceEdit":{}}}"#, None),
        (
            r#"{"workspace":{"workspaceEdit":{"documentChanges":false}}}"#,
            None,
        ),
        (
            r#"{"workspace":{"workspaceEdit":{"documentChanges":true}}}"#,
            Some([Json::Null, Json::Int(7)]),
        ),
    ] {
        let (mut client, _) = start(compiler, &files, abilities, &["main.ty"]);
        let doc = files.uri("main.ty");
        client.open(&doc, 7, main);
        let answer = client.ask(RENAME, &renaming(&doc, main, "|far", "near"));
        let edits = Edits::of(&answer);
        assert_eq!(edits.shown(&files.base()), places, "{abilities}");
        assert_eq!(edits.versions(), versions.as_ref().map(|v| v.to_vec()));
        // The same name is no edit, in the same form.
        let answer = client.ask(RENAME, &renaming(&doc, main, "|far", "far"));
        assert_eq!(Edits::of(&answer).shown(""), [""; 0]);
        assert_eq!(
            answer.get("result").find("documentChanges").is_some(),
            versions.is_some()
        );
        client.stop();
    }
}

const PREPARES: &str = r#"{"textDocument":{"rename":{"prepareSupport":true}}}"#;

fn a_client_that_asks_first(compiler: &Compiler) {
    let files = Files::new(&[]);
    let text =
        "import std.io as sio;\nfn main() { let near = 1; print(\"é😀\", near); sio.print; }\n";
    let doc = files.uri("a.ty");
    let (mut client, answer) = start(compiler, &files, PREPARES, &[]);
    let given = answer.at("result.capabilities.renameProvider");
    assert_eq!(*given.get("prepareProvider"), Json::Bool(true));
    client.open(&doc, 1, text);
    for (mark, place) in [
        ("let n|ear", "1:16-20 near"),
        ("near|)", "1:39-43 near"),
        ("|sio.", "1:46-49 sio"),
        ("as |sio", "0:17-20 sio"),
        ("|print(", "null"),
        ("std.|io", "null"),
        ("fn |main", "null"),
        ("|let", "null"),
        ("let near |=", "null"),
    ] {
        let answer = client.ask(PREPARE, &at(&doc, text, mark, ""));
        let told = match answer.get("result") {
            Json::Null => "null".to_owned(),
            result => format!(
                "{} {}",
                Edits::range(result.get("range")),
                result.get("placeholder").str()
            ),
        };
        assert_eq!(told, place, "{mark}");
    }
    // What is asked is about the last text, also before that is checked.
    client.change(&doc, 2, "fn f(abc: int) {}\n");
    let answer = client.ask(PREPARE, &at(&doc, "fn f(abc: int) {}\n", "|abc", ""));
    assert_eq!(answer.at("result.placeholder").str(), "abc");
    client.change(&doc, 3, "fn f(abc: int {}\n");
    let answer = client.ask(PREPARE, &at(&doc, "fn f(abc: int {}\n", "|abc", ""));
    assert_eq!(outcome(&answer), "Null", "a program with a syntax error");
    client.stop();
}

fn the_abilities_of_a_client_are_checked(compiler: &Compiler) {
    let files = Files::new(&[]);
    let text = "fn f() {}\n";
    let doc = files.uri("a.ty");
    // Only a client that knows the other form gets it, and may ask first.
    for abilities in [
        "{}",
        r#"{"textDocument":{}}"#,
        r#"{"textDocument":{"rename":null}}"#,
        r#"{"textDocument":{"rename":{}}}"#,
        r#"{"textDocument":{"rename":{"prepareSupport":null}}}"#,
        r#"{"textDocument":{"rename":{"prepareSupport":false,"dynamicRegistration":true}}}"#,
    ] {
        let (mut client, answer) = start(compiler, &files, abilities, &[]);
        let given = answer.at("result.capabilities.renameProvider");
        assert_eq!(*given, Json::Bool(true), "{abilities}");
        client.open(&doc, 1, text);
        for params in [&at(&doc, text, "|f()", ""), "{}", "7"] {
            let answer = client.ask(PREPARE, params);
            assert_eq!(outcome(&answer), "-32601", "{abilities} {params}");
        }
        let answer = client.ask(RENAME, &renaming(&doc, text, "|f()", "g"));
        assert_eq!(Edits::of(&answer).shown(&files.base()), ["a.ty 0:3-4"]);
        client.stop();
    }
    // Some clients send an empty list where they mean an empty object.
    for abilities in [
        r#"{"textDocument":{"rename":[]}}"#,
        r#"{"workspace":[]}"#,
        r#"{"workspace":{"workspaceEdit":[]}}"#,
    ] {
        let (client, answer) = start(compiler, &files, abilities, &[]);
        let given = answer.at("result.capabilities.renameProvider");
        assert_eq!(*given, Json::Bool(true), "{abilities}");
        client.stop();
    }
    for abilities in [
        r#"{"textDocument":{"rename":1}}"#,
        r#"{"textDocument":{"rename":[1]}}"#,
        r#"{"textDocument":{"rename":{"prepareSupport":1}}}"#,
        r#"{"workspace":true}"#,
        r#"{"workspace":{"workspaceEdit":"yes"}}"#,
        r#"{"workspace":{"workspaceEdit":{"documentChanges":[]}}}"#,
    ] {
        let mut client = Client::spawn(compiler, &Options::default());
        let answer = client.ask("initialize", &params_of_client(abilities, &[], &[]));
        assert_eq!(outcome(&answer), "-32602", "{abilities}");
    }
}

fn requests_with_errors_are_refused(compiler: &Compiler) {
    let files = Files::new(&[]);
    let doc = files.uri("a.ty");
    let text = "fn f() { f(); }\n";
    let (mut client, _) = start(compiler, &files, PREPARES, &[]);
    client.open(&doc, 1, text);
    let good = renaming(&doc, text, "|f(); ", "g");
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
    ] {
        for method in [RENAME, PREPARE] {
            let answer = client.ask(method, &params);
            assert_eq!(outcome(&answer), "-32602", "{method} {params}");
        }
    }
    for params in [
        good.replace(",\"newName\":\"g\"", ""),
        good.replace("\"g\"", "3"),
        good.replace("\"g\"", "null"),
        good.replace("\"g\"", "[]"),
    ] {
        let answer = client.ask(RENAME, &params);
        assert_eq!(outcome(&answer), "-32602", "{params}");
    }
    // A name that is no name is not the fault of the client.
    for (name, why) in [
        ("a b", "`a b` is not a valid name"),
        ("", "`` is not a valid name"),
        ("match", "`match` is a keyword"),
    ] {
        let answer = client.ask(RENAME, &renaming(&doc, text, "|f(); ", name));
        assert_eq!(outcome(&answer), "-32803");
        assert_eq!(answer.at("error.message").str(), why);
    }
    // Half of a character that takes two units is no name either.
    let params = good.replace("\"g\"", "\"\\ud83d\"");
    assert_eq!(outcome(&client.ask(RENAME, &params)), "-32803");
    let answer = client.ask(RENAME, &good);
    assert_eq!(
        Edits::of(&answer).shown(""),
        [format!("{doc} 0:3-4"), format!("{doc} 0:9-10")]
    );
    client.close(&doc);
    for method in [RENAME, PREPARE] {
        assert_eq!(outcome(&client.ask(method, &good)), "-32602");
    }
    client.stop();
}

/// The message of the error, or its code if that says everything.
fn error_of(answer: &Json) -> String {
    match outcome(answer).as_str() {
        "-32803" => answer.at("error.message").str().to_owned(),
        code => code.to_owned(),
    }
}

/// A request can be wrong in several ways at once. The first line of each pair is
/// what it is told.
fn the_first_thing_that_is_wrong_counts(compiler: &Compiler) {
    let files = Files::new(&[]);
    let doc = files.uri("a.ty");
    let text = "fn f() { f(); }\n";
    let long = quote(&"x".repeat(1001));
    let good = renaming(&doc, text, "|f(); ", "g");
    let bad = renaming(&doc, text, "|f(); ", "a b");
    let wrong = good.replace("\"line\":0", "\"line\":-1");
    let wrong_and_bad = bad.replace("\"line\":0", "\"line\":-1");
    let asked = |id: &str, method: &str, params: &str| {
        format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#)
    };
    // There is no session yet, or no longer.
    let mut client = Client::spawn(compiler, &Options::default());
    let bodies = [
        asked("1", PREPARE, &good),
        asked("1", RENAME, &wrong),
        asked(&long, RENAME, &good),
        asked("1", RENAME, &bad),
    ];
    client.send_together(&bodies);
    for body in &bodies {
        assert_eq!(outcome(&client.answer()), "-32002", "{body}");
    }
    client.initialize(&[&files.root], &[]);
    client.open(&doc, 1, text);
    assert_eq!(outcome(&client.ask("shutdown", "null")), "Null");
    client.send_together(&bodies);
    for body in &bodies {
        assert_eq!(outcome(&client.answer()), "-32600", "{body}");
    }
    client.notify("exit", "null");
    assert_eq!(client.wait().code(), Some(0));

    // 64 requests wait, of which one has the `id` 7.
    let mut client = files.start(compiler, &[]);
    client.open(&doc, 1, text);
    let waiting = at(&doc, text, "|f(); ", "");
    let mut bodies: Vec<String> = (0..64)
        .map(|id| request(id, REFERENCES, &waiting))
        .collect();
    let invalid = "`a b` is not a valid name";
    let too_long = "the `id` has more than 1000 bytes";
    let pairs = [
        ("7", PREPARE, &wrong, "-32601"),
        ("7", PREPARE, &good, "-32601"),
        (&long, PREPARE, &good, "-32601"),
        ("99", PREPARE, &bad, "-32601"),
        ("99", PREPARE, &good, "-32601"),
        ("7", RENAME, &wrong, "-32602"),
        (&long, RENAME, &wrong, "-32602"),
        ("99", RENAME, &wrong_and_bad, "-32602"),
        ("99", RENAME, &wrong, "-32602"),
        ("7", RENAME, &bad, "-32600"),
        ("7", RENAME, &good, "-32600"),
        (&long, RENAME, &bad, too_long),
        (&long, RENAME, &good, too_long),
        ("99", RENAME, &bad, invalid),
        ("99", RENAME, &good, "too many requests are waiting"),
    ];
    for (id, method, params, _) in &pairs {
        bodies.push(asked(id, method, params));
    }
    client.send_together(&bodies);
    for (id, method, params, told) in &pairs {
        assert_eq!(error_of(&client.answer()), *told, "{id} {method} {params}");
    }
    for id in 0..64 {
        let answer = client.answer();
        assert_eq!(answer.get("id").int(), Some(id));
        assert_eq!(answer.get("result").items().len(), 1);
    }
    client.stop();
}

fn a_rename_is_answered_once(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = "fn f() { f(); }\n";
    client.open(&doc, 1, text);
    let good = renaming(&doc, text, "|f(); ", "g");
    for (body, codes) in [
        (
            notification("$/cancelRequest", r#"{"id":1}"#),
            ["-32800", ""],
        ),
        (
            notification("textDocument/didChange", &change(&doc, 2, text)),
            ["-32801", "-32801"],
        ),
    ] {
        let bodies = [request(1, RENAME, &good), request(2, RENAME, &good), body];
        client.send_together(&bodies);
        for code in codes {
            let answer = client.answer();
            if code.is_empty() {
                assert_eq!(Edits::of(&answer).shown("").len(), 2);
            } else {
                assert_eq!(outcome(&answer), code, "{bodies:?}");
            }
        }
    }
    let bodies = [request(1, RENAME, &good), request(2, "shutdown", "null")];
    client.send_together(&bodies);
    assert_eq!(outcome(&client.answer()), "-32800");
    assert_eq!(outcome(&client.answer()), "Null");
    client.notify("exit", "null");
    assert_eq!(client.wait().code(), Some(0));
}

fn the_size_of_an_answer_is_known_before(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    // With 1,000 bytes for each of them the edits take more than 16 MiB, and the text does not.
    let count = 16_000;
    let text = format!("fn f() {{ {}}}\n", "f(); ".repeat(count - 1));
    client.open(&doc, 1, &text);
    let long = "g".repeat(1000);
    let answer = client.ask(RENAME, &renaming(&doc, &text, "|f() {", &long));
    assert_eq!(error_of(&answer), "the answer is too large");
    let answer = client.ask(RENAME, &renaming(&doc, &text, "|f() {", &long[..500]));
    let edits = Edits::of(&answer);
    assert_eq!(edits.shown("").len(), count);
    assert!(edits.all_are(&long[..500]));
    client.stop();
}

fn names_that_have_nothing_to_do_with_it_are_no_reason(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = format!(
        "struct S {{ n: int }}\nfn main() {{ let n = 1; {}print(S(n=1).n); }}\n",
        "n; ".repeat(20_000)
    );
    client.open(&doc, 1, &text);
    let answer = client.ask(RENAME, &renaming(&doc, &text, "{ |n:", "other"));
    let edits = Edits::of(&answer).shown(&files.base());
    let there = text.lines().nth(1).expect("a line").len();
    let line =
        |back: usize, long: usize| format!("a.ty 1:{}-{}", there - back, there - back + long);
    assert_eq!(edits, ["a.ty 0:11-12".to_owned(), line(10, 1), line(5, 1)]);
    client.stop();
}

/// What was asked and why it was refused is told to the user, and to nobody else.
fn the_log_has_no_names(compiler: &Compiler) {
    let main = "import lib.quince;\nfn main() { quince(); let medlar = 1; print(medlar); }\n";
    let files = Files::new(&[
        (
            "lib.ty",
            "pub fn quince() {}\npub fn never<T>(x: T) { sorb(x); }\n",
        ),
        ("main.ty", main),
        ("broken.ty", "import lib;\nfn ("),
    ]);
    let mut client = files.start(compiler, &["main.ty"]);
    let doc = files.uri("main.ty");
    client.open(&doc, 1, main);
    let mut told = Vec::new();
    for (mark, name) in [
        ("|medlar =", "loquat"),
        ("|medlar =", "rowan berry"),
        ("|medlar =", "quince"),
        ("|quince;", "medlar"),
        ("|quince;", "sorb"),
        ("|quince;", "print"),
        ("|main", "loquat"),
        ("|print", "loquat"),
    ] {
        let answer = client.ask(RENAME, &renaming(&doc, main, mark, name));
        told.push(outcome(&answer).starts_with('-'));
    }
    assert_eq!(told, [false, true, false, false, true, true, true, true]);
    client.open(&files.uri("broken.ty"), 1, "import lib;\nfn (");
    let answer = client.ask(RENAME, &renaming(&doc, main, "|quince;", "loquat"));
    let why = answer.at("error.message").str().to_owned();
    assert!(why.starts_with("broken.ty: the program has"), "{why}");
    client.wait_for_log("did rename Answer, ");
    let log = client.log();
    for part in ["Locate", "Collect", "Plan", "Recheck"] {
        let part = format!("did rename {part}, ");
        assert!(log.contains(&part), "no {part:?} in the log: {log}");
    }
    for word in [
        "quince",
        "medlar",
        "loquat",
        "rowan",
        "sorb",
        "not a valid name",
        "was not checked",
        "where a program starts",
        "syntax error",
        "built in",
    ] {
        assert!(!log.contains(word), "{word} is in the log: {log}");
    }
    let name = name_of(&doc, &files.base());
    assert_eq!(name, "main.ty");
    client.stop();
}
