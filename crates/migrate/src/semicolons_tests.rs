use super::{Options, Report, run};
use crate::locked::{Entry, Kind, LockedList, fingerprint};
use crate::scratch::Scratch;

/// A scratch repository.
struct Repo(Scratch);

impl Repo {
    fn new(name: &str) -> Repo {
        Repo(Scratch::new(&format!("migrate-{name}")))
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.0.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create a directory");
        }
        std::fs::write(path, text).expect("write a file");
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.0.join(rel)).expect("read a file")
    }

    fn options(&self, check: bool, entries: Vec<Entry>) -> Options {
        Options {
            root: self.0.path().to_path_buf(),
            paths: Vec::new(),
            check,
            locked: LockedList { entries },
        }
    }

    fn run(&self, check: bool, entries: Vec<Entry>) -> Report {
        run(&self.options(check, entries)).expect("the run succeeds")
    }
}

fn entry(path: &str, line: Option<usize>, kind: Kind, source: Option<&str>) -> Entry {
    Entry {
        path: path.to_string(),
        line,
        kind,
        source: source.map(fingerprint),
        anchor: None,
        reason: "test".to_string(),
    }
}

/// The problems of `report` as `(path, line, kind)`.
fn problems(report: &Report) -> Vec<(&str, usize, Kind)> {
    report
        .problems
        .iter()
        .map(|p| (p.path.as_str(), p.line, p.kind))
        .collect()
}

const PROGRAM: &str = "fn main() {\n    let x = 1\n    print(x)\n}\n";
const MIGRATED: &str = "fn main() {\n    let x = 1;\n    print(x);\n}\n";

#[test]
fn every_kind_of_source_is_migrated_once() {
    let repo = Repo::new("kinds");
    repo.write("a.ty", PROGRAM);
    let rust = "fn ok_main(body: &str) {}\nfn t() {\n    ok_main(\"let x = 1\\nprint(x)\");\n    \
                check(r#\"fn main() {\n    f()\n}\"#);\n}\nfn check(src: &str) {}\n";
    repo.write("crates/sema/tests/check.rs", rust);
    repo.write("README.md", "```typhoon\nfn main() {\n    f()\n}\n```\n");
    repo.write("other.md", "```typhoon\nfn main() {\n    f()\n}\n```\n");
    repo.write("target/x.ty", PROGRAM);

    let report = repo.run(false, Vec::new());
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    let edited: Vec<(&str, usize)> = report
        .edited
        .iter()
        .map(|(p, n)| (p.as_str(), *n))
        .collect();
    assert_eq!(
        edited,
        [
            ("README.md", 1),
            ("a.ty", 2),
            ("crates/sema/tests/check.rs", 3)
        ]
    );
    assert_eq!(repo.read("a.ty"), MIGRATED);
    assert_eq!(
        repo.read("crates/sema/tests/check.rs"),
        "fn ok_main(body: &str) {}\nfn t() {\n    ok_main(\"let x = 1;\\nprint(x);\");\n    \
         check(r#\"fn main() {\n    f();\n}\"#);\n}\nfn check(src: &str) {}\n"
    );
    assert_eq!(
        repo.read("README.md"),
        "```typhoon\nfn main() {\n    f();\n}\n```\n"
    );
    // Neither another Markdown file nor `target` is read.
    assert_eq!(repo.read("target/x.ty"), PROGRAM);
    assert!(repo.run(true, Vec::new()).is_clean());
}

