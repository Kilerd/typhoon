use std::path::{Path, PathBuf};

use super::{Options, run};
use crate::locked::{Entry, Kind, LockedList};

/// A scratch repository, removed when dropped.
struct Repo(PathBuf);

impl Repo {
    fn new(name: &str) -> Repo {
        let dir =
            std::env::temp_dir().join(format!("typhoon-migrate-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the scratch repository");
        Repo(dir)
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
            root: self.0.clone(),
            paths: Vec::new(),
            check,
            locked: LockedList { entries },
        }
    }
}

impl Drop for Repo {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn entry(path: &str, line: Option<usize>, kind: Kind) -> Entry {
    Entry {
        path: path.to_string(),
        line,
        kind,
        reason: "test".to_string(),
    }
}

const PROGRAM: &str = "fn main() {\n    let x = 1\n    print(x)\n}\n";
const MIGRATED: &str = "fn main() {\n    let x = 1;\n    print(x);\n}\n";

#[test]
fn every_kind_of_source_is_migrated_once() {
    let repo = Repo::new("kinds");
    repo.write("a.ty", PROGRAM);
    repo.write(
        "src/t.rs",
        "fn t() {\n    ok_main(\"let x = 1\\nprint(x)\");\n    check(r#\"fn main() {\n    f()\n}\"#);\n}\n",
    );
    repo.write("README.md", "```typhoon\nfn main() {\n    f()\n}\n```\n");
    repo.write("other.md", "```typhoon\nfn main() {\n    f()\n}\n```\n");
    repo.write("target/x.ty", PROGRAM);

    let report = run(&repo.options(false, Vec::new())).expect("the run succeeds");
    assert!(report.problems.is_empty(), "{:?}", report.problems);
    let edited: Vec<(&str, usize)> = report
        .edited
        .iter()
        .map(|(p, n)| (p.as_str(), *n))
        .collect();
    assert_eq!(edited, [("README.md", 1), ("a.ty", 2), ("src/t.rs", 3)]);
    assert_eq!(repo.read("a.ty"), MIGRATED);
    assert_eq!(
        repo.read("src/t.rs"),
        "fn t() {\n    ok_main(\"let x = 1;\\nprint(x);\");\n    check(r#\"fn main() {\n    f();\n}\"#);\n}\n"
    );
    assert_eq!(
        repo.read("README.md"),
        "```typhoon\nfn main() {\n    f();\n}\n```\n"
    );
    // Neither another Markdown file nor `target` is read.
    assert_eq!(repo.read("target/x.ty"), PROGRAM);

    let again = run(&repo.options(true, Vec::new())).expect("the check succeeds");
    assert!(again.is_clean(), "{again:?}");
}

#[test]
fn check_changes_nothing_and_fails_when_an_edit_is_due() {
    let repo = Repo::new("check");
    repo.write("a.ty", PROGRAM);
    let report = run(&repo.options(true, Vec::new())).expect("the check succeeds");
    assert_eq!(report.edited, [("a.ty".to_string(), 2)]);
    assert!(!report.is_clean());
    assert_eq!(repo.read("a.ty"), PROGRAM);
}

#[test]
fn a_source_that_does_not_parse_must_be_locked() {
    let repo = Repo::new("locked");
    let broken = "fn main() {\n    x = \n}\n";
    repo.write("tests/fail/broken.ty", broken);
    repo.write(
        "src/t.rs",
        "fn t() { has_error(\"fn a() {} fn b() {}\", \"x\"); }\n",
    );

    let report = run(&repo.options(true, Vec::new())).expect("the check succeeds");
    let lines: Vec<(&str, usize)> = report
        .problems
        .iter()
        .map(|p| (p.path.as_str(), p.line))
        .collect();
    assert_eq!(lines, [("src/t.rs", 1), ("tests/fail/broken.ty", 1)]);
    assert!(!report.is_clean());

    let locked = vec![
        entry("tests/fail/broken.ty", None, Kind::SyntaxError),
        entry("src/t.rs", Some(1), Kind::SyntaxError),
    ];
    let report = run(&repo.options(true, locked.clone())).expect("the check succeeds");
    assert!(report.is_clean(), "{report:?}");
    assert_eq!(repo.read("tests/fail/broken.ty"), broken);

    // A path given as `./tests` still matches the list.
    let mut opts = repo.options(true, locked);
    opts.paths = vec![repo.0.join("./tests"), repo.0.join("src")];
    let report = run(&opts).expect("the check succeeds");
    assert!(report.is_clean(), "{report:?}");
}

#[test]
fn an_entry_that_covers_nothing_is_stale() {
    let repo = Repo::new("stale");
    repo.write("a.ty", MIGRATED);
    let locked = vec![
        entry("a.ty", None, Kind::SyntaxError),
        entry("gone.ty", None, Kind::SyntaxError),
        entry("web/main.js", None, Kind::Embedded),
    ];
    repo.write("web/main.js", "const fallback = `fn main() {}`;\n");
    let report = run(&repo.options(true, locked)).expect("the check succeeds");
    let stale: Vec<usize> = report.stale.iter().map(|(i, _)| *i).collect();
    assert_eq!(stale, [0, 1]);
}

#[test]
fn a_hand_item_is_reported_with_its_line() {
    let repo = Repo::new("hand");
    repo.write(
        "a.ty",
        "fn main() {\n    let r = (id<int>\n(42))\n    print(r)\n}\n",
    );
    let report = run(&repo.options(false, Vec::new())).expect("the run succeeds");
    let found: Vec<(usize, &str)> = report
        .problems
        .iter()
        .map(|p| (p.line, p.what.as_str()))
        .collect();
    assert_eq!(found, [(3, "a generic call's `(` starts a line")]);
    assert!(Path::new(&repo.0.join("a.ty")).is_file());
}
