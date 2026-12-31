//! What can be written at a cursor, `textDocument/completion`, as an editor asks
//! for it. What there is at which place has self-tests in
//! `compiler/lsp/completion_tests.ty` and those next to it.

use std::fs::File;
use std::os::unix::fs::symlink;

use crate::compiler::{Compiler, repo_root};
use crate::json::{Json, quote};
use crate::lsp_client::{
    Client, Files, Options, at, change, notification, outcome, params_of_client, request, uri,
};
use crate::lsp_edits::{Edits, applied};
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        a_word_is_replaced_as_a_whole,
        what_is_offered_takes_the_place_of_the_word,
        the_cursor_may_be_anywhere,
        kinds_are_those_that_a_client_knows,
        the_abilities_of_a_client_are_checked,
        requests_with_errors_are_refused,
        every_request_has_one_answer,
        a_search_goes_on_while_somebody_types,
        the_disk_is_read_for_each_answer,
        an_import_leads_to_files,
        nothing_is_read_outside_of_the_folder,
        a_file_that_is_too_large_is_left_alone,
        a_broken_program_stays_as_it_is,
        the_log_has_no_names,
        the_compiler_itself_can_be_asked,
    ]
}

const COMPLETION: &str = "textDocument/completion";
const REFERENCES: &str = "textDocument/references";

/// The abilities of a client that knows these kinds of names.
fn knows(kinds: &str) -> String {
    format!(
        r#"{{"textDocument":{{"completion":{{"completionItemKind":{{"valueSet":{kinds}}}}}}}}}"#
    )
}

const ALL_KINDS: &str = "[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25]";

fn start(compiler: &Compiler, files: &Files, entries: &[&str]) -> Client {
    let options = Options {
        debug: true,
        ..Options::default()
    };
    let mut client = Client::spawn(compiler, &options);
    let params = params_of_client(&knows(ALL_KINDS), &[&files.root], entries);
    client.ask("initialize", &params);
    client.notify("initialized", "{}");
    client
}

/// The names of an answer, and a `…` if the client is to ask again.
#[track_caller]
fn names(answer: &Json) -> String {
    let result = answer.get("result");
    let items = result.get("items").items().iter().enumerate();
    let mut out: Vec<String> = items
        .map(|(i, item)| {
            assert_eq!(item.get("sortText").str(), format!("{i:04}"), "{item:?}");
            assert_eq!(item.at("textEdit.newText"), item.get("label"), "{item:?}");
            item.get("label").str().to_owned()
        })
        .collect();
    if *result.get("isIncomplete") == Json::Bool(true) {
        out.push("…".to_owned());
    }
    out.join(" ")
}

/// The answer about the `|` in `mark`.
fn asked(client: &mut Client, uri: &str, text: &str, mark: &str) -> Json {
    client.ask(COMPLETION, &at(uri, text, mark, ""))
}

/// Opens or changes `uri` to `text` without its `|`, and asks about that place.
fn typed(client: &mut Client, uri: &str, version: i64, text: &str) -> Json {
    let plain = text.replace('|', "");
    client.change(uri, version, &plain);
    asked(client, uri, &plain, text)
}

fn item<'a>(answer: &'a Json, name: &str) -> &'a Json {
    let items = answer.at("result.items").items();
    let found = items.iter().find(|item| item.get("label").str() == name);
    found.unwrap_or_else(|| panic!("no `{name}`: {}", names(answer)))
}

fn a_word_is_replaced_as_a_whole(compiler: &Compiler) {
    let files = Files::new(&[(
        "geo.ty",
        "pub struct P {\n    x: int\n}\nimpl P {\n    pub fn area(self) -> int { return self.x; }\n}\n",
    )]);
    let mut client = start(compiler, &files, &["main.ty"]);
    let doc = files.uri("main.ty");
    let text =
        "import geo;\nfn main() {\n    let p = geo.P(x=1);\n    print(\"😀\", p.arrow());\n}\n";
    client.open(&doc, 1, text);
    let answer = asked(&mut client, &doc, text, "p.ar|row()");
    assert_eq!(names(&answer), "area");
    let area = item(&answer, "area");
    assert_eq!(area.get("kind").int(), Some(2));
    assert_eq!(area.get("detail").str(), "fn area(self) -> int");
    let range = area.at("textEdit.range");
    assert_eq!(Edits::range(range), "3:18-23");
    let after = applied(text, &[(range.clone(), "area".to_owned())]).expect("an edit");
    assert_eq!(after, text.replace("arrow", "area"));
    files.write("main.ty", &after);
    let checked = compiler
        .command()
        .arg("check")
        .arg(files.root.join("main.ty"))
        .output()
        .expect("a check");
    assert!(checked.status.success(), "{checked:?}");
    // Before and after the word it is the same word.
    for mark in ["p.|arrow()", "p.arrow|()"] {
        let answer = asked(&mut client, &doc, text, mark);
        let range = item(&answer, "area").at("textEdit.range").clone();
        assert_eq!(Edits::range(&range), "3:18-23", "{mark}");
    }
    client.stop();
}

