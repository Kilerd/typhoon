//! Directive parsing and self-tests for the Typhoon golden test harness.

use libtest_mimic::Failed;

use super::milestones::{self, directive};

/// A `# wasm:` directive line (RFC-0006 §4.12 #8, RFC-0007 §4.11 #1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WasmDirective {
    /// `# wasm: skip <reason>` — exempt a resource-limit case (`memory...` or `stack...`).
    Skip(String),
    /// `# wasm: error <substring>` — assert wasm compilation fails with a diagnostic
    /// containing `<substring>`.
    Error(String),
}

/// Everything a `.ty` file declares about itself.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct Directives {
    /// The milestone rank this case starts being enforced at, `None` when the
    /// file forgot to declare one.
    pub(super) milestone: Option<usize>,
    /// The expected lines of stdout, in order.
    pub(super) expect: Vec<String>,
    /// Substrings every rendered diagnostic set must contain.
    pub(super) errors: Vec<String>,
    /// How many errors the file must report, when it pins the number — so
    /// that a cascade of follow-up errors cannot creep back in.
    pub(super) error_count: Option<usize>,
    /// The expected exit status; `None` means `0`.
    pub(super) exit: Option<i32>,
    /// Substrings the program's stderr must contain.
    pub(super) stderr: Vec<String>,
    /// Expected exact lines of stderr, in order, each followed by `\n`.
    pub(super) stderr_exact: Vec<String>,
    /// Command-line arguments passed after the program name, in order.
    pub(super) args: Vec<String>,
    /// Environment variables set via `# env: NAME=value`, in order (RFC-0010 §4.15 #1).
    pub(super) env: Vec<(String, String)>,
    /// Malformed `# env:` problems reported by the manifest layout check.
    pub(super) bad_env: Vec<String>,
    /// Lines appended to standard input, each followed by `\n`.
    pub(super) stdin: Vec<String>,
    /// Relative fixture file paths given via `# stdin-file:` (at most one valid).
    pub(super) stdin_files: Vec<String>,
    /// Malformed verbatim directive lines (missing space after `:`).
    pub(super) bad_directives: Vec<String>,
    /// Parsed `# wasm:` directives (`skip` or `error`); more than one is a layout error.
    pub(super) wasm: Vec<WasmDirective>,
    /// A malformed `# wasm:` line, reported by the manifest meta-test.
    pub(super) wasm_bad: Option<String>,
}

impl Directives {
    /// The milestone rank the case is enforced at; a file without the directive
    /// is treated as M0 and flagged by the manifest meta-test.
    pub(super) fn milestone(&self) -> usize {
        self.milestone.unwrap_or(0)
    }

    /// The exit status the program must have.
    pub(super) fn exit(&self) -> i32 {
        self.exit.unwrap_or(0)
    }

    /// Whether the case carries any `# wasm:` directive.
    pub(super) fn has_wasm_directive(&self) -> bool {
        !self.wasm.is_empty()
    }

    /// Whether the case opts out of the wasm pass via `# wasm: skip`.
    pub(super) fn wasm_skipped(&self) -> bool {
        self.wasm
            .iter()
            .any(|d| matches!(d, WasmDirective::Skip(_)))
    }

    /// The expected wasm compile-time error substring from `# wasm: error`, if any.
    pub(super) fn wasm_error(&self) -> Option<&str> {
        self.wasm.iter().find_map(|d| match d {
            WasmDirective::Error(substr) => Some(substr.as_str()),
            WasmDirective::Skip(_) => None,
        })
    }

    /// Whether the case carries any of the I/O directives forbidden in `tests/fail`.
    pub(super) fn has_io_directives(&self) -> bool {
        !self.args.is_empty()
            || !self.env.is_empty()
            || !self.bad_env.is_empty()
            || !self.stdin.is_empty()
            || !self.stdin_files.is_empty()
            || !self.stderr_exact.is_empty()
    }
}