#[test]
fn expected_text_and_interpolated_values_are_left_alone() {
    // `crates/parser/tests/modules.rs:58-66`, and a value formatted into a
    // program: a source that is also compared is reported, not changed.
    let repo = Repo::new("data");
    let path = "crates/parser/tests/modules.rs";
    repo.write(
        path,
        r#"fn t() {
    let src = "import geo.shapes as sh\n";
    let m = module(src);
    assert_eq!(&src[span..], "import geo.shapes as sh");
}

fn u() {
    let s = format!("fn main() {{ print(\"{}\") }}", "import foo");
}
"#,
    );
    let report = repo.run(false, Vec::new());
    assert_eq!(
        problems(&report),
        [(path, 2, Kind::Indirect), (path, 8, Kind::FormatTemplate)]
    );
    let text = repo.read(path);
    assert!(
        text.contains(r#"let src = "import geo.shapes as sh\n";"#),
        "{text}"
    );
    assert!(text.contains(r#"assert_eq!(&src[span..], "import geo.shapes as sh");"#));
    assert!(text.contains(r#"}}", "import foo");"#), "{text}");
}

#[test]
fn check_changes_nothing_and_fails_when_an_edit_is_due() {
    let repo = Repo::new("check");
    repo.write("a.ty", PROGRAM);
    let report = repo.run(true, Vec::new());
    assert_eq!(report.edited, [("a.ty".to_string(), 2)]);
    assert!(!report.is_clean());
    assert_eq!(repo.read("a.ty"), PROGRAM);
}

#[test]
fn a_source_that_does_not_parse_must_be_locked() {
    // A module helper's source is reported although it declares nothing.
    let repo = Repo::new("locked");
    let broken = "fn main() {\n    x = \n}\n";
    repo.write("tests/fail/broken.ty", broken);
    let rust = "crates/parser/tests/t.rs";
    repo.write(rust, "fn t() { module_with_diags(\"import a, b\\n\"); }\n");

    let report = repo.run(true, Vec::new());
    assert_eq!(
        problems(&report),
        [
            (rust, 1, Kind::SyntaxError),
            ("tests/fail/broken.ty", 1, Kind::SyntaxError)
        ]
    );
    assert!(!report.is_clean());

    let locked = vec![
        entry("tests/fail/broken.ty", None, Kind::SyntaxError, None),
        entry(rust, Some(1), Kind::SyntaxError, Some("import a, b\n")),
    ];
    let report = repo.run(true, locked.clone());
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(repo.read("tests/fail/broken.ty"), broken);

    // A path given as `./tests` still matches the list.
    let mut opts = repo.options(true, locked);
    opts.paths = vec![repo.0.join("./tests"), repo.0.join("crates")];
    let report = run(&opts).expect("the check succeeds");
    assert!(report.is_clean(), "{report:?}");
}

#[test]
fn an_entry_covers_only_the_source_it_names() {
    let repo = Repo::new("identity");
    let path = "crates/parser/tests/stmts.rs";
    let hand = "fn t() {\n    only(\"r = (id<int>\\n(42));\");\n}\nfn only(body: &str) {}\n";
    repo.write(path, hand);
    let report = repo.run(true, Vec::new());
    assert_eq!(problems(&report), [(path, 2, Kind::Hand)]);
    let locked = vec![entry(
        path,
        Some(2),
        Kind::Hand,
        Some("a generic call's `(` starts a line\n0\nid<int>\n(42)"),
    )];
    assert!(repo.run(true, locked.clone()).is_clean());

    // The same line now holds a program that does not parse: the hand
    // entry does not cover it, and covers nothing any more.
    repo.write(
        path,
        "fn t() {\n    only(\"r = (\");\n}\nfn only(body: &str) {}\n",
    );
    let report = repo.run(true, locked);
    assert_eq!(problems(&report), [(path, 2, Kind::SyntaxError)]);
    assert_eq!(report.problems[0].locked, None);
    assert_eq!(report.stale.len(), 1);
}

#[test]
fn an_entry_that_covers_nothing_is_stale() {
    let repo = Repo::new("stale");
    repo.write("a.ty", MIGRATED);
    repo.write("web/main.js", "const FALLBACK_SOURCE = `fn main() {}`;\n");
    repo.write("notes.txt", "fn main() {}\n");
    let mut embedded = entry("web/main.js", None, Kind::Embedded, None);
    embedded.anchor = Some("const FALLBACK_SOURCE = `fn main() {".to_string());
    let locked = vec![
        entry("a.ty", None, Kind::SyntaxError, None),
        entry("gone.ty", None, Kind::SyntaxError, None),
        embedded,
        entry("notes.txt", Some(1), Kind::Untraced, Some("fn main() {}\n")),
    ];
    let report = repo.run(true, locked.clone());
    let stale: Vec<usize> = report.stale.iter().map(|(i, _)| *i).collect();
    assert_eq!(stale, [0, 1, 3]);

    // The embedded program is gone although the file stays.
    repo.write("web/main.js", "const OTHER = 1;\n");
    let report = repo.run(true, locked);
    let stale: Vec<usize> = report.stale.iter().map(|(i, _)| *i).collect();
    assert_eq!(stale, [0, 1, 2, 3]);
}

#[test]
fn a_hand_entry_still_covers_its_item_after_the_rewrite() {
    // PR 2 runs the rewriter, which ends the item's line with a `;`, or
    // puts one before the item on its line, and then migrates the item by
    // hand.
    let repo = Repo::new("hand-rewrite");
    let src = "fn main() {\n    let r = (id<int>\n(42))\n    \
               if r < 0 { r = 0 } else { s = a <\n        b > (c) }\n    print(r)\n}\n";
    repo.write("a.ty", src);
    let report = repo.run(true, Vec::new());
    assert_eq!(
        problems(&report),
        [("a.ty", 3, Kind::Hand), ("a.ty", 4, Kind::Hand)]
    );
    let locked: Vec<_> = report
        .problems
        .iter()
        .map(|p| {
            let mut hand = entry("a.ty", Some(p.line), Kind::Hand, None);
            hand.source = Some(p.source.clone());
            hand
        })
        .collect();
    repo.run(false, locked.clone());
    assert!(repo.read("a.ty").contains("{ r = 0; }"));
    let report = repo.run(true, locked);
    assert!(report.is_clean(), "{report:?}");
}

#[test]
fn a_hand_entry_names_the_construct_not_only_its_line() {
    // `tests/run/brace_syntax.ty` calls its `clamp_zero` instead of the
    // generic `id<int>`, and the next line is still `(42))`.
    let repo = Repo::new("hand-construct");
    let src = "fn clamp_zero(x: int) -> int {\n    if x < 0 { return 0 }\n    return x\n}\n\n\
               fn main() {\n    let call_res = (id<int>\n(42))\n    print(call_res)\n}\n";
    repo.write("a.ty", src);
    let report = repo.run(true, Vec::new());
    assert_eq!(problems(&report), [("a.ty", 8, Kind::Hand)]);
    let mut hand = entry("a.ty", Some(8), Kind::Hand, None);
    hand.source = Some(report.problems[0].source.clone());
    let report = repo.run(true, vec![hand.clone()]);
    assert_eq!(report.problems[0].locked, Some(0));
    assert!(report.stale.is_empty());

    repo.write("a.ty", &src.replace("id<int>", "clamp_zero"));
    let report = repo.run(true, vec![hand]);
    let found: Vec<(usize, &str, Option<usize>)> = report
        .problems
        .iter()
        .map(|p| (p.line, p.what.as_str(), p.locked))
        .collect();
    assert_eq!(found, [(8, "a call's `(` starts a line", None)]);
    assert_eq!(report.stale.len(), 1);
}

#[test]
fn each_entry_covers_one_source_so_a_repeated_one_needs_as_many() {
    let repo = Repo::new("repeated");
    let path = "crates/parser/tests/x.rs";
    let call = "module_with_diags(\"import a, b\\n\");";
    repo.write(path, &format!("fn t() {{\n    {call} {call}\n}}\n"));
    let report = repo.run(true, Vec::new());
    let found = [(path, 2, Kind::SyntaxError), (path, 2, Kind::SyntaxError)];
    assert_eq!(problems(&report), found);
    let mut one = entry(path, Some(2), Kind::SyntaxError, None);
    one.source = Some(report.problems[0].source.clone());

    let report = repo.run(true, vec![one.clone()]);
    let locked: Vec<Option<usize>> = report.problems.iter().map(|p| p.locked).collect();
    assert_eq!(locked, [Some(0), None]);
    assert!(report.stale.is_empty());
    assert!(repo.run(true, vec![one.clone(), one.clone()]).is_clean());
    // A third entry for the same source covers nothing.
    let report = repo.run(true, vec![one.clone(), one.clone(), one]);
    let stale: Vec<usize> = report.stale.iter().map(|(i, _)| *i).collect();
    assert_eq!(stale, [2]);
}

#[test]
fn a_hand_item_is_reported_with_its_line() {
    let repo = Repo::new("hand");
    repo.write(
        "a.ty",
        "fn main() {\n    let r = (id<int>\n(42))\n    print(r)\n}\n",
    );
    let report = repo.run(false, Vec::new());
    let found: Vec<(usize, &str, Kind)> = report
        .problems
        .iter()
        .map(|p| (p.line, p.what.as_str(), p.kind))
        .collect();
    assert_eq!(
        found,
        [(3, "a generic call's `(` starts a line", Kind::Hand)]
    );
}

#[test]
fn a_source_with_a_lone_carriage_return_before_its_semicolon_is_left_alone() {
    let repo = Repo::new("cr");
    let src = "fn main() {\n    return\r;\n}\n";
    repo.write("a.ty", src);
    let report = repo.run(false, Vec::new());
    assert!(report.edited.is_empty(), "{report:?}");
    assert_eq!(repo.read("a.ty"), src);
}

#[test]
fn statements_in_bindings_and_tables_are_reported_not_rewritten() {
    // `crates/parser/tests/stmts.rs:47-52, 296-319, 437-452`.
    let repo = Repo::new("tables");
    let path = "crates/parser/tests/stmts.rs";
    repo.write(
        path,
        r#"fn a() {
    for (body, expected) in [("p.x = 1.0", "Attribute")] {
        let stmt = only(body);
    }
}

fn b() {
    let body = "let mut x: int = 1\n    x = 2";
    let dump = stmts_dump(body);
}

fn c() {
    let cases = [("x += 1", BinOp::Add)];
    for (src, op) in cases {
        let stmt = only(src);
    }
}

fn only(body: &str) {}
"#,
    );
    let text = repo.read(path);
    let report = repo.run(false, Vec::new());
    assert!(report.edited.is_empty(), "{:?}", report.edited);
    assert_eq!(
        problems(&report),
        [
            (path, 2, Kind::Indirect),
            (path, 8, Kind::Indirect),
            (path, 13, Kind::Indirect)
        ]
    );
    assert_eq!(repo.read(path), text);
}

#[test]
fn a_file_name_or_a_directory_beside_a_program_is_no_piece_of_it() {
    // `crates/sema/tests/modules.rs:51-55`: a file table passed to a helper
    // that takes one source; `crates/cli/tests/memory_limit.rs:187-189`: a
    // scratch directory passed beside a `.ty` file name.
    let repo = Repo::new("paths");
    let path = "crates/sema/tests/modules.rs";
    repo.write(
        path,
        r#"fn t() {
    ok(&[(
        "geo/shapes.ty",
        "pub fn f() {\n    g()\n}\n",
    )]);
    let dir = Scratch::new("memory-check");
    write(&dir, "main.ty", "fn main() {\n    f()\n}\n");
}
"#,
    );
    // The local `write` helper is not a known sink: its program is
    // reported, not rewritten.
    let report = repo.run(true, Vec::new());
    assert_eq!(
        problems(&report),
        [(path, 4, Kind::Piece), (path, 7, Kind::Untraced)]
    );
}

/// Runs `--check` on one Rust file at `path` and returns the problems, and
/// whether a rewrite would leave the file as it is.
fn check_one(name: &str, path: &str, text: &str) -> (Vec<(usize, Kind)>, bool) {
    let repo = Repo::new(name);
    repo.write(path, text);
    let report = repo.run(true, Vec::new());
    let found = report.problems.iter().map(|p| (p.line, p.kind)).collect();
    repo.run(false, Vec::new());
    (found, repo.read(path) == text)
}

#[test]
fn a_doc_fence_inside_a_raw_string_is_left_alone() {
    let text = r#"fn t() {
    let expected = r"
/// ```typhoon
/// fn main() { print(1) }
/// ```
";
    assert_eq!(render(), expected);
}
"#;
    let (found, unchanged) = check_one("raw-doc", "crates/cli/src/x.rs", text);
    assert!(found.is_empty(), "{found:?}");
    assert!(unchanged);
}

#[test]
fn a_value_also_put_into_a_program_by_replace_is_reported_not_rewritten() {
    let text = r##"fn t() {
    let s = "x = 1";
    only(s);
    let p = r#"fn main() { print("TAG"); }"#.replace("TAG", s);
    module(&p);
}
fn only(body: &str) {}
"##;
    let (found, unchanged) = check_one("replace", "crates/parser/tests/stmts.rs", text);
    assert!(found.contains(&(2, Kind::Indirect)), "{found:?}");
    assert!(unchanged);
}