/// The parameters of a request about the byte `at` of `text`, whose lines may end in any way.
fn place(uri: &str, text: &str, at: usize) -> String {
    let before = &text[..at];
    let line = before.matches(['\r', '\n']).count() - before.matches("\r\n").count();
    let begin = before.rfind(['\r', '\n']).map_or(0, |end| end + 1);
    let character = before[begin..].encode_utf16().count();
    format!(
        r#"{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{character}}}}}"#,
        quote(uri)
    )
}

/// `text` with `name` for the word that the byte `at` is in, or next to.
fn with_word(text: &str, at: usize, name: &str) -> String {
    let is_other = |c: char| !c.is_ascii_alphanumeric() && c != '_';
    let before = text[..at].trim_end_matches(|c| !is_other(c));
    let rest = text[at..].trim_start_matches(|c| !is_other(c));
    format!("{before}{name}{rest}")
}

/// Takes everything that is offered at the byte `at` of `text`, one after the other, and returns
/// how much that is.
#[track_caller]
fn take_all(answer: &Json, text: &str, at: usize) -> usize {
    let items = answer.at("result.items").items();
    for item in items {
        let name = item.get("label").str();
        let edit = item.get("textEdit");
        let edit = (
            edit.get("range").clone(),
            edit.get("newText").str().to_owned(),
        );
        let after = applied(text, &[edit]).unwrap_or_else(|why| panic!("`{name}`: {why}"));
        assert_eq!(after, with_word(text, at, name), "`{name}` at {at}");
    }
    items.len()
}

/// One of each way to go on with a source that is not over yet.
fn what_is_offered_takes_the_place_of_the_word(compiler: &Compiler) {
    let files = Files::new(&[("geo.ty", "pub fn area() {}\n")]);
    let mut client = start(compiler, &files, &["main.ty"]);
    let doc = files.uri("main.ty");
    let before = "struct S {\n    x: int = 1\n}\nimpl S { fn m(self) {} }\nunion U {\n    One\n    Two(a: int)\n}\ntrait T {}\n";
    let cases = [
        ("fn f(s: S) { s.| }", "m"),
        ("fn f(s: S) { s.y|yy(1); }", "m"),
        ("fn f(s: S) { s.|yyy = 1; }", "x"),
        ("fn f(u: U) { if let U.| = u { } }", "One"),
        ("fn f(s: S) {\n    let a = g(s.|)\n    a;\n}", "x"),
        (
            "fn f(s: S, u: U) {\n    match u {\n        U.One => s.a|\n        _ => 1,\n    }\n}",
            "x",
        ),
        ("fn f(s: S) {\n    if s.|\n    1;\n}", "x"),
        ("fn f() -> |", "U"),
        ("impl |", "T"),
        ("fn f(s: S) {\n    match s.|\n    1;\n}", "x"),
        (
            "fn f(u: U) {\n    match u {\n        U.T|\n        _ => {}\n    }\n}",
            "Two",
        ),
        ("const N: |", "S"),
        ("fn f(s: S) { if a { g(1, s.|", "x"),
        ("fn f(s: S) { let a = if s.| }", "x"),
        ("fn f(s: S) { print(f\"é😀 {s.|q}\"", "x"),
        ("fn f(s: S) { g(\"é😀\", s.|é); }", "x"),
        ("fn f(s: S) {\r\n    \"😀\"; s.a|b;\r\n}\r\n", "m"),
        ("fn f(s: S) {\r    \"é\"; s.a|b;\r}", "m"),
        ("import ge|x;", "geo"),
        ("import geo.|", "area"),
    ];
    for (version, (marked, name)) in (1..).zip(cases) {
        let marked = before.to_owned() + marked;
        let text = marked.replace('|', "");
        client.change(&doc, version, &text);
        let at = marked.find('|').expect("a mark");
        let answer = client.ask(COMPLETION, &place(&doc, &text, at));
        item(&answer, name);
        take_all(&answer, &text, at);
    }
    client.stop();
}

