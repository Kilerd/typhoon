//! Holds a run's raw output to a case's `# expect:`, `# exit:`, `# stderr:`
//! and `# stderr-exact:` lines.
//!
//! The comparison is on bytes, never on a lossy decoding: a stray byte that is
//! not UTF-8 must not pass for the U+FFFD a test expects (RFC-0006 §4.11,
//! §4.12 #1). Output is decoded lossily only to show a failure.

use libtest_mimic::{Failed, Trial};

use super::check;
use super::directives::{Directives, parse_directives};
use super::process::Output;

/// Checks exit code, stdout, and stderr (both `# stderr:` and `# stderr-exact:`).
pub(super) fn check_output(
    label: &str,
    directives: &Directives,
    output: &Output,
) -> Result<(), Failed> {
    let Output {
        status,
        stdout,
        stderr,
    } = output;
    let expected_exit = directives.exit();
    if *status != expected_exit {
        return Err(Failed::from(format!(
            "{label} exited with {status} (expected {expected_exit})\nstdout:\n{}\nstderr:\n{}",
            String::from_utf8_lossy(stdout),
            String::from_utf8_lossy(stderr)
        )));
    }

    let expected = lines(&directives.expect);
    if stdout != expected.as_bytes() {
        return Err(Failed::from(format!(
            "{label}: stdout does not match the `# expect:` lines\n{}",
            byte_diff(&expected, stdout)
        )));
    }

    if !directives.stderr_exact.is_empty() {
        let expected_stderr = lines(&directives.stderr_exact);
        if stderr != expected_stderr.as_bytes() {
            return Err(Failed::from(format!(
                "{label}: stderr does not match the `# stderr-exact:` lines\n{}",
                byte_diff(&expected_stderr, stderr)
            )));
        }
    }

    let missing: Vec<&String> = directives
        .stderr
        .iter()
        .filter(|want| !contains(stderr, want.as_bytes()))
        .collect();
    if !missing.is_empty() {
        return Err(Failed::from(format!(
            "{label}: stderr is missing {missing:?}\nstderr: b\"{}\"",
            stderr.escape_ascii()
        )));
    }
    Ok(())
}

/// The expected text of a list of directive lines, each ending in `\n`.
fn lines(directive_lines: &[String]) -> String {
    directive_lines
        .iter()
        .map(|line| format!("{line}\n"))
        .collect()
}

/// Whether `needle` occurs in `haystack`, byte for byte.
fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    needle.is_empty()
        || haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Shows how `actual` differs from `expected`: a line diff, plus the escaped
/// bytes when `actual` is not UTF-8, since the diff decodes it lossily and a
/// stray byte would look like the U+FFFD it is replaced with.
fn byte_diff(expected: &str, actual: &[u8]) -> String {
    let mut shown = unified_diff(expected, &String::from_utf8_lossy(actual));
    if std::str::from_utf8(actual).is_err() {
        shown.push_str(&format!(
            "\nactual bytes (not UTF-8): b\"{}\"",
            actual.escape_ascii()
        ));
    }
    shown
}

/// Renders a minimal unified diff between two blocks of text.
///
/// Common leading and trailing lines are collapsed; the differing middle is
/// printed with `-` for expected and `+` for actual lines.
fn unified_diff(expected: &str, actual: &str) -> String {
    let exp: Vec<&str> = expected.lines().collect();
    let act: Vec<&str> = actual.lines().collect();

    let prefix = exp.iter().zip(&act).take_while(|(a, b)| a == b).count();
    let max_suffix = exp.len().min(act.len()) - prefix;
    let suffix = (0..max_suffix)
        .take_while(|i| exp[exp.len() - 1 - i] == act[act.len() - 1 - i])
        .count();

    let mut out = String::new();
    out.push_str("--- expected\n+++ actual\n");
    out.push_str(&format!(
        "@@ -{},{} +{},{} @@\n",
        prefix + 1,
        exp.len() - prefix - suffix,
        prefix + 1,
        act.len() - prefix - suffix
    ));
    let context = 2;
    for line in &exp[prefix.saturating_sub(context)..prefix] {
        out.push_str(&format!(" {line}\n"));
    }
    for line in &exp[prefix..exp.len() - suffix] {
        out.push_str(&format!("-{line}\n"));
    }
    for line in &act[prefix..act.len() - suffix] {
        out.push_str(&format!("+{line}\n"));
    }
    for line in &exp[exp.len() - suffix..(exp.len() - suffix + context).min(exp.len())] {
        out.push_str(&format!(" {line}\n"));
    }
    out
}

/// Registers the checks of this module.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("output/raw_bytes", raw_bytes_check),
        check("output/expectations", expectations_check),
        check("output/diff", diff_check),
    ]
}