/// Extracts a verbatim directive whose payload is never trimmed (RFC-0006 §4.12 #1).
///
/// After removing leading spaces/tabs, `#`, optional spaces, `<key>`, and `:`:
/// * nothing after `:` is `Ok("")`;
/// * `' '` followed by `<rest>` is `Ok(<rest>)` verbatim;
/// * any other character directly after `:` is `Err(line)` (a layout error).
fn verbatim_directive<'a>(line: &'a str, key: &str) -> Option<Result<&'a str, &'a str>> {
    let stripped = line.trim_start_matches([' ', '\t']);
    let rest = stripped.strip_prefix('#')?.trim_start_matches(' ');
    let rest = rest.strip_prefix(key)?;
    let rest = rest.strip_prefix(':')?;
    if rest.is_empty() {
        Some(Ok(""))
    } else if let Some(payload) = rest.strip_prefix(' ') {
        Some(Ok(payload))
    } else {
        Some(Err(stripped))
    }
}

/// Whether a `# wasm: skip <reason>` reason obeys RFC-0006 §4.12 #8.
pub(super) fn valid_wasm_skip_reason(reason: &str) -> bool {
    reason.starts_with("memory") || reason.starts_with("stack")
}

/// What is wrong with the `# wasm:` lines of a file, if anything: at most one
/// `# wasm:` line is allowed, and `# wasm: skip <reason>` must obey
/// RFC-0006 §4.12 #8 (RFC-0007 §4.11 #1).
pub(super) fn wasm_directive_problem(entries: &[WasmDirective]) -> Option<String> {
    match entries {
        [] => None,
        [WasmDirective::Skip(reason)] if valid_wasm_skip_reason(reason) => None,
        [WasmDirective::Skip(reason)] => Some(format!(
            "`# wasm: skip {reason}` is reserved for resource limits; its reason must begin \
             with `memory` or `stack`"
        )),
        [WasmDirective::Error(_)] => None,
        _ => Some("a case may carry at most one `# wasm:` line".to_string()),
    }
}

/// Reads all directives out of a source file.
pub(super) fn parse_directives(source: &str) -> Result<Directives, String> {
    let mut directives = Directives::default();
    for line in source.lines() {
        if let Some(res) = verbatim_directive(line, "arg") {
            match res {
                Ok(v) => directives.args.push(v.to_string()),
                Err(bad) => directives.bad_directives.push(bad.to_string()),
            }
        } else if let Some(res) = verbatim_directive(line, "env") {
            match res {
                Ok(v) => parse_env_directive(v, &mut directives),
                Err(bad) => directives.bad_directives.push(bad.to_string()),
            }
        } else if let Some(res) = verbatim_directive(line, "stdin-file") {
            match res {
                Ok(v) => directives.stdin_files.push(v.to_string()),
                Err(bad) => directives.bad_directives.push(bad.to_string()),
            }
        } else if let Some(res) = verbatim_directive(line, "stdin") {
            match res {
                Ok(v) => directives.stdin.push(v.to_string()),
                Err(bad) => directives.bad_directives.push(bad.to_string()),
            }
        } else if let Some(res) = verbatim_directive(line, "stderr-exact") {
            match res {
                Ok(v) => directives.stderr_exact.push(v.to_string()),
                Err(bad) => directives.bad_directives.push(bad.to_string()),
            }
        } else if let Some(v) = directive(line, "milestone") {
            let rank =
                milestones::rank(v).map_err(|err| format!("invalid `# milestone: {v}`: {err}"))?;
            directives.milestone = Some(rank);
        } else if let Some(v) = directive(line, "expect") {
            directives.expect.push(v.to_string());
        } else if let Some(v) = directive(line, "error") {
            directives.errors.push(v.to_string());
        } else if let Some(v) = directive(line, "errors") {
            directives.error_count = Some(v.trim().parse().unwrap_or_else(|_| {
                panic!("`# errors: {v}` is not a number");
            }));
        } else if let Some(v) = directive(line, "exit") {
            directives.exit = Some(v.trim().parse().unwrap_or_else(|_| {
                panic!("`# exit: {v}` is not a number");
            }));
        } else if let Some(v) = directive(line, "stderr") {
            directives.stderr.push(v.to_string());
        } else if let Some(v) = directive(line, "wasm") {
            // The two forms are `skip <reason>` and `error <substring>`, with
            // whitespace after the keyword; anything else is reported as malformed.
            match v.trim().split_once(char::is_whitespace) {
                Some(("skip", reason)) if !reason.trim().is_empty() => {
                    directives
                        .wasm
                        .push(WasmDirective::Skip(reason.trim().to_string()));
                }
                Some(("error", substr)) if !substr.trim().is_empty() => {
                    directives
                        .wasm
                        .push(WasmDirective::Error(substr.trim().to_string()));
                }
                _ => directives.wasm_bad = Some(v.trim().to_string()),
            }
        }
    }
    Ok(directives)
}