#[test]
fn each_binding_of_a_name_declared_again_is_reported() {
    let text = "fn t() {\n    let s = \"x = 1\";\n    assert_eq!(s, \"x = 1\");\n    \
                let s = \"f()\";\n    only(s);\n}\nfn only(body: &str) {}\n";
    let path = "crates/parser/tests/stmts.rs";
    let (found, unchanged) = check_one("shadow", path, text);
    assert_eq!(found, [(2, Kind::Indirect), (4, Kind::Indirect)]);
    assert!(unchanged);
    // A single word, the one before as well.
    let words = "fn t() {\n    let body = \"return\";\n    only(body);\n    \
                 let body = \"return;\";\n    only(body);\n}\nfn only(body: &str) {}\n";
    let (found, unchanged) = check_one("shadow-word", path, words);
    assert_eq!(found, [(2, Kind::Indirect), (4, Kind::Indirect)]);
    assert!(unchanged);
}

#[test]
fn a_bad_input_bound_to_a_name_declared_again_or_in_a_table_is_reported() {
    // `crates/parser/tests/modules.rs:95-105` and
    // `crates/parser/tests/errors.rs:480-500`.
    let modules = r#"fn t() {
    let src = "import a, b\n";
    assert_eq!(only_message(src), "an `import` declaration takes one path");
    assert_eq!(first_help(src), ["write one `import` per line"]);
    let src = "import geo.*\n";
    assert_eq!(only_message(src), "wildcard imports are not supported");
}
fn only_message(src: &str) -> String {}
fn first_help(src: &str) -> Vec<String> {}
"#;
    let (found, unchanged) = check_one("bad-shadow", "crates/parser/tests/modules.rs", modules);
    assert_eq!(found, [(2, Kind::SyntaxError), (5, Kind::SyntaxError)]);
    assert!(unchanged);
    let errors = r#"use common::module_with_diags;
