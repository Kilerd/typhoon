//! The outline of a document, `textDocument/documentSymbol`, as an editor asks for
//! it. What is in one has self-tests in `compiler/lsp/outline_tests.ty`.

use std::os::unix::fs::symlink;

use crate::compiler::Compiler;
use crate::json::{Json, quote};
use crate::lsp_client::{Client, Files, Options, outcome};
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        an_outline_needs_no_check,
        a_client_without_trees_gets_a_list,
        an_outline_is_of_the_document_that_it_is_about,
        requests_with_errors_are_refused,
        the_abilities_of_a_client_are_checked,
        an_answer_that_is_too_long_fails_as_a_whole,
    ]
}

const OUTLINE: &str = "textDocument/documentSymbol";

/// A client that shows trees, and knows every kind of symbol.
const TREES: &str = r#"{"textDocument":{"publishDiagnostics":{"versionSupport":true},"documentSymbol":{"hierarchicalDocumentSymbolSupport":true,"symbolKind":{"valueSet":[1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17,18,19,20,21,22,23,24,25,26]}}}}"#;

fn about(uri: &str) -> String {
    format!(r#"{{"textDocument":{{"uri":{}}}}}"#, quote(uri))
}

/// The parameters of `initialize` of a client with these `capabilities`.
fn abilities(capabilities: &str, files: &Files) -> String {
    format!(
        r#"{{"capabilities":{capabilities},"workspaceFolders":[{{"uri":{},"name":"it"}}]}}"#,
        quote(&files.uri(""))
    )
}

fn start(compiler: &Compiler, capabilities: &str, files: &Files) -> Client {
    let mut client = Client::spawn(compiler, &Options::default());
    let answer = client.ask("initialize", &abilities(capabilities, files));
    let given = answer.at("result.capabilities.documentSymbolProvider");
    assert_eq!(*given, Json::Bool(true));
    client
}

/// The range `name` of `at`.
fn range(at: &Json, name: &str) -> String {
    let place = |part: &str| at.at(&format!("{name}.{part}")).int().expect("a number");
    format!(
        "{}:{}-{}:{}",
        place("start.line"),
        place("start.character"),
        place("end.line"),
        place("end.character")
    )
}

/// The symbols of a tree, each as a line.
fn shown(symbols: &Json, depth: usize) -> Vec<String> {
    let mut lines = Vec::new();
    for symbol in symbols.items() {
        lines.push(format!(
            "{}{} {} {} {} [{}]",
            "  ".repeat(depth),
            symbol.get("kind").int().expect("a number"),
            symbol.get("name").str(),
            range(symbol, "range"),
            range(symbol, "selectionRange"),
            symbol.find("detail").map_or("", Json::str),
        ));
        if let Some(children) = symbol.find("children") {
            lines.extend(shown(children, depth + 1));
        }
    }
    lines
}

#[track_caller]
fn outline(client: &mut Client, uri: &str) -> Vec<String> {
    shown(client.ask(OUTLINE, &about(uri)).get("result"), 0)
}

fn an_outline_needs_no_check(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = start(compiler, TREES, &files);
    let doc = files.uri("a.ty");
    // Neither the module nor the type is there, and `😀` takes two units.
    let text = "import no.Thing;\nstruct S { a: str = \"😀\", b: Nothing }\n";
    client.open(&doc, 1, text);
    assert_eq!(
        outline(&mut client, &doc),
        [
            "23 S 1:0-1:38 1:7-1:8 []",
            "  8 a 1:11-1:24 1:11-1:12 [str]",
            "  8 b 1:26-1:36 1:26-1:27 [Nothing]",
        ]
    );
    // Nothing has been checked so far, so the change is the first that is.
    client.change(
        &doc,
        2,
        "fn f() -> int { return 1; }\nfn g() { if True { }\n",
    );
    assert_eq!(
        outline(&mut client, &doc),
        [
            "12 f 0:0-0:27 0:3-0:4 [() -> int]",
            "12 g 1:0-1:20 1:3-1:4 [()]",
        ]
    );
    // The mistake is told by the check, and by nothing else.
    client.wait_for_version(&doc, 2);
    let before = client.history.len();
    let _ = outline(&mut client, &doc);
    assert_eq!(client.history.len(), before);
    client.change(&doc, 3, "");
    assert_eq!(outline(&mut client, &doc), [""; 0]);
    client.stop();
}

fn a_client_without_trees_gets_a_list(compiler: &Compiler) {
    let files = Files::new(&[]);
    for capabilities in [
        "{}",
        r#"{"textDocument":{"documentSymbol":{}}}"#,
        r#"{"textDocument":{"documentSymbol":[]}}"#,
        r#"{"textDocument":{"documentSymbol":{"symbolKind":{"valueSet":[]}}}}"#,
        r#"{"textDocument":{"documentSymbol":{"hierarchicalDocumentSymbolSupport":false}}}"#,
    ] {
        let mut client = start(compiler, capabilities, &files);
        let doc = files.uri("a b.ty");
        client.open(&doc, 1, "struct S { x: int }\n\nimpl S { fn f(self) {} }\n");
        let answer = client.ask(OUTLINE, &about(&doc));
        let mut lines = Vec::new();
        for symbol in answer.get("result").items() {
            assert_eq!(symbol.at("location.uri").str(), doc);
            assert_eq!(symbol.find("detail"), None);
            lines.push(format!(
                "{} {} {} in {}",
                symbol.get("kind").int().expect("a number"),
                symbol.get("name").str(),
                range(symbol, "location.range"),
                symbol.find("containerName").map_or("-", Json::str),
            ));
        }
        assert_eq!(
            lines,
            [
                "5 S 0:0-0:19 in -",
                "8 x 0:11-0:17 in S",
                "3 impl S 2:0-2:24 in -",
                "6 f 2:9-2:22 in impl S",
            ],
            "{capabilities}"
        );
        client.stop();
    }
}

fn an_outline_is_of_the_document_that_it_is_about(compiler: &Compiler) {
    let files = Files::new(&[("a.ty", "fn on_disk() {}\n")]);
    symlink("a.ty", files.root.join("b.ty")).expect("a link");
    let mut client = start(compiler, TREES, &files);
    // Both are the same file, and the check goes by the text that came last.
    let (first, second) = (files.uri("a.ty"), files.uri("b.ty"));
    client.open(&first, 1, "fn older() {}\n");
    client.open(&second, 1, "\nfn newer() { x; }\n");
    let older = ["12 older 0:0-0:13 0:3-0:8 [()]"];
    let newer = ["12 newer 1:0-1:17 1:3-1:8 [()]"];
    assert_eq!(outline(&mut client, &first), older);
    assert_eq!(outline(&mut client, &second), newer);
    client.wait_for_version(&second, 1);
    assert_eq!(outline(&mut client, &first), older);
    client.stop();

    let mut client = start(compiler, TREES, &files);
    // The text of the editor, and not that of the library.
    for doc in ["typhoon-std:///std/json.ty", "untitled:Untitled-1"] {
        client.open(doc, 1, "pub fn quote(s: str) -> str { return s; }\n");
        let expected = ["12 quote 0:0-0:41 0:7-0:12 [(s: str) -> str]"];
        assert_eq!(outline(&mut client, doc), expected, "{doc}");
    }
    client.stop();
}

fn requests_with_errors_are_refused(compiler: &Compiler) {
    let files = Files::new(&[("a.ty", "fn f() {}\n")]);
    let mut client = Client::spawn(compiler, &Options::default());
    assert_eq!(outcome(&client.ask(OUTLINE, "{}")), "-32002");
    client.initialize(&[], &[]);
    let doc = files.uri("a.ty");
    // It is there, but not open.
    assert_eq!(outcome(&client.ask(OUTLINE, &about(&doc))), "-32602");
    client.open(&doc, 1, "fn f() {}\n");
    for params in [
        "null",
        "[]",
        "{}",
        "[1]",
        "7",
        r#"{"textDocument":null}"#,
        r#"{"textDocument":[]}"#,
        r#"{"textDocument":{"uri":1}}"#,
        r#"{"textDocument":{"uri":"\ud800"}}"#,
        r#"{"textDocument":{"uri":"untitled:2"}}"#,
    ] {
        let answer = client.ask(OUTLINE, params);
        assert_eq!(outcome(&answer), "-32602", "{params}");
    }
    let answer = client.ask(OUTLINE, &about(&doc));
    assert_eq!(answer.get("result").items().len(), 1);
    client.close(&doc);
    assert_eq!(outcome(&client.ask(OUTLINE, &about(&doc))), "-32602");
    client.stop();
}

fn the_abilities_of_a_client_are_checked(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = Client::spawn(compiler, &Options::default());
    for wrong in [
        "1",
        r#"{"hierarchicalDocumentSymbolSupport":1}"#,
        r#"{"symbolKind":true}"#,
        r#"{"symbolKind":{"valueSet":12}}"#,
        r#"{"symbolKind":{"valueSet":[1,"2"]}}"#,
        r#"{"symbolKind":{"valueSet":[null]}}"#,
    ] {
        let given = format!(r#"{{"textDocument":{{"documentSymbol":{wrong}}}}}"#);
        let answer = client.ask("initialize", &abilities(&given, &files));
        assert_eq!(outcome(&answer), "-32602", "{wrong}");
    }
    client.initialize(&[], &[]);
    client.stop();
}

fn an_answer_that_is_too_long_fails_as_a_whole(compiler: &Compiler) {
    let files = Files::new(&[]);
    let doc = files.uri("a.ty");
    // A flat list has the name of the type with every one of its fields.
    let fields: String = (0..500).map(|i| format!("    f{i}: int\n")).collect();
    let text = format!("struct {} {{\n{fields}}}\n", "S".repeat(40_000));
    let mut client = start(compiler, "{}", &files);
    client.open(&doc, 1, &text);
    let answer = client.ask(OUTLINE, &about(&doc));
    assert_eq!(outcome(&answer), "-32803");
    assert_eq!(answer.at("error.message").str(), "the answer is too large");
    client.change(&doc, 2, "fn f() {}\n");
    let answer = client.ask(OUTLINE, &about(&doc));
    assert_eq!(answer.get("result").items().len(), 1);
    client.stop();

    let mut client = start(compiler, TREES, &files);
    client.open(&doc, 1, &text);
    assert_eq!(outline(&mut client, &doc).len(), 501);
    client.stop();
}
