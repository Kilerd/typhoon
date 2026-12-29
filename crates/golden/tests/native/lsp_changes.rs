//! What `typhoon lsp` says while files and documents change under it: in the
//! editor, on disk, or in one of them alone. And that what it says about a file
//! is all that a check finds, neither more nor less.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::compiler::{Compiler, repo_root};
use crate::json::Json;
use crate::lsp_client::{Client, Files, LIMIT, Options, uri};
use crate::lsp_documents::{checked, formatted, shown_place, single_files};
use crate::proc::run_text;
use crate::run::{Test, tests};
use crate::scratch::Scratch;
use crate::terminal::open_terminal;

pub(super) fn tests() -> Vec<Test> {
    tests![
        a_name_that_becomes_another_file_keeps_its_document,
        an_open_file_does_not_get_out_of_its_folder,
        nor_does_one_that_is_in_no_folder,
        an_entry_that_becomes_another_file_lets_go_of_the_old_one,
        a_late_change_changes_nothing,
        a_module_that_is_gone_is_gone_for_all,
        a_link_that_leads_elsewhere_does_so_for_all,
        a_module_that_has_come_is_there_for_all,
        a_file_with_two_names_is_gone_and_back_for_both,
        a_module_that_is_gone_is_so_while_somebody_types,
        places_in_other_files_are_never_old_ones,
        names_in_another_case_are_as_the_volume_has_them,
        a_session_works_on_a_terminal,
        only_so_many_diagnostics_are_sent,
        a_check_finds_what_the_command_line_shows,
    ]
}

const WATCHED: &str = "workspace/didChangeWatchedFiles";

/// What was ever sent about the document `uri`.
fn ever_told<'a>(client: &'a Client, uri: &str) -> Vec<&'a [Json]> {
    let about = |message: &&Json| message.at("params.uri").str() == uri;
    let told = client.history.iter().filter(about);
    told.map(|message| message.at("params.diagnostics").items())
        .collect()
}

/// A module that uses `name`, which nothing has declared.
fn wrong(name: &str) -> String {
    format!("pub fn f() {{\n    {name};\n}}\n")
}

/// What is found in [`wrong`].
fn undeclared(name: &str) -> String {
    format!("1:4 cannot find value `{name}` in this scope")
}

// --- names and files ---