fn t() {
    for src in [")))", "fn main(:\n"] {
        let (_, diags) = module_with_diags(src);
        assert!(diags.has_errors(), "{src}");
    }
}
"#;
    let (found, unchanged) = check_one("bad-table", "crates/parser/tests/errors.rs", errors);
    assert_eq!(found, [(3, Kind::SyntaxError), (3, Kind::SyntaxError)]);
    assert!(unchanged);
}

#[test]
fn an_empty_file_in_a_table_needs_no_entry() {
    // `crates/loader/tests/load.rs:305`.
    let text =
        "fn t() {\n    MemoryProvider::with([(\"a.ty\", \"\"), (\"b.ty\", \"import a\")]);\n}\n";
    let (found, unchanged) = check_one("empty", "crates/loader/tests/load.rs", text);
    assert_eq!(found, [(2, Kind::Indirect)]);
    assert!(unchanged);
}

#[test]
fn a_string_appended_to_or_put_in_a_field_is_reported_not_rewritten() {
    let text = r#"fn t() {
    let mut s = String::from("return");
    s += " 1";
    only(&s);
}
fn u() {
    let s = "x = 1";
    only(s);
    let r = Row { label: s };
    assert_eq!(r.label, "x = 1");
}
fn only(body: &str) {}
"#;
    let (found, unchanged) = check_one("append", "crates/parser/tests/stmts.rs", text);
    assert_eq!(found, [(2, Kind::Indirect), (7, Kind::Indirect)]);
    assert!(unchanged);
}