fn the_cursor_may_be_anywhere(compiler: &Compiler) {
    let files = Files::new(&[("geo.ty", "pub struct P {\n    x: int\n}\n")]);
    let mut client = start(compiler, &files, &["main.ty"]);
    let doc = files.uri("main.ty");
    let text = "import geo;\r\nconst LIMIT: int = 3;\nfn half(p: geo.P, by: int) -> int {\n                    let e\u{301}t = 1;\n    print(\"é😀\", p.x, f\"😀{p.x} {by}\"); # 😀 by\n                    return p.x // by + LIMIT;\r}\nfn main() { half(geo.P(x=1), 2); }\n";
    client.open(&doc, 1, text);
    let mut offered = 0;
    for (at, _) in text.char_indices() {
        // Between the two characters of a line end nobody can be.
        if !(text[..at].ends_with('\r') && text[at..].starts_with('\n')) {
            let answer = client.ask(COMPLETION, &place(&doc, text, at));
            offered += take_all(&answer, text, at);
        }
    }
    assert!(offered > 1000, "{offered}");
    client.stop();
}

fn kinds_are_those_that_a_client_knows(compiler: &Compiler) {
    let files = Files::new(&[("dir/a.ty", "")]);
    let text = "struct S {}\nunion U {\n    One\n}\nconst C: int = 1;\nfn f<T>(a: int) {  }\n";
    let doc = files.uri("a.ty");
    let kinds = |client: &mut Client| {
        let mut out = Vec::new();
        let places = [("{ | }", &["S", "C", "U", "T"][..]), ("import |", &["dir"])];
        for (version, (mark, wanted)) in (1..).zip(places) {
            let head = if mark == "import |" { "import \n" } else { "" };
            let text = head.to_owned() + text;
            client.change(&doc, version, &text);
            let answer = asked(client, &doc, &text, mark);
            for name in wanted {
                let kind = item(&answer, name).get("kind").int().expect("a kind");
                out.push(kind);
            }
        }
        let text = text.replace("{  }", "{ U. }");
        client.change(&doc, 3, &text);
        let answer = asked(client, &doc, &text, "U.| }");
        out.push(item(&answer, "One").get("kind").int().expect("a kind"));
        out
    };
    let mut client = start(compiler, &files, &[]);
    assert_eq!(kinds(&mut client), [22, 21, 13, 25, 19, 20]);
    client.stop();
    for given in ["[]", "[1,2]"] {
        let mut client = Client::spawn(compiler, &Options::default());
        let params = params_of_client(&knows(given), &[&files.root], &[]);
        client.ask("initialize", &params);
        assert_eq!(kinds(&mut client), [7, 12, 13, 7, 9, 12], "{given}");
        client.stop();
    }
}

