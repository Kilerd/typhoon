//! Checks that the manifest check finds what is wrong with a golden file or its
//! place, and nothing in one that is well formed.

use libtest_mimic::{Failed, Trial};

use super::case::{Case, Kind};
use super::case_tests::write_files;
use super::layout::stdin_file_problem;
use super::scratch::Scratch;
use super::{check, manifest};

/// A file that is well formed in `tests/run`.
const RUN: &str = "# milestone: M1\n# expect: 1\n";

/// A file that is well formed in `tests/fail`.
const FAIL: &str = "# milestone: M1\n# error: no\n";

/// The problem of a `util.ty` in the case `c` that nothing imports.
const UNREACHED: &str = "run/c: util.ty is not reached from main.ty";

/// The problem of the case `one`, a file on its own, that does import one.
const NOT_STD: &str = "run/one: a single-file case cannot import non-`std` modules";

/// Registers the checks of the manifest check.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("layout/places", places_check),
        check("layout/modules", modules_check),
        check("layout/wrong_imports", wrong_imports_check),
        check("layout/run_directives", run_directives_check),
        check("layout/fail_directives", fail_directives_check),
        check("layout/stdin_file", stdin_file_check),
        #[cfg(unix)]
        check("layout/symlinks", symlinks_check),
    ]
}

/// Fails unless the only problems of `files` in `suite` are `expected`, each
/// given by a part of its text. The other two suites are missing.
fn expect_problems(suite: &str, files: &[(&str, &str)], expected: &[&str]) -> Result<(), Failed> {
    let mut found = manifest::problems_of("golden-layout", suite, files)?;
    found.retain(|problem| !problem.ends_with("does not exist"));
    let same =
        found.len() == expected.len() && found.iter().zip(expected).all(|(f, e)| f.contains(e));
    if !same {
        return Err(Failed::from(format!(
            "{files:?} in {suite}: expected {expected:?}, found {found:#?}"
        )));
    }
    Ok(())
}

/// A repository without cases, and files that would be no case or share a name.
fn places_check() -> Result<(), Failed> {
    let found = manifest::problems_of("golden-layout", "tests/run", &[("notes.md", "")])?;
    let ends = [
        "tests/run contains no .ty files",
        "examples does not exist",
        "tests/fail does not exist",
    ];
    if found.len() != 3 || !found.iter().zip(ends).all(|(f, end)| f.ends_with(end)) {
        return Err(Failed::from(format!("an empty suite gave {found:?}")));
    }

    let good = ("good.ty", RUN);
    expect_problems("tests/run", &[good, ("dir/main.ty", RUN)], &[])?;
    expect_problems("examples", &[good], &[])?;
    expect_problems("tests/fail", &[("bad.ty", FAIL)], &[])?;
    expect_problems(
        "tests/run",
        &[good, ("dir/mian.ty", RUN)],
        &["run/dir: the directory has no main.ty"],
    )?;
    expect_problems(
        "tests/run",
        &[("dir/main.ty", RUN), ("dir.ty", RUN)],
        &["run/dir: `dir.ty` beside the directory case `dir/`"],
    )?;
    // `a/` and `a.b.ty` are the cases `a` and `a.b`.
    expect_problems("tests/run", &[("a/main.ty", RUN), ("a.b.ty", RUN)], &[])?;
    expect_problems("tests/run", &[("a.b/main.ty", RUN), ("a.ty", RUN)], &[])
}