/// Parses one `# env: NAME=value` payload (RFC-0010 §4.15 #1), recording any
/// missing `=`, empty `NAME`, repeated `NAME`, or embedded NUL byte.
fn parse_env_directive(payload: &str, directives: &mut Directives) {
    let Some((name, value)) = payload.split_once('=') else {
        directives
            .bad_env
            .push(format!("`# env: {payload}` is missing `=`"));
        return;
    };
    if name.is_empty() {
        directives
            .bad_env
            .push(format!("`# env: {payload}` has an empty variable name"));
        return;
    }
    if name.contains('\0') || value.contains('\0') {
        directives
            .bad_env
            .push(format!("`# env: {name}=...` contains a NUL byte"));
        return;
    }
    if directives.env.iter().any(|(existing, _)| existing == name) {
        directives
            .bad_env
            .push(format!("`# env:` sets `{name}` more than once"));
        return;
    }
    directives.env.push((name.to_string(), value.to_string()));
}

/// A meta-test for the directive parser itself.
pub(super) fn directive_parser_check() -> Result<(), Failed> {
    let source = "\
# A comment.
# milestone: M2
# expect: 1
# expect:
# error: mismatched types
# errors: 2
# exit: 101
# stderr: panic: integer division by zero
# arg:  padded \t
# arg:
# env: FOO=bar=baz
# env: EMPTY=
# stdin:   leading and trailing  
# stdin:
# stdin-file: input.bin
# stderr-exact: error: IoError(\"read x: not found\")
# wasm: skip memory limit in v1 without GC

fn main() {
    print(1)        # expect: not a directive, this is a trailing comment
}
";
    let parsed = parse_directives(source).map_err(Failed::from)?;
    let m2 = milestones::rank("M2").map_err(Failed::from)?;
    let mut problems = Vec::new();
    if parsed.milestone != Some(m2) || parsed.milestone() != m2 {
        problems.push(format!(
            "milestone parsed as {:?}, want {m2}",
            parsed.milestone
        ));
    }
    if parsed.expect != ["1", ""] {
        problems.push(format!(
            "expect parsed as {:?}, want [\"1\", \"\"]",
            parsed.expect
        ));
    }
    if parsed.errors != ["mismatched types"] {
        problems.push(format!("errors parsed as {:?}", parsed.errors));
    }
    if parsed.error_count != Some(2) {
        problems.push(format!("errors count parsed as {:?}", parsed.error_count));
    }
    if parsed.exit != Some(101) || parsed.exit() != 101 {
        problems.push(format!("exit parsed as {:?}, want 101", parsed.exit));
    }
    if parsed.stderr != ["panic: integer division by zero"] {
        problems.push(format!("stderr parsed as {:?}", parsed.stderr));
    }
    if parsed.args != [" padded \t", ""] {
        problems.push(format!("args parsed as {:?}", parsed.args));
    }
    check_env_directives(&parsed, &mut problems)?;
    if parsed.stdin != ["  leading and trailing  ", ""] {
        problems.push(format!("stdin parsed as {:?}", parsed.stdin));
    }
    if parsed.stdin_files != ["input.bin"] {
        problems.push(format!("stdin_files parsed as {:?}", parsed.stdin_files));
    }
    if parsed.stderr_exact != ["error: IoError(\"read x: not found\")"] {
        problems.push(format!("stderr_exact parsed as {:?}", parsed.stderr_exact));
    }
    if !parsed.bad_directives.is_empty() {
        problems.push(format!(
            "unexpected bad_directives: {:?}",
            parsed.bad_directives
        ));
    }
    // Missing space after `:` must be flagged for the four verbatim directives.
    for bad in [
        "# arg:x\n",
        "# env:A=1\n",
        "# stdin:x\n",
        "# stdin-file:x\n",
        "# stderr-exact:x\n",
    ] {
        let p = parse_directives(bad).map_err(Failed::from)?;
        if p.bad_directives.len() != 1 {
            problems.push(format!("`{}` should be flagged as malformed", bad.trim()));
        }
    }
    // CRLF line endings must not leave a trailing `\r` in verbatim payloads.
    let crlf = parse_directives("# arg: hello\r\n# stdin: line\r\n").map_err(Failed::from)?;
    if crlf.args != ["hello"] || crlf.stdin != ["line"] {
        problems.push(format!("CRLF left trailing CR: {:?}", crlf));
    }
    if Directives::default().exit() != 0 || Directives::default().milestone() != 0 {
        problems.push("an absent `# exit:` must default to 0".into());
    }
    if parse_directives("fn main() {}\n").map_err(Failed::from)? != Directives::default() {
        problems.push("a file without directives must parse as the default".into());
    }
    if parsed.wasm
        != [WasmDirective::Skip(
            "memory limit in v1 without GC".to_string(),
        )]
    {
        problems.push(format!("wasm directive parsed as {:?}", parsed.wasm));
    }
    if parsed.wasm_bad.is_some() {
        problems.push(format!(
            "a valid `# wasm:` line was rejected: {:?}",
            parsed.wasm_bad
        ));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Failed::from(problems.join("\n")))
    }
}