/// Each expectation of a case is held against the output on its own: the
/// output that meets all of them passes, and any one difference is reported.
fn expectations_check() -> Result<(), Failed> {
    let run = |status, stdout: &str, stderr: &str| Output {
        status,
        stdout: stdout.into(),
        stderr: stderr.into(),
    };
    let exact = "# exit: 3\n# expect: a\n# expect:\n# stderr-exact: x\n# stderr-exact: y\n";
    let parts = "# expect: a\n# stderr: x\n# stderr: y\n";
    for (source, output, problem) in [
        (exact, run(3, "a\n\n", "x\ny\n"), None),
        (
            exact,
            run(0, "a\n\n", "x\ny\n"),
            Some("exited with 0 (expected 3)"),
        ),
        (
            exact,
            run(3, "a\n", "x\ny\n"),
            Some("stdout does not match"),
        ),
        (
            exact,
            run(3, "a\n\nb\n", "x\ny\n"),
            Some("stdout does not match"),
        ),
        (
            exact,
            run(3, "a\n\n", "y\nx\n"),
            Some("stderr does not match"),
        ),
        (
            exact,
            run(3, "a\n\n", "x\ny"),
            Some("stderr does not match"),
        ),
        (parts, run(0, "a\n", "y, then x"), None),
        (parts, run(0, "a", "x y"), Some("stdout does not match")),
        (
            parts,
            run(1, "a\n", "x y"),
            Some("exited with 1 (expected 0)"),
        ),
        (
            parts,
            run(0, "a\n", "just x"),
            Some("stderr is missing [\"y\"]"),
        ),
        ("", run(0, "", "anything"), None),
        ("", run(0, "x\n", ""), Some("stdout does not match")),
    ] {
        let found = check_output("case", &parse_directives(source), &output);
        let found = found
            .err()
            .map(|err| err.message().unwrap_or_default().to_string());
        let as_wanted = match (&found, problem) {
            (None, None) => true,
            (Some(found), Some(problem)) => found.contains(problem),
            _ => false,
        };
        if !as_wanted {
            return Err(Failed::from(format!(
                "{source:?} with {output:?}: expected {problem:?}, found {found:?}"
            )));
        }
    }
    Ok(())
}

/// A failure shows only the lines that differ, with some around them.
fn diff_check() -> Result<(), Failed> {
    for (expected, actual, wanted) in [
        (
            "1\n2\n3\n4\n5\n6\n7\n",
            "1\n2\n3\nx\ny\n5\n6\n7\n",
            "@@ -4,1 +4,2 @@\n 2\n 3\n-4\n+x\n+y\n 5\n 6\n",
        ),
        ("a\n", "", "@@ -1,1 +1,0 @@\n-a\n"),
        ("a\n", "a\na\n", "@@ -2,0 +2,1 @@\n a\n+a\n"),
    ] {
        let shown = unified_diff(expected, actual);
        if shown != format!("--- expected\n+++ actual\n{wanted}") {
            return Err(Failed::from(format!("{expected:?}, {actual:?}: {shown}")));
        }
    }
    Ok(())
}

/// A byte that is not UTF-8 never matches the U+FFFD a lossy decoding would
/// turn it into, in stdout, in `# stderr-exact:` or in `# stderr:`. Each of
/// the three is checked by a case that holds only that expectation, so no
/// other comparison can catch the stray byte in its place.
fn raw_bytes_check() -> Result<(), Failed> {
    /// Output as `(stdout, stderr)`.
    type Run<'a> = (&'a [u8], &'a [u8]);
    let output = |(stdout, stderr): Run<'_>| Output {
        status: 1,
        stdout: stdout.to_vec(),
        stderr: stderr.to_vec(),
    };
    let good_err = "bad \u{FFFD}\n".as_bytes();
    let bad_err = b"bad \xff\n";
    let cases: [(&str, Run, Run); 3] = [
        (
            "# expect: caf\u{FFFD}",
            ("caf\u{FFFD}\n".as_bytes(), b""),
            (b"caf\xe9\n", b""),
        ),
        (
            "# stderr-exact: bad \u{FFFD}",
            (b"", good_err),
            (b"", bad_err),
        ),
        ("# stderr: bad \u{FFFD}", (b"", good_err), (b"", bad_err)),
    ];
    for (line, good, bad) in cases {
        let directives = parse_directives(&format!("# exit: 1\n{line}\n"));
        check_output(line, &directives, &output(good))?;
        match check_output(line, &directives, &output(bad)) {
            Ok(()) => {
                return Err(Failed::from(format!(
                    "a stray byte matched the U+FFFD of `{line}`, as a lossy decoding would"
                )));
            }
            // And the failure has to show the byte itself.
            Err(err) if err.message().is_some_and(|shown| shown.contains(r"\x")) => {}
            Err(err) => return Err(Failed::from(format!("a stray byte is not in {err:?}"))),
        }
    }
    Ok(())
}