/// What `main.ty` imports, itself or through its modules, and nothing else, is
/// part of the case; only `main.ty` has directives.
fn modules_check() -> Result<(), Failed> {
    let main = |imports: &str| format!("{RUN}{imports}fn main() {{}}\n");
    let chain = main("import geo.shapes.Circle;\nimport util as u;\nimport std.io;\n");
    let modules = [
        ("geo/shapes.ty", "import geo.base;\n"),
        ("geo/base.ty", "import main;\nimport util.helper;\n"),
        ("util.ty", ""),
        ("notes.md", "# expect: 1\n"),
    ];
    let with = |main: &str, more: &[(&str, &str)], expected: &[&str]| {
        let mut files = vec![("c/main.ty", main.to_string())];
        let named = more.iter().map(|(name, text)| (format!("c/{name}"), *text));
        let named: Vec<(String, &str)> = named.collect();
        files.extend(named.iter().map(|(n, text)| (n.as_str(), text.to_string())));
        let files: Vec<(&str, &str)> = files.iter().map(|(n, t)| (*n, t.as_str())).collect();
        expect_problems("tests/run", &files, expected)
    };
    with(&chain, &modules, &[])?;
    // The file `util/helper.ty` takes the place of the item `helper` of `util`.
    with(
        &main("import util.helper;\n"),
        &[("util.ty", ""), ("util/helper.ty", "")],
        &[UNREACHED],
    )?;
    with(
        &main("import Util;\n# import util;\n"),
        &[("util.ty", ""), ("std.ty", "")],
        &[
            "run/c: std.ty is not reached",
            "run/c: util.ty is not reached",
        ],
    )?;
    with(
        &main("import util;\n"),
        &[("util.ty", "# expect: 1\n")],
        &["run/c: util.ty has golden directives"],
    )?;
    with(
        &main("import util;\n"),
        &[("util.ty", "# errors: many\n")],
        &["run/c: util.ty has golden directives"],
    )?;
    Ok(())
}

/// An `import` with an error in or before it counts as much as it does for the
/// compiler: whether a `util.ty` is part of the case then, or that a file on its
/// own cannot have it.
fn wrong_imports_check() -> Result<(), Failed> {
    let in_directory = |imports: &str, expected: &[&str]| {
        let main = format!("{RUN}{imports}fn main() {{}}\n");
        let files = [("c/main.ty", main.as_str()), ("c/util.ty", "")];
        expect_problems("tests/run", &files, expected)
    };
    let alone = |imports: &str, expected: &[&str]| {
        let source = format!("{RUN}{imports}fn main() {{}}\n");
        expect_problems("tests/run", &[("one.ty", &source)], expected)
    };
    for (imports, followed) in [
        ("import util.Equal;\n", true),
        ("import std.io;\nimport util;\n", true),
        ("import util as enum;\n", true),
        ("import util.\n    enum;\n", false),
        ("import\n    enum; import util;\n", true),
        ("import\n    union; import util;\n", true),
        ("from util.shapes\nimport Circle;\n", false),
        ("fn bad(\n    import util;\n) {}\n", false),
        ("fn bad(\n    x: int\n    import util;\n) {}\n", true),
        ("fn bad(x: float = 1.5,\n    import util;\n) {}\n", false),
        ("const A: float = 1.5 +\n    2.0; import util;\n", true),
        ("fn bad<T: A<B>,\n    import util;\n>() {}\n", true),
    ] {
        in_directory(imports, if followed { &[] } else { &[UNREACHED] })?;
        alone(imports, if followed { &[NOT_STD] } else { &[] })?;
    }
    alone("import std.io.File;\n", &[])?;
    // The compiler refuses these paths and reads no `util.ty` for them.
    for path in [
        "util.Eq",
        "util.self",
        "util.Self",
        "util.FloorDiv.div",
        "Neg",
    ] {
        in_directory(&format!("import {path};\n"), &[UNREACHED])?;
    }
    Ok(())
}

/// The rules for a case in `tests/run` or `examples`.
fn run_directives_check() -> Result<(), Failed> {
    for (source, expected) in [
        ("# expect: 1\n", &["has no `# milestone:` line"] as &[&str]),
        ("# milestone: M1\n", &["has no `# expect:` lines"]),
        (
            "# milestone: M1\n# exit: 0\n",
            &["has no `# expect:` lines"],
        ),
        ("# milestone: M1\n# exit: 1\n", &[]),
        ("# milestone: M1\n# stderr: x\n", &[]),
        ("# milestone: M1\n# stderr-exact: x\n", &[]),
        (
            "# milestone: M1\n# stderr: x\n# stderr-exact: x\n",
            &["cannot be combined"],
        ),
        (
            "# milestone: M9\n# expect: 1\n",
            &["has no `# milestone:` line", "unknown milestone `M9`"],
        ),
        (
            "# milestone: M1\n# expect: 1\n# arg:x\n# env: A\n# exit: x\n# wasm: x\n",
            &[
                "needs one space",
                "missing `=`",
                "not a number",
                "not a directive",
            ],
        ),
        (
            "# milestone: M1\n# expect: 1\n# wasm: skip it\n",
            &["reserved for resource limits"],
        ),
        ("# milestone: M1\n# expect: 1\n# wasm: error x\n", &[]),
        // Whether the program suits the directive takes a compiler.
        (
            "# milestone: M1\n# expect: 1\n# wasm: skip memory\nextern c {}\n",
            &[],
        ),
        (
            "# milestone: M1\n# expect: 1\n# stdin-file: a\n# stdin-file: b\n",
            &["may appear only once"],
        ),
        (
            "# milestone: M1\n# expect: 1\n# stdin-file: a\n",
            &["needs a directory case"],
        ),
    ] {
        expect_problems("tests/run", &[("a.ty", source)], expected)?;
        expect_problems("examples", &[("a.ty", source)], expected)?;
    }
    Ok(())
}