/// Verifies `# env:` parsing and malformed-entry rejection (RFC-0010 §4.15 #1).
fn check_env_directives(parsed: &Directives, problems: &mut Vec<String>) -> Result<(), Failed> {
    if parsed.env
        != [
            ("FOO".to_string(), "bar=baz".to_string()),
            ("EMPTY".to_string(), String::new()),
        ]
    {
        problems.push(format!("env parsed as {:?}", parsed.env));
    }
    if !parsed.bad_env.is_empty() {
        problems.push(format!("unexpected bad_env: {:?}", parsed.bad_env));
    }
    for bad in [
        "# env: NO_EQUALS\n",
        "# env: =val\n",
        "# env: A=1\n# env: A=2\n",
        "# env: A=b\0c\n",
        "# env: A\0B=1\n",
    ] {
        let p = parse_directives(bad).map_err(Failed::from)?;
        if p.bad_env.is_empty() {
            problems.push(format!("`{bad:?}` should be flagged in bad_env"));
        }
    }
    Ok(())
}

/// A meta-test for `# wasm: skip <reason>` and `# wasm: error <substring>`:
/// only those two forms, at most once per file (RFC-0006 §4.12 #8, RFC-0007 §4.11 #1).
pub(super) fn wasm_skip_check() -> Result<(), Failed> {
    let mut problems = Vec::new();
    if !valid_wasm_skip_reason("memory limit")
        || !valid_wasm_skip_reason("stack depth")
        || valid_wasm_skip_reason("needs a collector")
    {
        problems.push("valid_wasm_skip_reason rejected/accepted wrong reason".into());
    }
    // A `# wasm:` line that is neither `skip <reason>` nor `error <substring>`
    // must be reported, not silently ignored.
    for bad in [
        "# wasm: skip\n",
        "# wasm: error\n",
        "# wasm: yes\n",
        "# wasm:\n",
        "# wasm: skipmemory\n",
        "# wasm: errorfoo\n",
    ] {
        let parsed = parse_directives(bad).map_err(Failed::from)?;
        if parsed.wasm_bad.is_none() || parsed.has_wasm_directive() {
            problems.push(format!("`{}` should be reported as malformed", bad.trim()));
        }
    }
    let err_ok = parse_directives("# wasm: error only available on the native target\n")
        .map_err(Failed::from)?;
    if err_ok.wasm_error() != Some("only available on the native target")
        || err_ok.wasm_skipped()
        || err_ok.wasm_bad.is_some()
    {
        problems.push(format!("`# wasm: error` parsed wrongly: {:?}", err_ok.wasm));
    }
    // At most one `# wasm:` line per file.
    for twice in [
        "# wasm: skip needs a collector\n# wasm: skip memory limit\n",
        "# wasm: skip memory limit\n# wasm: error native target\n",
        "# wasm: error a\n# wasm: error b\n",
    ] {
        let parsed = parse_directives(twice).map_err(Failed::from)?;
        if wasm_directive_problem(&parsed.wasm).is_none() {
            problems.push(format!(
                "multiple `# wasm:` lines must be reported: {twice:?}"
            ));
        }
    }
    if wasm_directive_problem(&[WasmDirective::Skip("needs a collector".to_string())]).is_none()
        || wasm_directive_problem(&[WasmDirective::Skip("stack depth".to_string())]).is_some()
        || wasm_directive_problem(&[WasmDirective::Error("native target".to_string())]).is_some()
    {
        problems.push("wasm_directive_problem judged a single entry wrongly".into());
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(Failed::from(problems.join("\n")))
    }
}
