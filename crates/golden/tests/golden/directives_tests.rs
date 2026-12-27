//! Checks of the directive parser.

use libtest_mimic::{Failed, Trial};

use super::directives::{Directives, WasmDirective, parse_directives, wasm_directive_problem};
use super::{check, manifest, milestones};

/// Registers the checks of the directive parser.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("directives", every_directive_check),
        check("directives/malformed", malformed_check),
        check("directives/wasm_skip", wasm_check),
        check(
            "directives/wasm_skip_native_only",
            wasm_skip_native_only_check,
        ),
    ]
}

/// Every directive is read, with its payload verbatim or trimmed as documented.
fn every_directive_check() -> Result<(), Failed> {
    let source = "\
# A comment.
# milestone: M2
# expect: 1
# expect:
# error: mismatched types
# errors:  2
# exit: 101
# stderr: panic: integer division by zero
# arg:  padded \t
# arg:
# env: FOO=bar=baz
# env: EMPTY=
# stdin:   leading and trailing \x20
# stdin:
# stdin-file: input.bin
# stderr-exact: error: IoError(\"read x: not found\")
# wasm: skip memory limit in v1 without GC

fn main() {
    print(1)        # expect: not a directive, this is a trailing comment
}
";
    let texts = |texts: &[&str]| texts.iter().map(ToString::to_string).collect::<Vec<_>>();
    let expected = Directives {
        milestone: Some(milestones::rank("M2")?),
        expect: texts(&["1", ""]),
        errors: texts(&["mismatched types"]),
        error_count: Some(2),
        exit: Some(101),
        stderr: texts(&["panic: integer division by zero"]),
        stderr_exact: texts(&["error: IoError(\"read x: not found\")"]),
        args: texts(&[" padded \t", ""]),
        env: vec![
            ("FOO".to_string(), "bar=baz".to_string()),
            ("EMPTY".to_string(), String::new()),
        ],
        stdin: texts(&["  leading and trailing  ", ""]),
        stdin_files: texts(&["input.bin"]),
        wasm: vec![WasmDirective::Skip(
            "memory limit in v1 without GC".to_string(),
        )],
        malformed: Vec::new(),
    };
    // Neither line ending leaves anything behind in a payload.
    for source in [source.to_string(), source.replace('\n', "\r\n")] {
        let parsed = parse_directives(&source);
        if parsed != expected {
            return Err(Failed::from(format!(
                "expected {expected:#?}\nparsed {parsed:#?}"
            )));
        }
    }
    if expected.exit() != 101 || expected.milestone() != milestones::rank("M2")? {
        return Err(Failed::from("a directive is not what the case runs with"));
    }

    let default = Directives::default();
    if parse_directives("fn main() {}\n") != default {
        return Err(Failed::from("a file without directives must have none"));
    }
    if default.exit() != 0 || default.milestone() != 0 {
        return Err(Failed::from("an absent directive must default to 0"));
    }
    Ok(())
}

/// A line that is not quite a directive is reported, once, and not used.
fn malformed_check() -> Result<(), Failed> {
    for (line, problem) in [
        ("# arg:x", "needs one space"),
        ("  # env:A=1", "needs one space"),
        ("# stdin:x", "needs one space"),
        ("# stdin-file:x", "needs one space"),
        ("# stderr-exact:x", "needs one space"),
        ("# env: NO_EQUALS", "is missing `=`"),
        ("# env: =val", "has an empty variable name"),
        ("# env: A=b\0c", "contains a NUL byte"),
        ("# env: A\0B=1", "contains a NUL byte"),
        ("# milestone: M99", "unknown milestone `M99`"),
        ("# milestone:", "unknown milestone ``"),
        ("# errors: two", "`# errors: two` is not a number"),
        ("# errors: -1", "is not a number"),
        ("# exit: 1.5", "`# exit: 1.5` is not a number"),
        ("# exit:", "is not a number"),
        ("# wasm: skip", "is not a directive"),
        ("# wasm: error", "is not a directive"),
        ("# wasm: yes", "is not a directive"),
        ("# wasm:", "is not a directive"),
        ("# wasm: skipmemory", "is not a directive"),
        ("# wasm: errorfoo", "is not a directive"),
    ] {
        let mut parsed = parse_directives(line);
        let malformed = std::mem::take(&mut parsed.malformed);
        let reported = matches!(malformed.as_slice(), [found] if found.contains(problem));
        if !reported || parsed != Directives::default() {
            return Err(Failed::from(format!(
                "{line:?}: expected only {problem:?}, got {malformed:?} and {parsed:?}"
            )));
        }
    }
    let twice = parse_directives("# env: A=1\n# env: A=2\n");
    if twice.env.len() != 1 || !twice.malformed[0].contains("more than once") {
        return Err(Failed::from(format!("`A` is set twice in {twice:?}")));
    }
    Ok(())
}