/// The rules for a case in `tests/fail`.
fn fail_directives_check() -> Result<(), Failed> {
    let io = "only apply to a running case";
    for (line, expected) in [
        ("# errors: 1", &[] as &[&str]),
        ("# exit: 1", &["declares `# exit:`"]),
        ("# arg: x", &[io]),
        ("# env: A=1", &[io]),
        ("# stdin: x", &[io]),
        ("# stdin-file: x", &[io, "needs a directory case"]),
        ("# stderr-exact: x", &[io]),
        ("# wasm: error x", &["not allowed in `tests/fail`"]),
        ("# wasm: skip memory", &["not allowed in `tests/fail`"]),
    ] {
        let source = format!("{FAIL}{line}\n");
        expect_problems("tests/fail", &[("a.ty", &source)], expected)?;
    }
    let source = "# milestone: M1\n# errors: 1\n";
    expect_problems(
        "tests/fail",
        &[("a.ty", source)],
        &["has no `# error:` lines"],
    )
}

/// Which files `# stdin-file:` may name (RFC-0006 §4.12 #1).
fn stdin_file_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-stdin-file");
    let files = [("c/in.bin", ""), ("c/data/in.bin", ""), ("out.bin", "")];
    write_files(scratch.path(), &files)?;
    let outside = scratch.join("out.bin");
    let outside = outside.to_string_lossy();
    for (file, more, dir, problem) in [
        ("in.bin", "", true, None),
        ("./data/in.bin", "", true, None),
        ("in.bin", "", false, Some("needs a directory case")),
        ("in.bin", "# stdin: x\n", true, Some("cannot be combined")),
        ("", "", true, Some("needs a file name")),
        ("../out.bin", "", true, Some("inside the case directory")),
        (
            "data/../in.bin",
            "",
            true,
            Some("inside the case directory"),
        ),
        (&*outside, "", true, Some("inside the case directory")),
        ("none.bin", "", true, Some("names no file")),
        ("data", "", true, Some("names no file")),
    ] {
        let source = format!("# stdin-file: {file}\n{more}");
        let path = scratch.join("c/main.ty");
        let case = Case::new("run/c".to_string(), path, Kind::Run, dir, &source);
        let found = stdin_file_problem(&case, file);
        let as_wanted = match (&found, problem) {
            (None, None) => case.stdin().is_ok(),
            // The run does not rely on the manifest check.
            (Some(found), Some(problem)) => found.contains(problem) && case.stdin().is_err(),
            _ => false,
        };
        if !as_wanted {
            return Err(Failed::from(format!(
                "{source:?}: expected {problem:?}, found {found:?}"
            )));
        }
    }
    Ok(())
}

/// A case directory has no symbolic links, at any depth; none is followed.
#[cfg(unix)]
fn symlinks_check() -> Result<(), Failed> {
    let scratch = Scratch::new("golden-symlinks");
    let root = scratch.path();
    write_files(
        root,
        &[
            ("tests/run/c/main.ty", &format!("{RUN}import a;\n")),
            ("tests/run/c/a.ty", ""),
            ("tests/run/c/data/x.txt", ""),
        ],
    )?;
    let link =
        |to: &str, at: &str| std::os::unix::fs::symlink(to, root.join("tests/run/c").join(at));
    link("..", "loop")?;
    link("a.ty", "b.ty")?;
    link("/nonexistent", "data/broken")?;
    let mut found = manifest::problems(root);
    found.retain(|problem| !problem.ends_with("does not exist"));
    found.sort();
    let names = ["b.ty", "data/broken", "loop"];
    let expected = names.map(|name| {
        format!("run/c: {name} is a symbolic link, which golden case directories may not contain")
    });
    if found != expected {
        return Err(Failed::from(format!("found {found:#?}")));
    }
    Ok(())
}
