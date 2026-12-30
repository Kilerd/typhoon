//! What `typhoon lsp` says about the name at a place: `textDocument/hover` and
//! `textDocument/definition`, and `workspace/textDocumentContent` for the sources
//! of the standard library, which are no files.
//!
//! What each name means has self-tests in `compiler/sema/`, and what is shown in
//! `compiler/lsp/`. The tests here are about the requests.

use std::os::unix::fs::symlink;

use crate::compiler::{Compiler, repo_root};
use crate::json::{Json, quote};
use crate::lsp_client::{Client, Files, Options, outcome, uri};
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        a_name_is_shown_and_followed,
        an_answer_is_about_the_text_of_now,
        no_answer_is_better_than_a_wrong_one,
        requests_with_errors_change_nothing,
        positions_may_be_anywhere,
        the_standard_library_is_for_clients_that_can_show_it,
        what_was_not_offered_is_not_there,
        a_changed_library_has_no_places,
        the_abilities_of_a_client_are_checked,
        a_file_goes_by_its_name_in_the_editor,
        nothing_is_read_outside_of_the_folder,
        the_new_syntax_of_patterns_has_names,
        the_compiler_itself_can_be_read,
        a_type_with_many_parts_has_a_short_name,
        a_type_without_end_has_no_name,
        an_instance_with_many_parts_has_a_short_name,
    ]
}

const HOVER: &str = "textDocument/hover";
const DEFINITION: &str = "textDocument/definition";
const CONTENT: &str = "workspace/textDocumentContent";

/// The parameters of a question about `uri`, with `position` as it is.
fn about(uri: &str, position: &str) -> String {
    format!(
        r#"{{"textDocument":{{"uri":{}}},"position":{position}}}"#,
        quote(uri)
    )
}