/// The two forms of `# wasm:`, at most one per file, and the reasons for
/// `# wasm: skip` (RFC-0006 §4.12 #8, RFC-0007 §4.11 #1).
fn wasm_check() -> Result<(), Failed> {
    let skip = |reason: &str| WasmDirective::Skip(reason.to_string());
    let error = |text: &str| WasmDirective::Error(text.to_string());
    for (source, wasm, problem) in [
        ("", vec![], None),
        (
            "# wasm: skip memory limit\n",
            vec![skip("memory limit")],
            None,
        ),
        (
            "# wasm:  skip \t stack depth \n",
            vec![skip("stack depth")],
            None,
        ),
        (
            "# wasm: error only available on the native target\n",
            vec![error("only available on the native target")],
            None,
        ),
        (
            "# wasm: skip needs a collector\n",
            vec![skip("needs a collector")],
            Some("must begin with `memory` or `stack`"),
        ),
        (
            "# wasm: skip memory limit\n# wasm: error native target\n",
            vec![skip("memory limit"), error("native target")],
            Some("at most one"),
        ),
        (
            "# wasm: error a\n# wasm: error b\n",
            vec![error("a"), error("b")],
            Some("at most one"),
        ),
    ] {
        let parsed = parse_directives(source);
        let found = wasm_directive_problem(&parsed.wasm);
        let as_wanted = match (&found, problem) {
            (None, None) => true,
            (Some(found), Some(problem)) => found.contains(problem),
            _ => false,
        };
        if parsed.wasm != wasm || !parsed.malformed.is_empty() || !as_wanted {
            return Err(Failed::from(format!(
                "{source:?}: expected {wasm:?} and {problem:?}, got {parsed:?} and {found:?}"
            )));
        }
    }
    Ok(())
}

/// A case that calls C cannot use `# wasm: skip`, wherever it declares the C
/// functions, but `# wasm: error`.
fn wasm_skip_native_only_check() -> Result<(), Failed> {
    let native = "extern libc {\n    fn abs(n: c_int) -> c_int;\n}\n";
    let skip = "# wasm: skip memory limit\n";
    let error = "# wasm: error native target\n";
    for (files, native_only) in [
        (vec![("a.ty", [skip, native].concat())], true),
        (vec![("a.ty", [error, native].concat())], false),
        (vec![("a.ty", skip.to_string())], false),
        (
            vec![
                ("a/main.ty", [skip, "import c.lib;\n"].concat()),
                ("a/c/lib.ty", native.to_string()),
            ],
            true,
        ),
        // Another case is none of its files.
        (
            vec![("a.ty", skip.to_string()), ("b.ty", native.to_string())],
            false,
        ),
    ] {
        let files: Vec<(&str, &str)> = files.iter().map(|(n, s)| (*n, s.as_str())).collect();
        let found = manifest::problems_of("golden-wasm-skip", "tests/run", &files)?;
        let reported = found
            .iter()
            .any(|p| p.contains("`# wasm: skip` never applies to a native-only case"));
        if reported != native_only {
            return Err(Failed::from(format!("{files:?} gave {found:?}")));
        }
    }
    Ok(())
}