#[test]
fn a_call_through_another_path_or_another_file_operation_is_no_sink() {
    let text = "fn t() {\n    other::only(\"x = 1\");\n    \
                std::fs::rename(\"main.ty\", \"import foo\");\n}\nfn only(body: &str) {}\n";
    let (found, unchanged) = check_one("paths", "crates/parser/tests/stmts.rs", text);
    assert_eq!(found, [(2, Kind::Untraced), (3, Kind::Untraced)]);
    assert!(unchanged);
    // A text file, a `write` of another module, and a shared helper by its
    // bare name with no import: none is rewritten.
    let text = "fn t() {\n    \
                std::fs::write(Path::new(\"main.ty\").with_extension(\"txt\"), \"import foo\");\n    \
                other::fs::write(\"main.ty\", \"import bar\");\n    module(\"import baz\");\n}\n";
    let (found, unchanged) = check_one("files", "crates/parser/tests/stmts.rs", text);
    assert_eq!(
        found,
        [
            (2, Kind::Indirect),
            (3, Kind::Indirect),
            (4, Kind::Indirect)
        ]
    );
    assert!(unchanged);
}

#[test]
fn the_content_of_a_ty_file_must_parse_or_be_locked() {
    let text = "fn t() {\n    std::fs::write(\"main.ty\", \"import a, b\\n\").unwrap();\n}\n";
    let (found, unchanged) = check_one("written", "crates/cli/tests/x.rs", text);
    assert_eq!(found, [(2, Kind::SyntaxError)]);
    assert!(unchanged);
}