/// The position of the first `mark` in `text`, in UTF-16 units.
#[track_caller]
fn position(text: &str, mark: &str) -> String {
    let at = text.find(mark).expect("the mark is in the text");
    let line_start = text[..at].rfind('\n').map_or(0, |end| end + 1);
    let line = text[..at].matches('\n').count();
    let character = text[line_start..at].encode_utf16().count();
    format!(r#"{{"line":{line},"character":{character}}}"#)
}

fn range(at: &Json) -> String {
    let place = |name| at.at(name).int().expect("a number");
    format!(
        "{}:{}-{}:{}",
        place("range.start.line"),
        place("range.start.character"),
        place("range.end.line"),
        place("range.end.character")
    )
}

/// What is shown at `mark`, with its place, or `None` for the answer `null`.
#[track_caller]
fn hover(client: &mut Client, uri: &str, text: &str, mark: &str) -> Option<(String, String)> {
    let answer = client.ask(HOVER, &about(uri, &position(text, mark)));
    let result = answer.get("result");
    if *result == Json::Null {
        return None;
    }
    assert_eq!(result.at("contents.kind").str(), "markdown");
    let shown = result.at("contents.value").str().to_owned();
    Some((shown, range(result)))
}

/// Where the name at `mark` leads: what follows `base` in the URI, and the place.
#[track_caller]
fn target(client: &mut Client, base: &str, uri: &str, text: &str, mark: &str) -> Option<String> {
    let answer = client.ask(DEFINITION, &about(uri, &position(text, mark)));
    let result = answer.get("result");
    if *result == Json::Null {
        return None;
    }
    let to = result.get("uri").str();
    let name = to.strip_prefix(base).unwrap_or(to);
    Some(format!("{name} {}", range(result)))
}

const GEO: &str = "\
# Points in the plane.

# A place.
pub struct Point {
    x: int
}

impl Point {
    # How far it is.
    pub fn norm(self) -> int {
        return self.x;
    }
}
";

const MAIN: &str = "\
import geo.Point;

fn find(n: int) -> Point | None {
    return Point(x=n);
}

fn main() {
    let 😀 = 1;
}
";

/// A program that uses `GEO`, with something on the line before.
fn main_with(text: &str) -> String {
    MAIN.replace("let 😀 = 1;", text)
}

fn a_name_is_shown_and_followed(compiler: &Compiler) {
    let files = Files::new(&[("geo.ty", GEO)]);
    let mut client = files.start(compiler, &["main.ty"]);
    let (base, doc) = (files.base(), files.uri("main.ty"));
    let text = main_with(
        "print(\"é😀\"); let found = find(1);\n    if found is not None { print(\"😀\", found.norm()); }",
    );
    client.open(&doc, 1, &text);

    let shown = "```typhoon\nfn norm(self) -> int\n```\n\nHow far it is.";
    assert_eq!(
        hover(&mut client, &doc, &text, "norm"),
        Some((shown.to_owned(), "8:45-8:49".to_owned()))
    );
    let shown = "```typhoon\nfound: geo.Point\n```\ndeclared as `geo.Point | None`";
    assert_eq!(
        hover(&mut client, &doc, &text, "found.norm"),
        Some((shown.to_owned(), "8:39-8:44".to_owned()))
    );
    for (mark, expected) in [
        ("norm", Some("geo.ty 9:11-9:15")),
        ("found.norm", Some("main.ty 7:22-7:27")),
        ("find(1)", Some("main.ty 2:3-2:7")),
        ("Point;", Some("geo.ty 3:11-3:16")),
        ("geo.Point", Some("geo.ty 0:0-0:0")),
        ("x=n", Some("geo.ty 4:4-4:5")),
        ("print", None),
        ("int)", None),
        ("import", None),
    ] {
        assert_eq!(
            target(&mut client, &base, &doc, &text, mark).as_deref(),
            expected,
            "at {mark:?}"
        );
    }
    client.expect(&base, &[]);
    client.stop();
}

/// Nobody has to wait for the check that comes after a pause, and what it finds
/// is told all the same.
fn an_answer_is_about_the_text_of_now(compiler: &Compiler) {
    let files = Files::new(&[("geo.ty", GEO)]);
    let mut client = files.start(compiler, &["main.ty"]);
    let (base, doc) = (files.base(), files.uri("main.ty"));
    let wrong = "cannot find value `x` in this scope";
    for version in 1..=20 {
        let lines = "\n".repeat(version);
        let text = format!(
            "{lines}{}",
            main_with("let p = find(1); print(p is None, x);")
        );
        if version == 1 {
            client.open(&doc, 1, &text);
        } else {
            client.change(&doc, version as i64, &text);
        }
        assert_eq!(
            target(&mut client, &base, &doc, &text, "p is"),
            Some(format!("main.ty {0}:8-{0}:9", version + 7)),
            "version {version}"
        );
    }
    client.expect(&base, &[&format!("main.ty@20: 27:38 {wrong}")]);
    let log = client.log();
    // Each check is there once, whether somebody asked for it or not.
    let asked = log.matches("for a question").count();
    assert!((1..=20).contains(&asked), "{asked} checks: {log}");
    client.stop();
}

/// In a text with a mistake in the syntax nobody knows what the names are, and
/// neither where they were before.
fn no_answer_is_better_than_a_wrong_one(compiler: &Compiler) {
    let files = Files::new(&[("geo.ty", GEO)]);
    let mut client = files.start(compiler, &[]);
    let (base, doc) = (files.base(), files.uri("main.ty"));
    let good = main_with("let p = find(1); p;");
    client.open(&doc, 1, &good);
    assert!(hover(&mut client, &doc, &good, "p;").is_some());
    let bad = main_with("let p = find(1); p; let");
    client.change(&doc, 2, &bad);
    assert_eq!(hover(&mut client, &doc, &bad, "p;"), None);
    assert_eq!(target(&mut client, &base, &doc, &bad, "p;"), None);
    client.change(&doc, 3, &good);
    assert!(hover(&mut client, &doc, &good, "p;").is_some());

    // The file that a name leads to has another text now, and nobody has told.
    let longer = format!("\n\n{GEO}");
    files.write("geo.ty", &longer);
    assert_eq!(
        target(&mut client, &base, &doc, &good, "Point;").as_deref(),
        Some("geo.ty 5:11-5:16")
    );
    files.write("geo.ty", "pub struct Point {");
    assert_eq!(target(&mut client, &base, &doc, &good, "Point;"), None);
    client.stop();
}

/// `-32602`, and the next one is answered as if nothing had been.
fn requests_with_errors_change_nothing(compiler: &Compiler) {
    let mut client = Client::spawn(
        compiler,
        &Options {
            debug: true,
            ..Options::default()
        },
    );
    for method in [HOVER, DEFINITION, CONTENT] {
        assert_eq!(outcome(&client.ask(method, "{}")), "-32002", "{method}");
    }
    client.initialize(&[], &[]);
    let (doc, text) = ("untitled:my secret", "fn f() {}\n");
    client.open(doc, 1, text);
    for method in [HOVER, DEFINITION] {
        for params in [
            "null",
            "[]",
            "{}",
            "[1]",
            "7",
            r#"{"textDocument":null,"position":{"line":0,"character":0}}"#,
            r#"{"textDocument":[],"position":{"line":0,"character":0}}"#,
            r#"{"textDocument":{"uri":1},"position":{"line":0,"character":0}}"#,
            r#"{"textDocument":{"uri":"\ud800"},"position":{"line":0,"character":0}}"#,
            r#"{"textDocument":{"uri":"untitled:2"},"position":{"line":0,"character":0}}"#,
            r#"{"textDocument":{"uri":"untitled:my secret"}}"#,
        ] {
            let answer = client.ask(method, params);
            assert_eq!(outcome(&answer), "-32602", "{method} {params}");
        }
        for position in [
            "null",
            "[]",
            "{}",
            "3",
            r#"{"line":0}"#,
            r#"{"character":0}"#,
            r#"{"line":-1,"character":0}"#,
            r#"{"line":0,"character":-1}"#,
            r#"{"line":0.5,"character":0}"#,
            r#"{"line":"0","character":0}"#,
            r#"{"line":0,"character":null}"#,
            r#"{"line":true,"character":0}"#,
            r#"{"line":[],"character":0}"#,
            r#"{"line":99999999999999999999,"character":0}"#,
        ] {
            let answer = client.ask(method, &about(doc, position));
            assert_eq!(outcome(&answer), "-32602", "{method} {position}");
        }
        let answer = client.ask(method, &about(doc, r#"{"line":0,"character":3}"#));
        assert_ne!(*answer.get("result"), Json::Null, "{method}");
    }
    client.close(doc);
    let answer = client.ask(HOVER, &about(doc, r#"{"line":0,"character":3}"#));
    assert_eq!(outcome(&answer), "-32602");
    // Such a URI may have been written by somebody.
    let log = client.log();
    assert!(log.contains("request textDocument/hover"), "{log}");
    assert!(!log.contains("secret"), "{log}");
    client.stop();
}

/// A place outside of the text is the nearest one in it. The end of a name still
/// belongs to it.
fn positions_may_be_anywhere(compiler: &Compiler) {
    let mut client = Client::spawn(compiler, &Options::default());
    client.initialize(&[], &[]);
    let doc = "untitled:1";
    client.open(doc, 1, "# 😀\r\nfn ab() {}\r\nconst cd: int = 1; # 😀");
    let huge = i64::MAX;
    for (line, character, expected) in [
        (1, 2, None),
        (1, 3, Some("1:3-1:5")),
        (1, 4, Some("1:3-1:5")),
        (1, 5, Some("1:3-1:5")),
        (1, 6, None),
        (1, huge, None),
        (2, 6, Some("2:6-2:8")),
        (2, 8, Some("2:6-2:8")),
        (2, 9, None),
        (3, 0, None),
        (huge, 0, None),
        (huge, huge, None),
        (0, 0, None),
        (0, 3, None),
    ] {
        let at = format!(r#"{{"line":{line},"character":{character}}}"#);
        for method in [HOVER, DEFINITION] {
            let answer = client.ask(method, &about(doc, &at));
            let found = match answer.get("result") {
                Json::Null => None,
                result => Some(range(result)),
            };
            assert_eq!(found.as_deref(), expected, "{method} at {at}");
        }
    }
    // The end of the text, which is the end of a name, and beyond.
    client.change(doc, 2, "fn f() {} # f\nfn g");
    client.change(doc, 3, "fn f() {}\nconst g: int = 1;\nconst h: int = g");
    client.change(doc, 4, "import std.json");
    for character in [15, 16, huge] {
        let at = format!(r#"{{"line":0,"character":{character}}}"#);
        assert_eq!(outcome(&client.ask(HOVER, &about(doc, &at))), "Null");
    }
    client.stop();
}

/// The parameters of `initialize` of a client with these `capabilities`.
fn start_with(capabilities: &str, files: &Files) -> String {
    format!(
        r#"{{"capabilities":{capabilities},"workspaceFolders":[{{"uri":{},"name":"it"}}]}}"#,
        quote(&uri(&files.root))
    )
}

const WITH_CONTENT: &str = r#"{"workspace":{"textDocumentContent":{"dynamicRegistration":false}}}"#;

fn the_standard_library_is_for_clients_that_can_show_it(compiler: &Compiler) {
    let files = Files::new(&[]);
    let doc = files.uri("a.ty");
    let text = "\
import std.http;
import std.json.JsonWriter;

fn f() {
    let w = JsonWriter.new();
    w.null();
}
";
    let shown = "```typhoon\nstruct JsonWriter\n```";
    let mut client = Client::spawn(compiler, &Options::default());
    let answer = client.ask("initialize", &start_with("{}", &files));
    assert_eq!(answer.at("result.capabilities").find("workspace"), None);
    client.open(&doc, 1, text);
    let (said, _) = hover(&mut client, &doc, text, "JsonWriter.new").expect("a name");
    assert!(said.starts_with(shown), "{said}");
    for mark in ["JsonWriter;", "http", "null"] {
        let to = target(&mut client, "", &doc, text, mark);
        assert_eq!(to, None, "no client can go there from {mark}");
    }
    client.stop();

    let mut client = Client::spawn(compiler, &Options::default());
    let answer = client.ask("initialize", &start_with(WITH_CONTENT, &files));
    let schemes = answer.at("result.capabilities.workspace.textDocumentContent.schemes");
    let schemes: Vec<&str> = schemes.items().iter().map(Json::str).collect();
    assert_eq!(schemes, ["typhoon-std"]);
    client.open(&doc, 1, text);
    let to = target(&mut client, "", &doc, text, "http").expect("a module");
    assert_eq!(to, "typhoon-std:///std/http.ty 0:0-0:0");
    let to = target(&mut client, "", &doc, text, "null").expect("a method");
    let (json, place) = to.split_once(' ').expect("a URI and a place");
    assert_eq!(json, "typhoon-std:///std/json.ty");

    // Its text is that in this compiler, and the place is one in it.
    let ask = |client: &mut Client, uri: &str| {
        client.ask(CONTENT, &format!(r#"{{"uri":{}}}"#, quote(uri)))
    };
    let answer = ask(&mut client, json);
    let std = answer.at("result.text").str().to_owned();
    let on_disk = std::fs::read_to_string(repo_root().join("crates/std-sources/std/json.ty"));
    assert_eq!(std, on_disk.expect("the source of the module"));
    assert_eq!(position_of(&std, "fn null("), place);
    let proto = ask(&mut client, "typhoon-std:///std/http/proto.ty");
    assert!(proto.at("result.text").str().contains("pub fn "));
    for wrong in [
        "typhoon-std:///std/fs.ty",
        "typhoon-std:///std/nothing.ty",
        "typhoon-std:///std/../std/json.ty",
        "typhoon-std:///",
        "untitled:1",
        &doc,
        "",
    ] {
        assert_eq!(outcome(&ask(&mut client, wrong)), "-32602", "{wrong:?}");
    }
    for params in ["{}", "[]", "null", r#"{"uri":null}"#, r#"{"uri":[]}"#] {
        assert_eq!(outcome(&client.ask(CONTENT, params)), "-32602", "{params}");
    }
    let answer = client.ask_without_params(CONTENT);
    assert_eq!(outcome(&answer), "-32602");

    // An editor opens it like any other document, and may go on from there.
    client.open(json, 1, &std);
    let to = target(&mut client, json, json, &std, "_buf.append(0x2C)");
    assert!(to.is_some(), "a name in the standard library");
    client.expect(&files.base(), &[]);
    client.stop();
}

/// Whatever is wrong with the parameters, the server has not said that it can do this.
fn what_was_not_offered_is_not_there(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = Client::spawn(compiler, &Options::default());
    client.ask("initialize", &start_with("{}", &files));
    for params in [
        r#"{"uri":"typhoon-std:///std/json.ty"}"#,
        r#"{"uri":1}"#,
        "{}",
        "null",
        "[]",
        "7",
    ] {
        assert_eq!(outcome(&client.ask(CONTENT, params)), "-32601", "{params}");
    }
    assert_eq!(outcome(&client.ask_without_params(CONTENT)), "-32601");
    assert_eq!(outcome(&client.ask_without_params(HOVER)), "-32602");
    client.stop();
}

/// Nobody goes to a place in a text that is not there any more, by whichever name the
/// editor has opened it.
fn a_changed_library_has_no_places(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = Client::spawn(compiler, &Options::default());
    client.ask("initialize", &start_with(WITH_CONTENT, &files));
    let doc = files.uri("a.ty");
    let text = "import std.json.JsonWriter;\nfn f(w: JsonWriter) { w.null(); }\n";
    client.open(&doc, 1, text);
    let (json, alias) = ("typhoon-std:///std/json.ty", "typhoon-std:/std/json.ty");
    let answer = client.ask(CONTENT, &format!(r#"{{"uri":{}}}"#, quote(json)));
    let std = answer.at("result.text").str().to_owned();
    let there = position_of(&std, "fn null(");
    let to = |client: &mut Client| target(client, "", &doc, text, "null");
    let place = |uri: &str| Some(format!("{uri} {there}"));

    assert_eq!(to(&mut client), place(json));
    client.open(json, 1, &std);
    assert_eq!(to(&mut client), place(json));
    client.change(json, 2, &format!("\n{std}"));
    assert_eq!(to(&mut client), None);
    client.open(alias, 1, &std);
    assert_eq!(to(&mut client), place(alias));
    client.change(alias, 2, &format!("\n{std}"));
    client.close(json);
    assert_eq!(to(&mut client), None);
    client.close(alias);
    assert_eq!(to(&mut client), place(json));
    client.stop();
}

/// The place of the name after `fn ` at `mark`, as `range` writes it.
fn position_of(text: &str, mark: &str) -> String {
    let at = text.find(mark).expect("the mark is in the text") + "fn ".len();
    let line = text[..at].matches('\n').count();
    let start = at - text[..at].rfind('\n').map_or(0, |end| end + 1);
    let end = start + mark.len() - "fn (".len();
    format!("{line}:{start}-{line}:{end}")
}

/// Some clients write an empty table as a list. Anything else that is wrong is
/// said at once.
fn the_abilities_of_a_client_are_checked(compiler: &Compiler) {
    let files = Files::new(&[]);
    let markdown = |kind: &str| format!(r#"{{"textDocument":{{"hover":{kind}}}}}"#);
    for (capabilities, content, kind) in [
        ("{}".to_owned(), false, "markdown"),
        ("[]".to_owned(), false, "markdown"),
        (r#"{"workspace":[]}"#.to_owned(), false, "markdown"),
        (
            r#"{"workspace":{"textDocumentContent":{}}}"#.to_owned(),
            true,
            "markdown",
        ),
        (
            r#"{"workspace":{"textDocumentContent":[]}}"#.to_owned(),
            true,
            "markdown",
        ),
        (
            r#"{"workspace":{"textDocumentContent":null}}"#.to_owned(),
            false,
            "markdown",
        ),
        (markdown("{}"), false, "markdown"),
        (markdown("[]"), false, "markdown"),
        (markdown(r#"{"contentFormat":[]}"#), false, "markdown"),
        (
            markdown(r#"{"contentFormat":["markdown","plaintext"]}"#),
            false,
            "markdown",
        ),
        (
            markdown(r#"{"contentFormat":["plaintext","markdown"]}"#),
            false,
            "plaintext",
        ),
        (
            markdown(r#"{"contentFormat":["plaintext"]}"#),
            false,
            "plaintext",
        ),
        (
            markdown(r#"{"contentFormat":["other"]}"#),
            false,
            "plaintext",
        ),
    ] {
        let mut client = Client::spawn(compiler, &Options::default());
        let answer = client.ask("initialize", &start_with(&capabilities, &files));
        let given = answer.at("result.capabilities");
        assert_eq!(given.get("hoverProvider"), &Json::Bool(true));
        assert_eq!(given.get("definitionProvider"), &Json::Bool(true));
        assert_eq!(given.find("workspace").is_some(), content, "{capabilities}");
        client.open("untitled:1", 1, "fn f() {}\n");
        let at = about("untitled:1", r#"{"line":0,"character":3}"#);
        let answer = client.ask(HOVER, &at);
        let contents = answer.at("result.contents");
        assert_eq!(contents.get("kind").str(), kind, "{capabilities}");
        let fence = contents.get("value").str().contains("```");
        assert_eq!(fence, kind == "markdown", "{capabilities}");
        client.stop();
    }

    let mut client = Client::spawn(compiler, &Options::default());
    for wrong in [
        r#"{"workspace":1}"#.to_owned(),
        r#"{"workspace":{"textDocumentContent":true}}"#.to_owned(),
        markdown("7"),
        markdown(r#"{"contentFormat":"markdown"}"#),
        markdown(r#"{"contentFormat":[1]}"#),
    ] {
        let answer = client.ask("initialize", &start_with(&wrong, &files));
        assert_eq!(outcome(&answer), "-32602", "{wrong}");
    }
    client.initialize(&[], &[]);
    client.stop();
}

/// A client knows a file by the URI that it has opened it with.
fn a_file_goes_by_its_name_in_the_editor(compiler: &Compiler) {
    let files = Files::new(&[("real/geo.ty", GEO)]);
    symlink("real", files.root.join("alias")).expect("a link");
    let mut client = files.start(compiler, &["alias/main.ty"]);
    let (base, doc) = (files.base(), files.uri("alias/main.ty"));
    let text = main_with("let p = find(1); p;");
    client.open(&doc, 1, &text);
    for (mark, expected) in [
        ("Point;", "real/geo.ty 3:11-3:16"),
        ("p;", "alias/main.ty 7:8-7:9"),
    ] {
        let to = target(&mut client, &base, &doc, &text, mark);
        assert_eq!(to.as_deref(), Some(expected));
    }
    // It has not been saved.
    client.open(&files.uri("alias/geo.ty"), 1, &format!("\n{GEO}"));
    assert_eq!(
        target(&mut client, &base, &doc, &text, "Point;").as_deref(),
        Some("alias/geo.ty 4:11-4:16")
    );
    client.stop();
}

fn nothing_is_read_outside_of_the_folder(compiler: &Compiler) {
    let files = Files::new(&[("inside/x.ty", ""), ("outside/geo.ty", GEO)]);
    symlink("../outside/geo.ty", files.root.join("inside/geo.ty")).expect("a link");
    let mut client = Client::start(compiler, &[&files.root.join("inside")], &[]);
    let (base, doc) = (files.base(), files.uri("inside/main.ty"));
    let text = main_with("let p = find(1); p;");
    client.open(&doc, 1, &text);
    for mark in ["Point;", "p;"] {
        assert_eq!(target(&mut client, &base, &doc, &text, mark), None);
        assert_eq!(hover(&mut client, &doc, &text, mark), None);
    }
    client.stop();
}

fn the_new_syntax_of_patterns_has_names(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let (base, doc) = (files.base(), files.uri("a.ty"));
    let text = "\
union Shape { Circle(radius: float), Dot }
fn f(s: Shape) -> float {
    if let Shape.Circle(radius=one) = s { print(one); }
    while let Shape.Circle(radius=two) = s { print(two); break; }
    let size = match s {
        Shape.Circle(radius=three) if three > 1.0 => three,
        _ => 0.0,
    };
    return size;
}
";
    client.open(&doc, 1, text);
    for (mark, name, place) in [
        ("one);", "one", "2:31-2:34"),
        ("two);", "two", "3:34-3:37"),
        ("three >", "three", "5:28-5:33"),
        ("three,", "three", "5:28-5:33"),
    ] {
        let to = target(&mut client, &base, &doc, text, mark);
        assert_eq!(to, Some(format!("a.ty {place}")), "{mark}");
        let (shown, _) = hover(&mut client, &doc, text, mark).expect("a name");
        assert_eq!(shown, format!("```typhoon\n{name}: float\n```"));
    }
    client.expect(&base, &[]);
    client.stop();
}

/// The largest program there is, with one of its files open.
fn the_compiler_itself_can_be_read(compiler: &Compiler) {
    let root = repo_root().join("compiler");
    let mut client = Client::start(compiler, &[&root], &["main.ty"]);
    let base = format!("{}/", uri(&root));
    let doc = uri(&root.join("lsp/server.ty"));
    let text = std::fs::read_to_string(root.join("lsp/server.ty")).expect("the server");
    client.open(&doc, 1, &text);
    let to = target(&mut client, &base, &doc, &text, "Session.new(").expect("a struct");
    assert!(to.starts_with("lsp/session.ty "), "{to}");
    let (shown, _) = hover(&mut client, &doc, &text, "transport.wants_debug").expect("a module");
    assert!(
        shown.starts_with("```typhoon\nmodule lsp.transport\n```\n\n"),
        "{shown}"
    );
    client.stop();
}

/// The start of a function in which each line makes the name of a type twice as long.
fn doubled(count: usize) -> String {
    let mut text = "fn main() {\n    let x0 = 1;\n".to_owned();
    for i in 1..=count {
        text += &format!("    let x{i} = (x{0}, x{0});\n", i - 1);
    }
    text
}

/// The name of the last type here has 12 KiB. Of one that is as long as a program can make it,
/// only the beginning is shown.
fn a_type_with_many_parts_has_a_short_name(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = doubled(10) + "}\n";
    client.open(&doc, 1, &text);
    for (mark, begins) in [
        ("x1 =", "let x1: tuple<int, int>\n"),
        ("x10 =", "let x10: tuple<tuple<"),
        ("x9);", "let x9: tuple<tuple<"),
    ] {
        let (shown, _) = hover(&mut client, &doc, &text, mark).expect("a name");
        let shown = shown.strip_prefix("```typhoon\n").expect("some code");
        assert!(shown.starts_with(begins), "{shown}");
        assert!(shown.len() < 1_000, "{} bytes", shown.len());
    }
    client.expect(&files.base(), &[]);
    client.stop();
}

/// Written down, the names of all the types here would take one and a half gigabytes. The
/// check ends as soon as one has more than 16 KiB, and says so.
fn a_type_without_end_has_no_name(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text = "fn early() { nothing(); }\n".to_owned() + &doubled(26) + "    late();\n}\n";
    client.open(&doc, 1, &text);
    for mark in ["x1 =", "x26 =", "early"] {
        assert_eq!(hover(&mut client, &doc, &text, mark), None, "{mark}");
    }
    let told = "this program needs more room than the editor has; the rest was not checked";
    let first = "cannot find function `nothing` in this scope";
    client.expect(
        &files.base(),
        &[&format!("a.ty@1: 0:0 {told} | 0:13 {first}")],
    );
    if let Some(peak) = client.peak_memory() {
        assert!(peak < 100 << 20, "{peak} bytes");
    }
    client.stop();
}

/// The checker itself makes the name of an instance, here one of 12 KiB. Whoever asks
/// again and again must not get a copy of it each time.
fn an_instance_with_many_parts_has_a_short_name(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let text =
        "fn sink<T>(x: T) { let y = x; }\n".to_owned() + &doubled(10) + "    sink(x10);\n}\n";
    client.open(&doc, 1, &text);
    let ask = |client: &mut Client| {
        let (shown, _) = hover(client, &doc, &text, "x; }").expect("a name");
        let begins = "```typhoon\nx: tuple<tuple<";
        assert!(shown.starts_with(begins), "{shown}");
        assert!(shown.contains("\nin `sink<tuple<tuple<"), "{shown}");
        assert!(shown.len() < 1_200, "{} bytes", shown.len());
    };
    ask(&mut client);
    let before = client.peak_memory();
    for _ in 0..50 {
        ask(&mut client);
    }
    if let (Some(before), Some(after)) = (before, client.peak_memory()) {
        assert!(after < before + (4 << 20), "{before}, and {after} bytes");
    }
    client.expect(&files.base(), &[]);
    client.stop();
}
