//! The diagnostics and the edits that `typhoon lsp` sends for documents that are
//! open, and that they are those of `typhoon check` and `typhoon fmt`.
//!
//! The rules behind them — which file is checked from where, what is taken back
//! from whom, how places are counted — have self-tests in `compiler/lsp/`. The
//! tests here are about all of it working together.

use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use crate::compiler::{Compiler, repo_root};
use crate::json::{Json, quote};
use crate::lsp_client::{Client, Files, LIMIT, change, uri};
use crate::proc::run_text;
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        every_kind_of_error_is_shown_and_taken_back,
        the_text_in_the_editor_counts,
        errors_in_other_files_are_shown_there,
        a_file_without_main_is_no_error,
        the_directory_of_the_imports_is_found,
        a_document_that_is_no_file_has_no_modules,
        two_entries_share_a_file,
        an_import_that_comes_and_goes_leaves_nothing_behind,
        two_names_of_one_file,
        nested_folders_keep_an_entry_in_its_own,
        places_are_counted_in_utf16,
        formatting_agrees_with_the_command_line,
        what_cannot_be_formatted_is_left_alone,
        diagnostics_agree_with_the_command_line,
    ]
}

// --- diagnostics ---

fn every_kind_of_error_is_shown_and_taken_back(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    client.open(&doc, 1, "fn main() {\n    let a = 'x\n}\n");
    client.expect(&files.base(), &["a.ty@1: 1:12 unterminated string literal | 1:14 expected `;` after a `let` declaration, found `}`"]);
    client.change(&doc, 2, "fn main() {\n    let a = ;\n}\n");
    client.expect(
        &files.base(),
        &["a.ty@2: 1:12 expected an expression, found `;`"],
    );
    client.change(
        &doc,
        3,
        "fn main() {\n    let a: int = \"\";\n    print(b);\n}\n",
    );
    client.expect(
        &files.base(),
        &["a.ty@3: 1:17 mismatched types: expected `int`, found `str` | 2:10 cannot find value `b` in this scope"],
    );
    client.change(&doc, 4, "fn main() {}\n");
    client.expect(&files.base(), &[]);
    let last = &client.published[&doc];
    assert_eq!((last.version, last.items.len()), (Some(4), 0));
    client.stop();
}

