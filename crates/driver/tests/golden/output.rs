//! Holds a run's raw output to a case's `# expect:`, `# exit:`, `# stderr:`
//! and `# stderr-exact:` lines.
//!
//! The comparison is on bytes, never on a lossy decoding: a stray byte that is
//! not UTF-8 must not pass for the U+FFFD a test expects (RFC-0006 §4.11,
//! §4.12 #1). Output is decoded lossily only to show a failure.

use libtest_mimic::{Failed, Trial};

use super::common::unified_diff;
use super::directives::{Directives, parse_directives};

/// Checks exit code, stdout, and stderr (both `# stderr:` and `# stderr-exact:`).
pub(super) fn check_output(
    label: &str,
    directives: &Directives,
    status: i32,
    stdout: &[u8],
    stderr: &[u8],
) -> Result<(), Failed> {
    let expected_exit = directives.exit();
    if status != expected_exit {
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

/// Registers the meta-tests of the output comparison.
pub(super) fn trials() -> Vec<Trial> {
    vec![Trial::test("harness/output/raw_bytes", raw_bytes_check).with_kind("golden")]
}

/// A byte that is not UTF-8 never matches the U+FFFD a lossy decoding would
/// turn it into, in stdout, in `# stderr-exact:` or in `# stderr:`. Each of
/// the three is checked by a case that holds only that expectation, so no
/// other comparison can catch the stray byte in its place.
fn raw_bytes_check() -> Result<(), Failed> {
    /// Output as `(stdout, stderr)`.
    type Run<'a> = (&'a [u8], &'a [u8]);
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
    for (line, (good_out, good_err), (bad_out, bad_err)) in cases {
        let directives = parse_directives(&format!("# exit: 1\n{line}\n"))?;
        check_output(line, &directives, 1, good_out, good_err)?;
        if check_output(line, &directives, 1, bad_out, bad_err).is_ok() {
            return Err(Failed::from(format!(
                "a stray byte matched the U+FFFD of `{line}`, as a lossy decoding would"
            )));
        }
    }
    Ok(())
}