/// The document stays what is checked, although its name was a link when it was
/// opened and is a file with something else in it now.
fn a_name_that_becomes_another_file_keeps_its_document(compiler: &Compiler) {
    for told in [true, false] {
        let files = Files::new(&[("a.ty", "fn main() {}\n")]);
        symlink("a.ty", files.root.join("z.ty")).expect("a link");
        let mut client = files.start(compiler, &[]);
        let doc = files.uri("z.ty");
        client.open(&doc, 1, "fn main() {}\n");
        client.wait_for_log("checked ");

        fs::remove_file(files.root.join("z.ty")).expect("remove the link");
        files.write("z.ty", "fn main() { wrong; }\n");
        if told {
            client.notify(WATCHED, r#"{"changes":[]}"#);
        }
        client.expect(&files.base(), &[]);
        client.change(&doc, 2, "fn main() {}\n\n");
        client.expect(&files.base(), &[]);
        client.change(&doc, 3, "fn main() { mine; }\n");
        let mine = "z.ty@3: 0:12 cannot find value `mine` in this scope";
        client.expect(&files.base(), &[mine]);
        client.change(&doc, 4, "fn main() {}\n");
        client.expect(&files.base(), &[]);

        let sent = ever_told(&client, &doc);
        assert_eq!(sent.iter().map(|items| items.len()).max(), Some(1));
        assert!(
            !format!("{sent:?}").contains("`wrong`"),
            "what is on disk was sent for the document: {sent:?}"
        );
        client.stop();
    }
}

/// The directory of an open file becomes a link out of the folder, and then
/// everything is looked at again. What is out there is neither read nor listed.
fn an_open_file_does_not_get_out_of_its_folder(compiler: &Compiler) {
    let text = "import u;\n\nfn main() {\n    u.f();\n}\n";
    let files = Files::new(&[
        ("ws/real/u.ty", &wrong("inside")),
        ("out/u.ty", &wrong("outside")),
    ]);
    let dir = files.root.join("ws/dir");
    symlink("real", &dir).expect("a link");
    let mut client = Client::start(compiler, &[&files.root.join("ws")], &[]);
    let (doc, other) = (files.uri("ws/dir/z.ty"), "untitled:other");
    client.open(&doc, 1, text);
    let inside = format!("ws/real/u.ty: {}", undeclared("inside"));
    client.expect(&files.base(), &[&inside]);

    fs::remove_file(&dir).expect("remove the link");
    symlink("../out", &dir).expect("a link");
    let saved = format!(r#"{{"textDocument":{{"uri":"{other}"}}}}"#);
    let steps: [&dyn Fn(&mut Client); 4] = [
        &|client| client.notify(WATCHED, r#"{"changes":[]}"#),
        &|client| client.open(other, 1, "fn main() {}\n"),
        &|client| client.notify("textDocument/didSave", &saved),
        &|client| client.close(other),
    ];
    for (step, version) in steps.iter().zip(2..) {
        step(&mut client);
        client.change(
            &doc,
            version,
            &format!("{}{text}", "\n".repeat(version as usize)),
        );
        let missing = format!("ws/dir/z.ty@{version}: {version}:7 cannot find module `u`");
        client.expect(&files.base(), &[&missing]);
    }
    let sent = format!("{:?}", client.history);
    assert!(
        !sent.contains("outside") && !sent.contains("/out/"),
        "{sent}"
    );
    assert!(!client.log().contains("/out"), "{}", client.log());

    // Whoever opens it again wants it as it is now.
    client.close(&doc);
    client.open(&doc, 1, text);
    let outside = format!("out/u.ty: {}", undeclared("outside"));
    client.expect(&files.base(), &[&outside]);
    client.stop();
}

/// Without a folder it is the directory of the file that nothing outside of is
/// read, also when its name leads to that directory itself.
fn nor_does_one_that_is_in_no_folder(compiler: &Compiler) {
    let text = "import u;\n\nfn main() {\n    u.f();\n}\n";
    let files = Files::new(&[
        ("u.ty", &wrong("outside")),
        ("sub/z.ty", text),
        ("box.ty/entry.ty", text),
    ]);
    let boxed = files.root.join("z.ty");
    symlink("box.ty/entry.ty", &boxed).expect("a link");
    let mut client = Client::start(compiler, &[], &[]);
    let missing =
        |name: &str, version: i64| format!("{name}@{version}: 0:7 cannot find module `u`");
    let both = ["sub/z.ty", "z.ty"];
    for name in both {
        client.open(&files.uri(name), 1, text);
    }
    let told = both.map(|name| missing(name, 1));
    client.expect(&files.base(), &told.each_ref().map(String::as_str));

    let below = files.root.join("sub/z.ty");
    fs::remove_file(&below).expect("remove the file");
    symlink(".", &below).expect("a link");
    fs::remove_dir_all(files.root.join("box.ty")).expect("remove the directory");
    files.write("box.ty", "");
    fs::remove_file(&boxed).expect("remove the link");
    symlink("box.ty", &boxed).expect("a link");
    client.notify(WATCHED, r#"{"changes":[]}"#);
    for name in both {
        client.change(&files.uri(name), 2, &format!("{text}\n"));
    }
    let told = both.map(|name| missing(name, 2));
    client.expect(&files.base(), &told.each_ref().map(String::as_str));
    let sent = format!("{:?}", client.history);
    assert!(!sent.contains("outside"), "{sent}");
    client.stop();
}

fn an_entry_that_becomes_another_file_lets_go_of_the_old_one(compiler: &Compiler) {
    let bad = |name: &str| format!("fn main() {{\n    {name};\n}}\n");
    let files = Files::new(&[("a.ty", ""), ("b.ty", &bad("in_b"))]);
    let main = files.root.join("main.ty");
    symlink("a.ty", &main).expect("a link");
    let mut client = files.start(compiler, &["main.ty"]);
    let doc = files.uri("a.ty");
    client.open(&doc, 1, &bad("one"));
    let in_a = |version: i64, name: &str| format!("a.ty@{version}: {}", undeclared(name));
    client.expect(&files.base(), &[&in_a(1, "one")]);

    fs::remove_file(&main).expect("remove the link");
    symlink("b.ty", &main).expect("a link");
    client.notify(WATCHED, r#"{"changes":[]}"#);
    let in_b = format!("b.ty: {}", undeclared("in_b"));
    client.expect(&files.base(), &[&in_a(1, "one"), &in_b]);
    client.change(&doc, 2, &bad("two"));
    client.expect(&files.base(), &[&in_a(2, "two"), &in_b]);
    client.stop();
}

/// On a volume that does not tell `U.ty` from `u.ty`, both are one file, and the
/// text in the editor is that of the module, whatever name it was opened with.
/// Anywhere else they are two.
fn names_in_another_case_are_as_the_volume_has_them(compiler: &Compiler) {
    let main = "import dir.u;\n\nfn main() {\n    u.f();\n}\n";
    let files = Files::new(&[("dir/u.ty", &wrong("on_disk")), ("main.ty", main)]);
    let same = files.root.join("DIR/U.ty").exists();
    println!("names in another case are the same: {same}");
    let base = files.base();
    let on_disk = format!("dir/u.ty: {}", undeclared("on_disk"));
    let mut client = files.start(compiler, &["main.ty"]);
    client.expect(&base, &[&on_disk]);

    let doc = files.uri("DIR/U.ty");
    let edited = |version: i64| {
        let name = format!("v{version}");
        (
            wrong(&name),
            format!("DIR/U.ty@{version}: {}", undeclared(&name)),
        )
    };
    for version in [1, 2] {
        let (text, found) = edited(version);
        if version == 1 {
            client.open(&doc, version, &text);
        } else {
            client.change(&doc, version, &text);
        }
        if same {
            client.expect(&base, &[&found]);
        } else {
            client.expect(&base, &[&found, &on_disk]);
        }
    }
    client.close(&doc);
    client.expect(&base, &[&on_disk]);
    client.stop();
}

// --- old texts ---

fn a_late_change_changes_nothing(compiler: &Compiler) {
    let mut client = Client::start(compiler, &[], &[]);
    let doc = "untitled:a";
    let last = "fn  main() {}\n";
    client.open(doc, 1, "fn main() { one; }\n");
    client.expect(
        "",
        &["untitled:a@1: 0:12 cannot find value `one` in this scope"],
    );
    client.change(doc, 3, last);
    client.expect("", &[]);
    for version in [2, 3] {
        client.change(doc, version, "fn main() { two; }\n");
    }
    client.expect("", &[]);
    assert_eq!(client.published[doc].version, Some(3));
    assert_eq!(
        formatted(&mut client, doc, last),
        ("fn main() {}\n".to_owned(), 1)
    );
    client.wait_for_log("ignored: untitled:#1: a change to a version that is not newer");

    // Neither does one whose version is none. One that has no version is taken, but
    // the last number still counts.
    let named = |version: &str, text: &str| {
        format!(
            r#"{{"textDocument":{{"uri":"{doc}"{version}}},"contentChanges":[{{"text":"{text}"}}]}}"#
        )
    };
    for version in [r#""4""#, "4.5", "[4]", "true"] {
        let params = named(&format!(r#","version":{version}"#), "fn main() { odd; }");
        client.notify("textDocument/didChange", &params);
    }
    client.change(doc, 2, "fn main() { two; }\n");
    client.expect("", &[]);
    client.wait_for_log("ignored: untitled:: its version is not an integer");
    for (version, name) in [("", "none"), (r#","version":null"#, "null")] {
        let text = format!("fn  main() {{ {name}; }}");
        client.notify("textDocument/didChange", &named(version, &text));
        client.change(doc, 3, "fn main() { three; }\n");
        let found = format!("untitled:a: 0:13 cannot find value `{name}` in this scope");
        client.expect("", &[&found]);
    }
    client.change(doc, 4, "fn main() { four; }\n");
    client.expect(
        "",
        &["untitled:a@4: 0:12 cannot find value `four` in this scope"],
    );

    // Another document by the same name starts over.
    client.close(doc);
    client.open(doc, 1, "fn main() { again; }\n");
    client.expect(
        "",
        &["untitled:a@1: 0:12 cannot find value `again` in this scope"],
    );
    client.stop();
}

/// Only one of the two programs is changed, and nobody tells the server about the
/// files on disk.
fn a_module_that_is_gone_is_gone_for_all(compiler: &Compiler) {
    let main = "import u;\n\nfn main() {\n    u.f();\n}\n";
    let files = Files::new(&[("a.ty", main), ("b.ty", main), ("u.ty", &wrong("x"))]);
    let mut client = files.start(compiler, &["a.ty", "b.ty"]);
    let a = files.uri("a.ty");
    client.open(&a, 1, main);
    client.expect(&files.base(), &[&format!("u.ty: {}", undeclared("x"))]);
    fs::remove_file(files.root.join("u.ty")).expect("remove a file");
    client.change(&a, 2, &format!("{main}\n"));
    client.expect(
        &files.base(),
        &[
            "a.ty@2: 0:7 cannot find module `u`",
            "b.ty: 0:7 cannot find module `u`",
        ],
    );
    client.stop();
}

/// The same for a link, though the file that it led to is still there.
fn a_link_that_leads_elsewhere_does_so_for_all(compiler: &Compiler) {
    let main = "import u;\n\nfn main() {\n    u.f();\n}\n";
    let files = Files::new(&[
        ("a.ty", main),
        ("b.ty", main),
        ("old.ty", &wrong("old")),
        ("new.ty", &wrong("new")),
    ]);
    let link = files.root.join("u.ty");
    let relink = |target: &str| {
        // There is none at first.
        let _ = fs::remove_file(&link);
        if !target.is_empty() {
            symlink(target, &link).expect("a link");
        }
    };
    relink("old.ty");
    let mut client = files.start(compiler, &["a.ty", "b.ty"]);
    let a = files.uri("a.ty");
    client.open(&a, 1, main);
    client.expect(&files.base(), &[&format!("old.ty: {}", undeclared("old"))]);
    let new = format!("new.ty: {}", undeclared("new"));
    let missing = |name: &str| format!("{name}: 0:7 cannot find module `u`");
    for (version, target, expected) in [
        (2, "new.ty", vec![new.clone()]),
        (3, "", vec![missing("a.ty@3"), missing("b.ty")]),
        (4, "new.ty", vec![new]),
    ] {
        relink(target);
        let blank = "\n".repeat(usize::try_from(version).expect("a small number"));
        client.change(&a, version, &format!("{main}{blank}"));
        let expected: Vec<&str> = expected.iter().map(String::as_str).collect();
        client.expect(&files.base(), &expected);
    }
    client.stop();
}

/// The first one to see it is an open file that a program has just let go of,
/// so that it has never been checked for itself.
fn a_module_that_has_come_is_there_for_all(compiler: &Compiler) {
    let main = |name: &str| format!("import {name};\n\nfn main() {{\n    {name}.f();\n}}\n");
    let between = "import u;\n\npub fn f() {\n    u.f();\n}\n";
    let files = Files::new(&[
        ("a.ty", &main("f")),
        ("b.ty", &main("u")),
        ("f.ty", between),
    ]);
    let mut client = files.start(compiler, &["a.ty", "b.ty"]);
    let missing = |name: &str| format!("{name}: 0:7 cannot find module `u`");
    client.expect(&files.base(), &[&missing("b.ty"), &missing("f.ty")]);
    client.open(&files.uri("a.ty"), 1, &main("f"));
    client.open(&files.uri("f.ty"), 1, between);
    client.expect(&files.base(), &[&missing("b.ty"), &missing("f.ty@1")]);

    files.write("u.ty", "pub fn f() {}\n");
    client.change(&files.uri("a.ty"), 2, "fn main() {}\n");
    client.expect(&files.base(), &[]);
    client.stop();
}

/// One program calls it by a link, which leads nowhere for a while. Only the
/// other one is ever changed when the file goes and when it comes.
fn a_file_with_two_names_is_gone_and_back_for_both(compiler: &Compiler) {
    let main = |name: &str| format!("import {name};\n\nfn main() {{\n    {name}.f();\n}}\n");
    let (empty, module) = ("fn main() {}\n", "pub fn f() {}\n");
    let files = Files::new(&[("a.ty", empty), ("b.ty", &main("v")), ("u.ty", module)]);
    symlink("u.ty", files.root.join("v.ty")).expect("a link");
    let mut client = files.start(compiler, &["a.ty", "b.ty"]);
    let (a, b) = (files.uri("a.ty"), files.uri("b.ty"));
    client.open(&a, 1, empty);
    client.open(&b, 1, &main("v"));
    client.expect(&files.base(), &[]);

    fs::remove_file(files.root.join("u.ty")).expect("remove the file");
    client.change(&a, 2, &main("u"));
    let missing = "a.ty@2: 0:7 cannot find module `u`";
    let broken = |version: i64| {
        format!("b.ty@{version}: 0:7 cannot read module `v`: it is a broken symbolic link")
    };
    client.expect(&files.base(), &[missing, &broken(1)]);
    client.change(&b, 2, &format!("{}\n", main("v")));
    client.expect(&files.base(), &[missing, &broken(2)]);

    files.write("u.ty", module);
    client.change(&a, 3, &format!("{}\n", main("u")));
    client.expect(&files.base(), &[]);
    client.stop();
}

/// Two others are changed all the time, so there never is a moment without
/// anything left to check.
fn a_module_that_is_gone_is_so_while_somebody_types(compiler: &Compiler) {
    let main = "import u;\n\nfn main() {\n    u.f();\n}\n";
    let empty = "fn main() {}\n";
    let files = Files::new(&[
        ("a.ty", main),
        ("b.ty", main),
        ("c.ty", empty),
        ("d.ty", empty),
        ("u.ty", "pub fn f() {}\n"),
    ]);
    let mut client = files.start(compiler, &["a.ty", "b.ty", "c.ty", "d.ty"]);
    for (name, text) in [("a.ty", main), ("c.ty", empty), ("d.ty", empty)] {
        client.open(&files.uri(name), 1, text);
    }
    client.expect(&files.base(), &[]);

    fs::remove_file(files.root.join("u.ty")).expect("remove the module");
    client.change(&files.uri("a.ty"), 2, main);
    let deadline = Instant::now() + LIMIT;
    let mut version = 1;
    while !client.is_told(&files.base(), "b.ty: 0:7 cannot find module `u`") {
        assert!(Instant::now() < deadline, "the log is {}", client.log());
        version += 1;
        for name in ["c.ty", "d.ty"] {
            client.change(&files.uri(name), version, empty);
            // Each of them a third less than it would have to be left alone for.
            let pause = Instant::now() + Duration::from_millis(50);
            while client.next(pause).is_some() {}
        }
    }
    client.stop();
}

/// For a client that does not show places in other files next to a diagnostic,
/// they are a part of its text. Two programs find the same thing, one of them
/// after a line was put before the place in the other file.
fn places_in_other_files_are_never_old_ones(compiler: &Compiler) {
    let main = "import u;\n\nfn main() {}\n";
    let files = Files::new(&[
        ("a.ty", main),
        ("b.ty", main),
        ("u.ty", "import v.f;\n"),
        ("v.ty", "fn f() {}\n"),
    ]);
    let options = Options {
        debug: true,
        ..Options::default()
    };
    let mut client = Client::spawn(compiler, &options);
    let params = format!(
        r#"{{"capabilities":{{}},"rootUri":"{}","initializationOptions":{{"entries":["a.ty","b.ty"]}}}}"#,
        uri(&files.root)
    );
    client.ask("initialize", &params);
    client.notify("initialized", "{}");
    let private = "u.ty: 0:7 function `f` is private to module `v`";
    client.expect(&files.base(), &[private]);

    let v = files.uri("v.ty");
    client.open(&v, 1, "fn f() {}\n");
    for version in 2..6 {
        let lines = "\n".repeat(usize::try_from(version).expect("a small number"));
        client.change(&v, version, &format!("{lines}fn f() {{}}\n"));
        client.expect(&files.base(), &[private]);
    }
    let sent = ever_told(&client, &files.uri("u.ty"));
    for items in &sent {
        assert_eq!(items.len(), 1, "one thing, twice: {sent:?}");
    }
    let last = sent.last().expect("a message")[0].get("message").str();
    assert!(last.contains("v.ty:6:"), "{last}");
    assert!(sent[0][0].get("message").str().contains("v.ty:1:"));
    client.stop();
}

// --- another kind of pipe ---

fn a_session_works_on_a_terminal(compiler: &Compiler) {
    let (outer, inner) = open_terminal();
    let mut client = Client::spawn_on_terminal(compiler, outer, inner);
    let answer = client.initialize(&[], &[]);
    assert_eq!(answer.at("result.serverInfo.name").str(), "typhoon");
    // More than a terminal keeps for its reader, in both directions.
    let long = "# 中\n".repeat(4096);
    let text = format!("{long}fn  main() {{\n    wrong;\n}}\n");
    client.open("untitled:a", 1, &text);
    client.expect(
        "",
        &["untitled:a@1: 4097:4 cannot find value `wrong` in this scope"],
    );
    let right = text.replace("fn  ", "fn ");
    assert_eq!(formatted(&mut client, "untitled:a", &text), (right, 1));
    client.change("untitled:a", 2, "fn main() {}\n");
    client.expect("", &[]);
    client.stop();
}

// --- all that there is ---

fn only_so_many_diagnostics_are_sent(compiler: &Compiler) {
    let files = Files::new(&[]);
    let mut client = files.start(compiler, &[]);
    let doc = files.uri("a.ty");
    for (version, count) in [(1, 200), (2, 201), (3, 250)] {
        let lines: String = (0..count).map(|i| format!("    x{i};\n")).collect();
        let text = format!("fn main() {{\n{lines}}}\n");
        files.write("a.ty", &text);
        let found = checked(compiler, &files.root, "a.ty");
        assert_eq!(found.len(), count);
        client.change(&doc, version, &text);
        let sent = &client.wait_for_version(&doc, version).items;
        assert_eq!(sent.len(), 200, "of {count}");
        let kept = if count == 200 { 200 } else { 199 };
        for (item, (row, column, message)) in sent.iter().zip(&found).take(kept) {
            assert_eq!(*item, format!("{}:{} {message}", row - 1, column - 1));
        }
        if count > kept {
            let rest = format!(
                "200:4 {} more diagnostics in this file are not shown",
                count - kept
            );
            assert_eq!(sent[kept], rest);
        }
    }
    client.stop();
}

/// Prints everything that a check of each file finds, before any of it is put
/// together or left out: the file, the line, the column, and the first line of
/// the message.
const ITEMS: &str = r#"import std.env;
import std.fs;

import lsp.analysis;
import lsp.documents.Documents;
import lsp.positions.PlaceIndex;
import lsp.project.Project;
import lsp.work.Root;
import lsp.work.RootKind;
import lsp.work.Work;
import stdsrc.mod.StdSources;

fn main() {
    let docs = Documents.new([]);
    let std_sources = StdSources.production();
    for path in env.args() {
        let root = Root.new(RootKind.Entry, path, "/", path);
        let outcome = analysis.check_root(root, docs, Project(entries=[]), Work.new(), std_sources);
        for id in outcome.files {
            let index = PlaceIndex.new(fs.read_text(id).expect("the file").encode());
            for item in outcome.files[id].items {
                let (line, column) = index.place(item.start);
                let first = item.message.split("\n")[0];
                print(f"{id}\t{line}\t{column}\t{first}");
            }
        }
    }
}
"#;

/// For every case in one file, the items of a check are those of the command
/// line, one for one. The server is not asked here: it leaves out what is there
/// twice.
fn a_check_finds_what_the_command_line_shows(compiler: &Compiler) {
    let dir = Scratch::new("lsp-items");
    for entry in fs::read_dir(repo_root().join("compiler")).expect("the compiler") {
        let entry = entry.expect("a directory");
        if entry.file_type().expect("its kind").is_dir() {
            symlink(entry.path(), dir.join(&entry.file_name().to_string_lossy())).expect("a link");
        }
    }
    let (source, program) = (dir.join("items.ty"), dir.join("items"));
    fs::write(&source, ITEMS).expect("write the program");
    compiler
        .build(&source, &program, &["-O0"])
        .unwrap_or_else(|err| panic!("it did not compile:\n{err}"));

    let cases = single_files(compiler);
    let root = fs::canonicalize(repo_root().join("tests/fail")).expect("canonicalize");
    let mut cmd = std::process::Command::new(&program);
    cmd.args(cases.iter().map(|(name, _)| root.join(name)));
    let (code, out, err) = run_text(&mut cmd, 4 * LIMIT);
    assert_eq!((code, err.as_str()), (0, ""));
    let mut found: Vec<(&Path, usize, usize, &str)> = Vec::new();
    for line in out.lines() {
        let mut parts = line.splitn(4, '\t');
        let mut part = || parts.next().expect("four parts");
        let (path, row, column) = (Path::new(part()), part(), part());
        let number = |digits: &str| digits.parse().expect("a number");
        found.push((path, number(row), number(column), part()));
    }
    let mut total = 0;
    for (name, expected) in &cases {
        let path = root.join(name);
        let text = fs::read_to_string(&path).expect("a case");
        let lines = text.lines().count();
        let mut items: Vec<_> = found
            .iter()
            .filter(|item| item.0 == path)
            .map(|&(_, row, column, message)| {
                let at_end = row > 1 && row > lines;
                let (row, column) = if at_end {
                    shown_place(&text, row - 1, 0)
                } else {
                    (row, column)
                };
                (row, column, message.to_owned())
            })
            .collect();
        items.sort_unstable();
        assert_eq!(&items, expected, "{name}");
        total += items.len();
    }
    assert_eq!(total, found.len(), "something is wrong in another file");
}
