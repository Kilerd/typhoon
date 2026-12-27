//! The directives of a golden file: whole-line `# <key>: <value>` comments,
//! listed at the top of `tests/golden.rs`.

use super::milestones::{self, directive};

/// A `# wasm:` directive line (RFC-0006 §4.12 #8, RFC-0007 §4.11 #1).
///
/// This suite is native and has no type checker, so it only holds these lines
/// to their form. Whether a directive fits its program, such as that `skip` is
/// not for one that only runs natively, is for the suite of a WebAssembly
/// backend to check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum WasmDirective {
    /// `# wasm: skip <reason>`: a resource-limit case (`memory...` or
    /// `stack...`) that a WebAssembly backend need not run.
    Skip(String),
    /// `# wasm: error <substring>`: a WebAssembly backend rejects the case
    /// with a diagnostic containing `<substring>`.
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
    /// Lines appended to standard input, each followed by `\n`.
    pub(super) stdin: Vec<String>,
    /// Relative fixture file paths given via `# stdin-file:` (at most one valid).
    pub(super) stdin_files: Vec<String>,
    /// The `# wasm:` directives; more than one is a layout error.
    pub(super) wasm: Vec<WasmDirective>,
    /// What is wrong with each line that is not a directive it was meant to
    /// be. Such a case fails, on its own as in the manifest check: without the
    /// line it would assert less than its author thinks.
    pub(super) malformed: Vec<String>,
}

/// The directives whose payload is never trimmed.
const VERBATIM: [&str; 5] = ["arg", "env", "stdin", "stdin-file", "stderr-exact"];

/// The other ones.
const TRIMMED: [&str; 7] = [
    "milestone",
    "expect",
    "error",
    "errors",
    "exit",
    "stderr",
    "wasm",
];

impl Directives {
    /// The milestone rank the case is enforced at; a file without the directive
    /// is treated as M0 and flagged by the manifest check.
    pub(super) fn milestone(&self) -> usize {
        self.milestone.unwrap_or(0)
    }

    /// The exit status the program must have.
    pub(super) fn exit(&self) -> i32 {
        self.exit.unwrap_or(0)
    }

    /// Whether the case carries any of the I/O directives forbidden in `tests/fail`.
    pub(super) fn has_io_directives(&self) -> bool {
        !self.args.is_empty()
            || !self.env.is_empty()
            || !self.stdin.is_empty()
            || !self.stdin_files.is_empty()
            || !self.stderr_exact.is_empty()
    }

    /// Records the directive `key`, one of [`VERBATIM`], with its payload.
    fn add_verbatim(&mut self, key: &str, payload: &str) {
        let list = match key {
            "arg" => &mut self.args,
            "stdin" => &mut self.stdin,
            "stdin-file" => &mut self.stdin_files,
            "stderr-exact" => &mut self.stderr_exact,
            "env" => return self.add_env(payload),
            _ => unreachable!("`{key}` is no verbatim directive"),
        };
        list.push(payload.to_string());
    }

    /// Records one `# env: NAME=value` payload (RFC-0010 §4.15 #1), refusing a
    /// missing `=`, an empty or repeated `NAME`, and an embedded NUL byte.
    fn add_env(&mut self, payload: &str) {
        let Some((name, value)) = payload.split_once('=') else {
            self.malformed
                .push(format!("`# env: {payload}` is missing `=`"));
            return;
        };
        if name.is_empty() {
            self.malformed
                .push(format!("`# env: {payload}` has an empty variable name"));
        } else if payload.contains('\0') {
            self.malformed
                .push(format!("`# env: {name}=...` contains a NUL byte"));
        } else if self.env.iter().any(|(existing, _)| existing == name) {
            self.malformed
                .push(format!("`# env:` sets `{name}` more than once"));
        } else {
            self.env.push((name.to_string(), value.to_string()));
        }
    }

    /// Records the directive `key`, one of [`TRIMMED`], with its value.
    fn add_trimmed(&mut self, key: &str, value: &str) {
        match key {
            "expect" => self.expect.push(value.to_string()),
            "error" => self.errors.push(value.to_string()),
            "stderr" => self.stderr.push(value.to_string()),
            "wasm" => self.add_wasm(value.trim()),
            "milestone" => match milestones::rank(value) {
                Ok(rank) => self.milestone = Some(rank),
                Err(err) => self
                    .malformed
                    .push(format!("invalid `# milestone: {value}`: {err}")),
            },
            "errors" => self.error_count = self.number(key, value),
            "exit" => self.exit = self.number(key, value),
            _ => unreachable!("`{key}` is no trimmed directive"),
        }
    }

    /// The number `value` of the directive `key`.
    fn number<T: std::str::FromStr>(&mut self, key: &str, value: &str) -> Option<T> {
        let number = value.trim().parse().ok();
        if number.is_none() {
            self.malformed
                .push(format!("`# {key}: {value}` is not a number"));
        }
        number
    }

    /// Records a `# wasm:` line. The two forms are `skip <reason>` and
    /// `error <substring>`, with whitespace after the keyword.
    fn add_wasm(&mut self, value: &str) {
        let (form, rest) = value.split_once(char::is_whitespace).unwrap_or_default();
        let rest = rest.trim().to_string();
        match form {
            "skip" if !rest.is_empty() => self.wasm.push(WasmDirective::Skip(rest)),
            "error" if !rest.is_empty() => self.wasm.push(WasmDirective::Error(rest)),
            _ => self.malformed.push(format!(
                "`# wasm: {value}` is not a directive; the only forms are \
                 `# wasm: skip <reason>` and `# wasm: error <substring>`"
            )),
        }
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
    let rest = rest.strip_prefix(key)?.strip_prefix(':')?;
    if rest.is_empty() {
        Some(Ok(""))
    } else {
        Some(rest.strip_prefix(' ').ok_or(stripped))
    }
}

/// What is wrong with the `# wasm:` lines of a file, if anything: at most one
/// `# wasm:` line is allowed, and `# wasm: skip <reason>` must obey
/// RFC-0006 §4.12 #8 (RFC-0007 §4.11 #1).
pub(super) fn wasm_directive_problem(entries: &[WasmDirective]) -> Option<String> {
    match entries {
        [] | [WasmDirective::Error(_)] => None,
        [WasmDirective::Skip(reason)] => {
            let limit = reason.starts_with("memory") || reason.starts_with("stack");
            (!limit).then(|| {
                format!(
                    "`# wasm: skip {reason}` is reserved for resource limits; its reason must \
                     begin with `memory` or `stack`"
                )
            })
        }
        _ => Some("a case may carry at most one `# wasm:` line".to_string()),
    }
}

/// Reads all directives out of a source file.
pub(super) fn parse_directives(source: &str) -> Directives {
    let mut directives = Directives::default();
    for line in source.lines() {
        let verbatim = VERBATIM
            .iter()
            .find_map(|&key| Some((key, verbatim_directive(line, key)?)));
        match verbatim {
            Some((key, Ok(payload))) => directives.add_verbatim(key, payload),
            Some((_, Err(bad))) => directives.malformed.push(format!(
                "`{bad}` needs one space between the `:` and its value"
            )),
            None => {
                let trimmed = TRIMMED
                    .iter()
                    .find_map(|&key| Some((key, directive(line, key)?)));
                if let Some((key, value)) = trimmed {
                    directives.add_trimmed(key, value);
                }
            }
        }
    }
    directives
}