#[test]
fn every_element_of_a_table_taken_by_index_is_reported() {
    // The second element is never parsed, and neither is rewritten.
    let text = "fn t() {\n    let cases = [\"f()\", \"x = 1\"];\n    only(cases[0]);\n}\n\
                fn only(body: &str) {}\n";
    let (found, unchanged) = check_one("index", "crates/parser/tests/stmts.rs", text);
    assert_eq!(found, [(2, Kind::Indirect), (2, Kind::Indirect)]);
    assert!(unchanged);
    let path = "crates/parser/tests/modules.rs";
    // A string sliced into a source is a part of it: reported.
    let sliced = "fn t() {\n    let src = \"fn main() {\\n    f()\\n}\\nrest\";\n    \
                  module(&src[..20]);\n}\n";
    let (found, unchanged) = check_one("slice", path, sliced);
    assert_eq!(found, [(2, Kind::Piece)]);
    assert!(unchanged);
}

#[test]
fn a_word_used_as_statements_and_in_a_template_is_reported() {
    let text = "fn t() {\n    let body = \"return\";\n    only(body);\n    \
                module(&format!(\"fn f() {{ {body} }}\"));\n}\nfn only(body: &str) {}\n";
    let (found, unchanged) = check_one("word", "crates/parser/tests/stmts.rs", text);
    assert_eq!(found, [(2, Kind::Indirect), (4, Kind::FormatTemplate)]);
    assert!(unchanged);
}

#[test]
fn a_hand_item_in_a_program_written_to_a_path_in_a_variable_is_reported() {
    let text = "fn t() {\n    let p = dir.join(\"main.ty\");\n    \
                std::fs::write(&p, \"fn main() { print((id<int>\\n(42))); }\").unwrap();\n}\n";
    let (found, unchanged) = check_one("hand-path", "crates/cli/tests/x.rs", text);
    assert_eq!(found, [(3, Kind::Untraced)]);
    assert!(unchanged);
}

/// `crates/cli/tests/memory_limit.rs:44-53`: templates that build
/// functions, appended to a string a function returns.
const DOUBLING: &str = r#"fn doubling(levels: usize, public: bool) -> String {
    let vis = if public { "pub " } else { "" };
    let mut src = format!("{vis}fn f0<T>(x: T) -> int {{\n    return 0\n}}\n");
    for level in 1..=levels {
        src += &format!(
            "\n{vis}fn f{level}<T>(x: T) -> int {{\n    return f{}((x, x))\n}}\n",
            level - 1
        );
    }
    src
}
"#;

#[test]
fn templates_that_build_functions_are_reported_wherever_they_go() {
    let path = "crates/cli/tests/memory_limit.rs";
    let repo = Repo::new("doubling");
    repo.write(path, DOUBLING);
    let report = repo.run(true, Vec::new());
    let found = [
        (path, 3, Kind::FormatTemplate),
        (path, 5, Kind::FormatTemplate),
    ];
    assert_eq!(problems(&report), found);
    let locked: Vec<Entry> = report
        .problems
        .iter()
        .map(|p| {
            let mut e = entry(path, Some(p.line), p.kind, None);
            e.source = Some(p.source.clone());
            e
        })
        .collect();
    // Changing only the line of the appended template unlocks it.
    repo.write(path, &DOUBLING.replace("((x, x))", "((x, x, x))"));
    let report = repo.run(true, locked);
    let off: Vec<usize> = report
        .problems
        .iter()
        .filter(|p| p.locked.is_none())
        .map(|p| p.line)
        .collect();
    assert_eq!(off, [5]);
    assert_eq!(report.stale.len(), 1);
}

#[test]
fn a_hand_entry_names_the_whole_generic_call_of_a_bare_tuple() {
    // The strict parser reads the generic call `a<b, c>(d)`, the old one
    // the bare tuple `a < b, c > (d)`.
    let repo = Repo::new("hand-tuple");
    let src = "fn main() {\n    let t = a <\n        b, c > (d)\n    print(t)\n}\n";
    repo.write("a.ty", src);
    let report = repo.run(true, Vec::new());
    assert_eq!(problems(&report), [("a.ty", 2, Kind::Hand)]);
    let mut hand = entry("a.ty", Some(2), Kind::Hand, None);
    hand.source = Some(report.problems[0].source.clone());
    assert_eq!(
        repo.run(true, vec![hand.clone()]).problems[0].locked,
        Some(0)
    );

    repo.write("a.ty", &src.replace("c > (d)", "e > (f)"));
    let report = repo.run(true, vec![hand]);
    assert_eq!(problems(&report), [("a.ty", 2, Kind::Hand)]);
    assert_eq!(report.problems[0].locked, None);
    assert_eq!(report.stale.len(), 1);
}