fn the_text_in_the_editor_counts(compiler: &Compiler) {
    let good = "pub fn f() -> int {\n    return 1;\n}\n";
    let bad = "pub fn f() -> int {\n    return x;\n}\n";
    let main = "import good;\nimport bad;\nimport unsaved.deep.new;\n\nfn main() {\n    print(good.f() + bad.f() + new.f());\n}\n";
    let files = Files::new(&[("good.ty", good), ("bad.ty", bad), ("main.ty", main)]);
    let missing = "main.ty: 2:7 cannot find module or item `unsaved.deep.new`";
    let wrong = "1:11 cannot find value `x` in this scope";
    let mut client = files.start(compiler, &["main.ty"]);
    client.expect(&files.base(), &[missing]);

    // It is in no directory yet.
    client.open(&files.uri("unsaved/deep/new.ty"), 1, good);
    client.expect(&files.base(), &[&format!("bad.ty: {wrong}")]);
    client.open(&files.uri("good.ty"), 1, bad);
    client.open(&files.uri("bad.ty"), 1, good);
    client.expect(&files.base(), &[&format!("good.ty@1: {wrong}")]);
    client.close(&files.uri("good.ty"));
    client.close(&files.uri("bad.ty"));
    client.expect(&files.base(), &[&format!("bad.ty: {wrong}")]);

    // Somebody else corrects it.
    files.write("bad.ty", good);
    client.notify("workspace/didChangeWatchedFiles", r#"{"changes":[]}"#);
    client.expect(&files.base(), &[]);
    client.stop();
}

fn errors_in_other_files_are_shown_there(compiler: &Compiler) {
    let files = Files::new(&[
        (
            "a b/util.ty",
            "pub fn f(n: int) {}\npub fn g() {\n    wrong;\n}\n",
        ),
        ("a b/main.ty", ""),
    ]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a b/main.ty");
    client.open(&doc, 1, "import util;\n\nfn main() {\n    util.f();\n}\n");
    let wrong = "a%20b/util.ty: 2:4 cannot find value `wrong` in this scope";
    client.expect(
        &files.base(),
        &[
            "a%20b/main.ty@1: 3:4 missing argument `n` in the call to `util.f`",
            wrong,
        ],
    );
    client.change(&doc, 2, "import util;\n\nfn main() {\n    util.f(1);\n}\n");
    client.expect(&files.base(), &[wrong]);
    client.close(&doc);
    client.expect(&files.base(), &[]);
    client.stop();
}

fn a_file_without_main_is_no_error(compiler: &Compiler) {
    let files = Files::new(&[("main.ty", "fn helper() {}\n")]);
    let none = "main.ty@1: 0:0 this program has no `main` function";
    for (entries, expected) in [(&[][..], &[][..]), (&["main.ty"], &[none])] {
        let mut client = files.start(compiler, entries);
        let doc = files.uri("main.ty");
        client.open(&doc, 1, "fn helper() {}\n");
        client.expect(&files.base(), expected);
        // Whoever has one has to have it right.
        client.change(&doc, 2, "fn main(n: int) {}\n");
        client.expect(
            &files.base(),
            &["main.ty@2: 0:8 `main` must not take parameters"],
        );
        client.stop();
    }
}

fn the_directory_of_the_imports_is_found(compiler: &Compiler) {
    let nodes = "pub struct Node {\n    name: str\n}\n";
    let state =
        "import ast.nodes;\n\npub fn first(n: nodes.Node) -> str {\n    return n.name;\n}\n";
    let files = Files::new(&[("src/ast/nodes.ty", nodes), ("src/parser/state.ty", state)]);
    let stmts = "import ast.nodes.Node;\nimport parser.state;\n\npub fn f() -> int {\n    return state.first(Node(name=\"\"));\n}\n";
    let mut client = files.start(compiler, &[]);
    client.open(&files.uri("src/parser/stmts.ty"), 1, stmts);
    client.expect(
        &files.base(),
        &["src/parser/stmts.ty@1: 4:11 mismatched types: expected `int`, found `str`"],
    );
    client.wait_for_log(&format!("from {}:", files.root.join("src").display()));
    client.stop();
}

fn a_document_that_is_no_file_has_no_modules(compiler: &Compiler) {
    let mut client = Client::start(compiler, &[], &[]);
    client.open(
        "untitled:Untitled-1",
        1,
        "import util;\nimport std.env;\n\nfn main() {\n    print(env.args());\n}\n",
    );
    client.expect(
        "",
        &["untitled:Untitled-1@1: 0:7 cannot find module `util`"],
    );
    let answer = client.ask(
        "textDocument/formatting",
        r#"{"textDocument":{"uri":"untitled:Untitled-1"}}"#,
    );
    assert_eq!(answer.get("result").items().len(), 0);
    client.stop();
}

// --- several roots ---

fn two_entries_share_a_file(compiler: &Compiler) {
    let main = "import util;\n\nfn main() {\n    print(util.f(1));\n}\n";
    let good = "pub fn f(n: int) -> int {\n    return n;\n}\n";
    let bad = "pub fn f(n: int) -> int {\n    return m;\n}\n";
    let files = Files::new(&[("a.ty", main), ("b.ty", main), ("util.ty", bad)]);
    let mut client = files.start(compiler, &["a.ty", "b.ty"]);
    let wrong = "1:11 cannot find value `m` in this scope";
    // Both have found it, and it is shown once.
    client.expect(&files.base(), &[&format!("util.ty: {wrong}")]);
    let doc = files.uri("util.ty");
    client.open(&doc, 1, good);
    client.expect(&files.base(), &[]);
    client.change(&doc, 2, bad);
    client.expect(&files.base(), &[&format!("util.ty@2: {wrong}")]);
    // Wrong for one of them alone.
    client.open(&files.uri("a.ty"), 1, &main.replace('1', "\"\""));
    client.change(&doc, 3, good);
    client.expect(
        &files.base(),
        &["a.ty@1: 3:17 mismatched types: expected `int`, found `str`"],
    );
    client.close(&files.uri("a.ty"));
    client.close(&doc);
    client.expect(&files.base(), &[&format!("util.ty: {wrong}")]);
    client.stop();
}

fn an_import_that_comes_and_goes_leaves_nothing_behind(compiler: &Compiler) {
    let with = "import util;\n\nfn main() {\n    util.f();\n}\n";
    let files = Files::new(&[("main.ty", with), ("util.ty", "pub fn f() {}\n")]);
    let mut client = files.start(compiler, &["main.ty"]);
    let (main, util) = (files.uri("main.ty"), files.uri("util.ty"));
    client.open(&main, 1, with);
    client.open(&util, 1, "pub fn f() {\n    one;\n}\n");
    client.expect(
        &files.base(),
        &["util.ty@1: 1:4 cannot find value `one` in this scope"],
    );
    // It is still open, so it is still checked, now for itself.
    client.change(&main, 2, "fn main() {}\n");
    client.change(&util, 2, "pub fn f() {\n    two;\n}\n");
    client.expect(
        &files.base(),
        &["util.ty@2: 1:4 cannot find value `two` in this scope"],
    );
    client.change(&main, 3, with);
    client.change(&util, 3, "pub fn f() {\n    three;\n}\n");
    client.expect(
        &files.base(),
        &["util.ty@3: 1:4 cannot find value `three` in this scope"],
    );
    client.change(&util, 4, "pub fn f() {}\n");
    client.expect(&files.base(), &[]);
    client.stop();
}

fn two_names_of_one_file(compiler: &Compiler) {
    let text = |name: &str| format!("pub fn f() {{\n    {name};\n}}\n");
    let wrong = |name: &str| format!("1:4 cannot find value `{name}` in this scope");
    let main = "import real.u;\n\nfn main() {\n    u.f();\n}\n";
    let files = Files::new(&[("real/u.ty", &text("e0")), ("main.ty", main)]);
    symlink("real", files.root.join("alias")).expect("a link");
    let (a, b) = (files.uri("alias/u.ty"), files.uri("real/u.ty"));
    let base = files.base();
    let mut client = files.start(compiler, &["main.ty"]);
    client.expect(&base, &[&format!("real/u.ty: {}", wrong("e0"))]);

    client.open(&a, 1, &text("e1"));
    client.expect(&base, &[&format!("alias/u.ty@1: {}", wrong("e1"))]);
    client.open(&b, 1, &text("e1"));
    client.expect(
        &base,
        &[
            &format!("alias/u.ty@1: {}", wrong("e1")),
            &format!("real/u.ty@1: {}", wrong("e1")),
        ],
    );
    // The last one that was changed counts, and the other one shows something else.
    client.change(&b, 2, &text("e2"));
    client.expect(&base, &[&format!("real/u.ty@2: {}", wrong("e2"))]);
    client.change(&a, 2, &text("e2"));
    client.expect(
        &base,
        &[
            &format!("alias/u.ty@2: {}", wrong("e2")),
            &format!("real/u.ty@2: {}", wrong("e2")),
        ],
    );
    client.change(&a, 3, &text("return"));
    client.expect(&base, &[]);
    client.close(&a);
    client.expect(&base, &[&format!("real/u.ty@2: {}", wrong("e2"))]);
    client.close(&b);
    client.expect(&base, &[&format!("real/u.ty: {}", wrong("e0"))]);
    client.stop();
}

fn nested_folders_keep_an_entry_in_its_own(compiler: &Compiler) {
    let start = "import util;\n\nfn main() {\n    util.f();\n}\n";
    let util = |name: &str| format!("pub fn f() {{\n    {name};\n}}\n");
    let found = |name: &str| format!("1:4 cannot find value `{name}` in this scope");
    let files = Files::new(&[
        ("ws/src/start.ty", start),
        ("ws/src/util.ty", &util("in_src")),
        ("ws/app/util.ty", &util("in_app")),
        ("out/util.ty", &util("outside")),
        ("out/start.ty", start),
    ]);
    symlink("../src/start.ty", files.root.join("ws/app/main.ty")).expect("a link");
    let (ws, src) = (files.root.join("ws"), files.root.join("ws/src"));
    let folders: [[&Path; 2]; 2] = [[&ws, &src], [&src, &ws]];
    let base = files.base();
    for folders in &folders {
        let mut client = Client::start(compiler, folders, &["app/main.ty"]);
        client.expect(&base, &[&format!("ws/app/util.ty: {}", found("in_app"))]);
        client.open(&files.uri("ws/app/util.ty"), 1, &util("unsaved"));
        let edited = start.replace("util.f()", "util.f(); start");
        client.open(&files.uri("ws/src/start.ty"), 1, &edited);
        client.expect(
            &base,
            &[
                &format!("ws/app/util.ty@1: {}", found("unsaved")),
                "ws/src/start.ty@1: 3:14 cannot find value `start` in this scope",
            ],
        );
        client.stop();
        // On its own, it belongs to the inner folder.
        let mut client = Client::start(compiler, folders, &[]);
        client.open(&files.uri("ws/src/start.ty"), 1, start);
        client.expect(&base, &[&format!("ws/src/util.ty: {}", found("in_src"))]);
        client.stop();
    }

    // A link may not lead out of the folder, neither to a module nor to an entry.
    let relink = |name: &str, target: &str| {
        let path = files.root.join(name);
        std::fs::remove_file(&path).expect("remove a file");
        symlink(target, path).expect("a link");
    };
    relink("ws/app/util.ty", "../../out/util.ty");
    for folders in &folders {
        let mut client = Client::start(compiler, folders, &["app/main.ty"]);
        client.expect(
            &base,
            &["ws/src/start.ty: 0:7 cannot read module `util`: it is a symbolic link that leaves the project"],
        );
        client.stop();
    }
    relink("ws/app/main.ty", "../../out/start.ty");
    for folders in &folders {
        let mut client = Client::start(compiler, folders, &["app/main.ty"]);
        client
            .wait_for_log("the entry `app/main.ty` is ignored: it is outside the workspace folder");
        client.expect(&base, &[]);
        client.stop();
    }
}

// --- places ---

fn places_are_counted_in_utf16(compiler: &Compiler) {
    let mut client = Client::start(compiler, &[], &[]);
    let line = "    print(\"中😀é\", wrong);";
    // The emoji takes two units, and every other character one.
    let place = "10:18 cannot find value `wrong` in this scope".replace("10:", "");
    for (version, (text, line_number)) in [
        (format!("fn main() {{\n{line}\n}}\n"), 1),
        (format!("fn main() {{\r\n\r\n{line}\r\n}}\r\n"), 2),
        // A `\r` alone ends a line for an editor, but not a comment.
        (format!("# a\rb\nfn main() {{\n{line}\n}}\n"), 3),
    ]
    .iter()
    .enumerate()
    {
        let version = i64::try_from(version).expect("a small number");
        client.change("untitled:a", version, text);
        client.expect(
            "",
            &[&format!("untitled:a@{version}: {line_number}:{place}")],
        );
    }
    client.stop();
}

// --- formatting ---

/// The byte offset of a position in `text`, which has no `\r` alone.
fn offset(text: &str, at: &Json) -> usize {
    let number =
        |name| usize::try_from(at.get(name).int().expect("a number")).expect("not negative");
    let start = match number("line") {
        0 => 0,
        line => text.match_indices('\n').nth(line - 1).expect("the line").0 + 1,
    };
    let mut units = number("character");
    let mut at = start;
    for c in text[start..].chars() {
        if units == 0 {
            break;
        }
        units -= c.len_utf16();
        at += c.len_utf8();
    }
    at
}

/// Asks the server to format `uri`, whose text is `text`: the new text, and how
/// many edits that took.
pub(super) fn formatted(client: &mut Client, uri: &str, text: &str) -> (String, usize) {
    let params = format!(
        r#"{{"textDocument":{{"uri":{}}},"options":{{"tabSize":8,"insertSpaces":false}}}}"#,
        quote(uri)
    );
    let answer = client.ask("textDocument/formatting", &params);
    let edits = answer.get("result").items();
    let mut out = text.to_owned();
    for edit in edits {
        let from = offset(text, edit.at("range.start"));
        let to = offset(text, edit.at("range.end"));
        out.replace_range(from..to, edit.get("newText").str());
    }
    (out, edits.len())
}

fn formatting_agrees_with_the_command_line(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    let mut version = 0;
    for text in [
        "fn main() {}\n",
        "fn   main( ) {   }\n",
        "fn main() {}",
        "",
        "\n\n",
        "\n\nfn main() {}\n\n\n",
        "# 😀\nfn f(a:int)->int{\nreturn a+1;\n}\n\n# 中\nfn main() {\n  print( f( 1 ) ) ;\n}\n",
        "fn f() -> Result<None, str> {\n    return Ok(  None  );\n}\n",
        "fn f() -> Result<int, str> {\n  let a = 1;\n    return Ok(a);\n}\n",
        "import std.env;\r\nfn main() {\r\n  print(env.args());\r\n}\r\n",
    ] {
        version += 1;
        client.change(&doc, version, text);
        files.write("b.ty", text);
        let path = files.root.join("b.ty");
        let mut cmd = compiler.command();
        let (code, expected, stderr) = run_text(cmd.args(["fmt", "--stdout"]).arg(path), LIMIT);
        assert_eq!((code, stderr.as_str()), (0, ""), "{text:?}");
        let (found, edits) = formatted(&mut client, &doc, text);
        assert_eq!(found, expected, "{text:?}");
        assert_eq!(edits, usize::from(text != expected), "{text:?}");
    }
    client.stop();
}

fn what_cannot_be_formatted_is_left_alone(compiler: &Compiler) {
    let mut client = Client::start(compiler, &[], &[]);
    let doc = "untitled:a";
    let wrong = "fn  main( {\n";
    client.open(doc, 1, wrong);
    assert_eq!(formatted(&mut client, doc, wrong), (wrong.to_owned(), 0));

    // Half of a surrogate pair cannot be sent back as it was.
    let text = "fn  main() {\n    print(\"X\");\n}\n";
    let half = change(doc, 2, text).replace('X', "\\ud83d");
    client.notify("textDocument/didChange", &half);
    assert_eq!(formatted(&mut client, doc, text), (text.to_owned(), 0));
    client.wait_for_log("not formatted: untitled:#1: it has half of a surrogate pair");
    client.change(doc, 3, text);
    let right = text.replace("fn  ", "fn ");
    assert_eq!(formatted(&mut client, doc, text), (right, 1));

    // `typhoon fmt` refuses a file with a NUL character. How a program writes one
    // is something else.
    let nul = "# a\0b\nfn  main() {}\n";
    client.change(doc, 4, nul);
    assert_eq!(formatted(&mut client, doc, nul), (nul.to_owned(), 0));
    client.wait_for_log("not formatted: untitled:#1: it has a NUL character");
    let escaped = "fn  main() {\n    print(\"\\0\");\n}\n";
    client.change(doc, 5, escaped);
    let right = escaped.replace("fn  ", "fn ");
    assert_eq!(formatted(&mut client, doc, escaped), (right, 1));
    client.stop();
}

// --- the command line and the server ---

/// What a check finds: a line and a column from 1, and the first line of the
/// message.
pub(super) type Found = Vec<(usize, usize, String)>;

/// What `typhoon check` finds in `file`, everything, in the order of the places.
pub(super) fn checked(compiler: &Compiler, root: &Path, file: &str) -> Found {
    let mut cmd: Command = compiler.command();
    let (_, _, stderr) = run_text(cmd.current_dir(root).args(["check", file]), LIMIT);
    let mut found = Vec::new();
    let mut lines = stderr.lines().peekable();
    while let Some(line) = lines.next() {
        let Some(text) = line
            .strip_prefix("error: ")
            .or_else(|| line.strip_prefix("warning: "))
        else {
            continue;
        };
        let place = lines
            .peek()
            .and_then(|next| next.trim_start().strip_prefix("--> "))
            .and_then(|place| place.strip_prefix(file)?.strip_prefix(':')?.split_once(':'));
        let number = |digits: &str| digits.parse().expect("a number");
        let (row, column) = place.map_or((1, 1), |(row, column)| (number(row), number(column)));
        found.push((row, column, text.to_owned()));
    }
    found.sort_unstable();
    found
}

/// Every case of `tests/fail` that is one file, with what is [`checked`] in it.
pub(super) fn single_files(compiler: &Compiler) -> Vec<(String, Found)> {
    let root = &repo_root().join("tests/fail");
    let mut names: Vec<String> = std::fs::read_dir(root)
        .expect("the cases")
        .map(|entry| entry.expect("a case").file_name())
        .map(|name| name.into_string().expect("UTF-8"))
        .filter(|name| Path::new(name).extension().is_some_and(|ext| ext == "ty"))
        .collect();
    names.sort_unstable();
    assert!(names.len() > 400, "{} cases", names.len());

    // The command line starts a process for every case.
    std::thread::scope(|scope| {
        let parts: Vec<_> = names
            .chunks(names.len().div_ceil(4))
            .map(|part| {
                scope.spawn(move || {
                    let of = |name: &String| (name.clone(), checked(compiler, root, name));
                    part.iter().map(of).collect::<Vec<_>>()
                })
            })
            .collect();
        let join = parts.into_iter().map(|part| part.join().expect("check"));
        join.flatten().collect()
    })
}

/// Where the command line shows what the server says about line `line`, both
/// counted from 0 there, and after `units` UTF-16 units.
pub(super) fn shown_place(text: &str, line: usize, mut units: usize) -> (usize, usize) {
    let lines: Vec<&str> = text.lines().collect();
    if line > 0 && line == lines.len() {
        // The end of the file, which is shown after the last line break.
        return (line, lines[line - 1].chars().count() + 2);
    }
    let mut column = 1;
    for c in lines.get(line).unwrap_or(&"").chars() {
        if units == 0 {
            break;
        }
        units -= c.len_utf16();
        column += 1;
    }
    (line + 1, column)
}

/// The program of a case in one file is wrong in the same places, for the same
/// reasons, whoever checks it. The same thing twice is sent once; how often each
/// is found is compared in `lsp_changes.rs`.
fn diagnostics_agree_with_the_command_line(compiler: &Compiler) {
    let root = repo_root().join("tests/fail");
    let cases = single_files(compiler);
    let entries: Vec<&str> = cases.iter().map(|(name, _)| name.as_str()).collect();
    let mut client = Client::start(compiler, &[&root], &entries);
    let deadline = Instant::now() + LIMIT;
    for (name, mut expected) in cases.iter().cloned() {
        let doc = uri(&std::fs::canonicalize(root.join(&name)).expect("canonicalize"));
        let text = std::fs::read_to_string(root.join(&name)).expect("a case");
        while !client.published.contains_key(&doc) {
            assert!(client.next(deadline).is_some(), "nothing about {name}");
        }
        let items = client.published[&doc].items.iter().map(|item| {
            let (place, message) = item.split_once(' ').expect("a place");
            let (line, units) = place.split_once(':').expect("a line and a character");
            let number = |digits: &str| digits.parse().expect("a number");
            let (row, column) = shown_place(&text, number(line), number(units));
            (row, column, message.to_owned())
        });
        let mut found: Found = items.collect();
        found.sort_unstable();
        expected.dedup();
        assert_eq!(found, expected, "{name}");
    }
    client.stop();
}