fn the_abilities_of_a_client_are_checked(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = Client::spawn(compiler, &Options::default());
    for wrong in [
        "1",
        r#"{"completionItemKind":true}"#,
        r#"{"completionItemKind":{"valueSet":12}}"#,
        r#"{"completionItemKind":{"valueSet":["1"]}}"#,
    ] {
        let given = format!(r#"{{"textDocument":{{"completion":{wrong}}}}}"#);
        let answer = client.ask("initialize", &params_of_client(&given, &[], &[]));
        assert_eq!(outcome(&answer), "-32602", "{wrong}");
    }
    for empty in ["null", "[]", "{}", r#"{"completionItemKind":[]}"#] {
        let given = format!(r#"{{"textDocument":{{"completion":{empty}}}}}"#);
        let mut client = Client::spawn(compiler, &Options::default());
        let answer = client.ask("initialize", &params_of_client(&given, &[&files.root], &[]));
        let provider = answer.at("result.capabilities.completionProvider");
        let dot = Json::parse(r#"{"triggerCharacters":["."],"resolveProvider":false}"#);
        assert_eq!(*provider, dot.expect("JSON"), "{empty}");
        client.stop();
    }
    client.initialize(&[], &[]);
    client.stop();
}

fn requests_with_errors_are_refused(compiler: &Compiler) {
    let files = Files::new(&[]);
    let doc = files.uri("a.ty");
    let mut client = Client::spawn(compiler, &Options::default());
    assert_eq!(outcome(&client.ask(COMPLETION, "{}")), "-32002");
    client.initialize(&[&files.root], &[]);
    let text = "fn f(a: int) { a; }\n";
    client.open(&doc, 1, text);
    let good = at(&doc, text, "a|; ", "");
    for params in [
        "null".to_owned(),
        "[]".to_owned(),
        "7".to_owned(),
        "{}".to_owned(),
        good.replace(&quote(&doc), "1"),
        good.replace(&quote(&doc), "\"untitled:1\""),
        good.replace("\"line\":0", "\"line\":-1"),
        good.replace("\"character\"", "\"column\""),
        at(&doc, text, "a|; ", r#","context":1"#),
        at(&doc, text, "a|; ", r#","context":[1]"#),
        at(&doc, text, "a|; ", r#","context":"x""#),
    ] {
        let answer = client.ask(COMPLETION, &params);
        assert_eq!(outcome(&answer), "-32602", "{params}");
    }
    for rest in [
        r#","context":null"#,
        r#","context":[]"#,
        r#","context":{}"#,
        r#","context":{"triggerKind":"what","triggerCharacter":7}"#,
        r#","context":{"triggerKind":1},"workDoneToken":1,"partialResultToken":[]"#,
    ] {
        let answer = client.ask(COMPLETION, &at(&doc, text, "a|; ", rest));
        assert!(names(&answer).starts_with("a f "), "{rest}");
    }
    // Far out of the text is its end.
    let far = good.replace("\"line\":0", "\"line\":99");
    assert_eq!(names(&client.ask(COMPLETION, &far)), ITEMS);
    let answer = client.ask("completionItem/resolve", r#"{"label":"a"}"#);
    assert_eq!(outcome(&answer), "-32601");
    client.close(&doc);
    assert_eq!(outcome(&client.ask(COMPLETION, &good)), "-32602");
    client.stop();
}

const ITEMS: &str = "const enum extern fn impl import pub struct trait union";

/// The `id` of each of `count` answers, and what kind of answer it is.
fn answers(client: &mut Client, count: usize) -> Vec<String> {
    (0..count)
        .map(|_| {
            let answer = client.answer();
            let told = match answer.find("result") {
                Some(Json::Array(items)) => format!("{} uses", items.len()),
                Some(Json::Object(_)) => "names".to_owned(),
                _ => outcome(&answer),
            };
            format!("{} {told}", answer.get("id").int().expect("a number"))
        })
        .collect()
}

fn every_request_has_one_answer(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = "fn f(a: int) { a; }\n";
    client.open(&doc, 1, text);
    let good = at(&doc, text, "a|; ", "");
    let bodies = [
        request(1, COMPLETION, &good),
        request(2, COMPLETION, &good),
        request(2, COMPLETION, &good),
        request(3, COMPLETION, &good),
        notification("$/cancelRequest", r#"{"id":1}"#),
    ];
    client.send_together(&bodies);
    assert_eq!(
        answers(&mut client, 4),
        ["2 -32600", "1 -32800", "2 names", "3 names"]
    );
    let bodies = [
        request(4, COMPLETION, &good),
        notification("textDocument/didChange", &change(&doc, 2, text)),
        request(5, COMPLETION, &good),
        request(6, "shutdown", "null"),
    ];
    client.send_together(&bodies);
    assert_eq!(answers(&mut client, 3), ["4 -32801", "5 -32800", "6 Null"]);
    client.notify("exit", "null");
    assert_eq!(client.wait().code(), Some(0));
}

/// Completions come first, and yet anything else gets on after four of them.
fn a_search_goes_on_while_somebody_types(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = "fn f(a: int) { a; }\n";
    client.open(&doc, 1, text);
    let place = at(&doc, text, "a|; ", "");
    // The server reads all of them before it begins.
    let mut bodies = vec![request(0, REFERENCES, &place)];
    bodies.extend((1..60).map(|id| request(id, COMPLETION, &place)));
    client.send_together(&bodies);
    let told = answers(&mut client, 60);
    let place = told.iter().position(|line| line == "0 1 uses");
    let place = place.expect("an answer to the search");
    assert!((8..59).contains(&place) && place % 4 == 0, "{told:?}");
    let others: Vec<&String> = told.iter().filter(|line| *line != "0 1 uses").collect();
    let expected: Vec<String> = (1..60).map(|id| format!("{id} names")).collect();
    assert_eq!(others, expected.iter().collect::<Vec<_>>());
    client.stop();
}

/// Nobody has to tell the server that a file has changed.
fn the_disk_is_read_for_each_answer(compiler: &Compiler) {
    let files = Files::new(&[("geo.ty", "pub struct P {\n    x: int\n}\n")]);
    let mut client = start(compiler, &files, &["main.ty"]);
    let doc = files.uri("main.ty");
    let text = "import geo;\nfn f(p: geo.P) { p.| }\nfn main() {}\n";
    assert_eq!(names(&typed(&mut client, &doc, 1, text)), "x");
    files.write(
        "geo.ty",
        "pub struct P {\n    y: int\n    z: int\n}\npub fn g() {}\n",
    );
    let plain = text.replace('|', "");
    assert_eq!(names(&asked(&mut client, &doc, &plain, "p.| }")), "y z");
    files.write("geo.ty", "pub struct P {\n    y: int\n    z int\n}\n");
    assert_eq!(names(&asked(&mut client, &doc, &plain, "p.| }")), "…");
    std::fs::remove_file(files.root.join("geo.ty")).expect("remove a file");
    assert_eq!(names(&asked(&mut client, &doc, &plain, "p.| }")), "…");
    client.stop();
}

fn an_import_leads_to_files(compiler: &Compiler) {
    let files = Files::new(&[
        ("a.ty", "pub fn f() {}\nfn g() {}\n"),
        ("a/b.ty", "pub struct S {}\n"),
        ("real/c.ty", "pub fn c() {}\n"),
        ("not-a-name.ty", ""),
        ("text.txt", ""),
    ]);
    symlink("real", files.root.join("link")).expect("a link");
    symlink("nowhere", files.root.join("broken")).expect("a link");
    let mut client = start(compiler, &files, &["main.ty"]);
    let doc = files.uri("main.ty");
    for (i, (text, expected)) in [
        ("import a.|", "b f"),
        ("import a.b.|", "S"),
        ("import link.c.|", "c"),
        ("import a.nothing.at.all.|", ""),
        ("import nothing.at.all.|", ""),
        // That is left out of the directory, so nobody knows what is there.
        ("import broken.at.all.|", "…"),
        (
            "import std.js|",
            "env fs http io json net process signal time",
        ),
        ("import a as |", ""),
        ("import |", "a link real std …"),
    ]
    .iter()
    .enumerate()
    {
        let answer = typed(&mut client, &doc, i as i64, text);
        assert_eq!(names(&answer), *expected, "{text}");
    }
    let answer = typed(&mut client, &doc, 50, "import a.|");
    assert_eq!(item(&answer, "f").get("detail").str(), "fn f()");
    client.stop();
}

fn nothing_is_read_outside_of_the_folder(compiler: &Compiler) {
    let files = Files::new(&[
        ("in/main.ty", ""),
        ("out/secret.ty", "pub struct Quince {\n    medlar: int\n}\n"),
    ]);
    symlink("../out", files.root.join("in/away")).expect("a link");
    symlink("../out/secret.ty", files.root.join("in/loose.ty")).expect("a link");
    let mut client = Client::spawn(compiler, &Options::default());
    let params = params_of_client(&knows(ALL_KINDS), &[&files.root.join("in")], &["main.ty"]);
    client.ask("initialize", &params);
    let doc = files.uri("in/main.ty");
    for (i, text) in [
        "import away.|",
        "import away.secret.|",
        "import loose.|",
        "import loose;\nfn main() { loose.| }",
        "import loose;\nfn f(q: loose.Quince) { q.| }\nfn main() {}",
        "import away.secret;\nfn main() { secret.| }",
    ]
    .iter()
    .enumerate()
    {
        let answer = typed(&mut client, &doc, i as i64, text);
        let told = names(&answer);
        for word in ["secret", "Quince", "medlar"] {
            assert!(!told.contains(word), "{text}: {told}");
        }
    }
    client.stop();
}

fn a_file_that_is_too_large_is_left_alone(compiler: &Compiler) {
    let files = Files::new(&[]);
    let huge = File::create(files.root.join("huge.ty")).expect("a file");
    huge.set_len(5 << 30).expect("a file without any content");
    symlink("huge.ty", files.root.join("link.ty")).expect("a link");
    let mut client = start(compiler, &files, &["main.ty"]);
    let before = client.peak_memory();
    let doc = files.uri("main.ty");
    for (i, text) in ["import huge.|", "import link.|"].iter().enumerate() {
        assert_eq!(names(&typed(&mut client, &doc, i as i64, text)), "…");
    }
    if let (Some(before), Some(after)) = (before, client.peak_memory()) {
        assert!(after - before < 64 << 20, "{before} to {after} bytes");
    }
    // What the editor has of it is all that counts.
    client.change(&doc, 7, "");
    client.open(&files.uri("huge.ty"), 1, "pub fn small() {}\n");
    for (i, text) in ["import huge.|", "import link.|"].iter().enumerate() {
        assert_eq!(
            names(&typed(&mut client, &doc, 8 + i as i64, text)),
            "small"
        );
    }
    client.stop();
}

/// What is taken out of a program for an answer is still there afterwards.
fn a_broken_program_stays_as_it_is(compiler: &Compiler) {
    let files = Files::new(&[("geo.ty", "pub fn f() { let = 1; }\n")]);
    let mut client = start(compiler, &files, &["main.ty"]);
    let doc = files.uri("main.ty");
    let text =
        "import geo;\nstruct S {\n    x: int\n}\nfn f(s: S) { s.x; }\nfn main() { let = 2; }\n";
    client.open(&doc, 1, text);
    let expected = [
        "geo.ty: 0:17 expected a variable name, found `=`",
        "main.ty: 5:16 expected a variable name, found `=`",
    ];
    client.expect(&files.base(), &expected);
    let sent = client.history.len();
    for _ in 0..3 {
        assert_eq!(names(&asked(&mut client, &doc, text, "s.|x")), "x …");
    }
    client.expect(&files.base(), &expected);
    assert_eq!(client.history.len(), sent, "nothing else was sent");
    client.stop();
}

fn the_log_has_no_names(compiler: &Compiler) {
    let text = "struct Quince {\n    medlar: int\n}\nfn f(q: Quince) { q.m; }\nfn main() { let = 1; }\nimport \n";
    let files = Files::new(&[("main.ty", text)]);
    let mut client = files.start(compiler, &["main.ty"]);
    let doc = files.uri("main.ty");
    client.open(&doc, 1, text);
    assert_eq!(names(&asked(&mut client, &doc, text, "q.m|;")), "medlar …");
    let _ = asked(&mut client, &doc, text, "(q: Qu|");
    let _ = asked(&mut client, &doc, text, "import |");
    client.wait_for_log("did completion, 0 loads, ");
    let log = client.log();
    let part = "did completion, 2 loads, 1 parses, checked, 1 names, incomplete, ";
    assert!(log.contains(part), "no {part:?} in the log: {log}");
    assert!(!log.contains("uince") && !log.contains("medlar"), "{log}");
    client.stop();
}

/// The largest program there is.
fn the_compiler_itself_can_be_asked(compiler: &Compiler) {
    let root = repo_root().join("compiler");
    let mut client = Client::start(compiler, &[&root], &["main.ty"]);
    let doc = uri(&root.join("lsp/server.ty"));
    let text = std::fs::read_to_string(root.join("lsp/server.ty")).expect("the server");
    client.open(&doc, 1, &text);
    let answer = asked(&mut client, &doc, &text, "self.session.|check(root");
    let told = names(&answer);
    assert!(told.contains("check") && !told.contains("outbox"), "{told}");
    let step = item(&answer, "step_task");
    assert_eq!(
        step.get("detail").str(),
        "fn step_task(self, now: int) -> str"
    );
    client.stop();
}