/// `crates/sema/tests/match_heap.rs:176-183`: an inner template in a
/// closure builds the arms of an outer one.
const INNER_TEMPLATE: &str = r#"fn t() {
    let arms = join(30_000, "\n", |i| {
        format!("        ({i}, _) => {{ let t = 0 }}")
    });
    let src = format!(
        "fn f(p: tuple<int, int>) {{\n    match p {{\n{arms}\n        _ => {{}}\n    }}\n}}\n"
    );
    let (messages, _) = check(&src);
}
fn check(src: &str) {}
"#;

#[test]
fn templates_that_build_statements_in_closures_are_reported() {
    let path = "crates/sema/tests/match_heap.rs";
    let (found, unchanged) = check_one("closure", path, INNER_TEMPLATE);
    assert_eq!(
        found,
        [(3, Kind::FormatTemplate), (5, Kind::FormatTemplate)]
    );
    assert!(unchanged);
    // `crates/sema/tests/traits.rs:190-197`: a template put into a program
    // by `replace`.
    let replaced = "fn u(ok_src: &str, call: &str) {\n    let src = ok_src.replace(\n        \
                    \"    print(o(1, 2)\",\n        &format!(\"    print({call})\\n    print(o(1, 2)\"),\n    \
                    );\n    rejects(&src, &[]);\n}\nfn rejects(src: &str, wanted: &[&str]) {}\n";
    let (found, _) = check_one("replace-template", "crates/sema/tests/traits.rs", replaced);
    assert_eq!(found, [(4, Kind::FormatTemplate)]);
}

#[test]
fn changing_only_an_inner_template_unlocks_it() {
    let path = "crates/sema/tests/match_heap.rs";
    let repo = Repo::new("inner-lock");
    repo.write(path, INNER_TEMPLATE);
    let report = repo.run(true, Vec::new());
    let locked: Vec<Entry> = report
        .problems
        .iter()
        .map(|p| {
            let mut e = entry(path, Some(p.line), p.kind, None);
            e.source = Some(p.source.clone());
            e
        })
        .collect();
    assert_eq!(locked.len(), 2);
    assert!(
        repo.run(true, locked.clone())
            .problems
            .iter()
            .all(|p| p.locked.is_some())
    );
    repo.write(path, &INNER_TEMPLATE.replace("let t = 0", "let t = 1"));
    let report = repo.run(true, locked);
    let off: Vec<usize> = report
        .problems
        .iter()
        .filter(|p| p.locked.is_none())
        .map(|p| p.line)
        .collect();
    assert_eq!(off, [3]);
    assert_eq!(report.stale.len(), 1);
}

#[test]
fn a_closure_called_through_its_binding_and_an_assigned_variable_are_followed() {
    // `crates/driver/tests/match_scale.rs:383-401, 523-530`.
    let text = r#"fn t() {
    let source = |count: usize| {
        let rest = "        _ => { return -1 }";
        inside("int", count, &|k| format!("({k}, _)"), rest)
    };
    compiles_to_wasm("arms", &source(15_000));
}
fn u() {
    let mut body = "return 1".to_string();
    for _ in 0..3 {
        body = format!("match t {{\n(x) => {{\n{body}\n}}\n_ => {{ return 0 }}\n}}");
    }
    let source = format!("fn f(t: int) -> int {{\n{body}\n}}\n");
    compiles("nested", &source);
}
fn compiles(name: &str, source: &str) {}
fn compiles_to_wasm(name: &str, source: &str) {}
"#;
    let (found, unchanged) = check_one("closures", "crates/driver/tests/match_scale.rs", text);
    assert_eq!(
        found,
        [
            (3, Kind::Piece),
            (4, Kind::FormatTemplate),
            (9, Kind::Piece),
            (11, Kind::FormatTemplate),
            (13, Kind::FormatTemplate),
        ]
    );
    assert!(unchanged);
}
