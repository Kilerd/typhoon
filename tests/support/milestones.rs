//! Ordered milestone table and directive helper shared by the workspace test
//! suites (`driver`, `codegen`, `codegen-wasm`, and `cli`; `docs/DESIGN.md` §8).

use std::path::Path;

/// Ordered milestones matching `docs/DESIGN.md` section 8.
///
/// Each entry's index is its rank: a test case whose milestone ranks above the
/// enforced milestone is skipped or reported as ignored.
pub(crate) const MILESTONES: &[&str] = &[
    "M0", "M1", "M2", "W1", "M3", "M4", "H1", "H2", "H3", "B1", "B2", "B3", "B4", "B5", "M5", "M6",
];

/// The milestone whose test cases are currently enforced (DESIGN section 8).
///
/// Raise this as milestones land; anything above it is reported as ignored.
#[allow(dead_code)] // Not used by every test suite.
pub(crate) const CURRENT_MILESTONE: &str = "M4";

/// Returns the rank of `text` in [`MILESTONES`].
///
/// Unknown names return an error listing every valid milestone rather than
/// silently falling back to `M0`.
pub(crate) fn rank(text: &str) -> Result<usize, String> {
    let trimmed = text.trim();
    MILESTONES
        .iter()
        .position(|&name| name == trimmed)
        .ok_or_else(|| {
            format!(
                "unknown milestone `{trimmed}`; valid milestones are: {}",
                MILESTONES.join(", ")
            )
        })
}

/// Extracts the value of a whole-line `# <key>: <value>` directive (trimmed).
pub(crate) fn directive<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let line = line.trim();
    let rest = line.strip_prefix('#')?.trim_start();
    let rest = rest.strip_prefix(key)?;
    let rest = rest.strip_prefix(':')?;
    // A single leading space is the separator, everything after it is payload.
    Some(rest.strip_prefix(' ').unwrap_or(rest))
}

/// Parses the `# milestone: <name>` directive in `source`, if present.
///
/// Returns `Ok(None)` when no `# milestone:` line appears, and `Err` when a
/// declared milestone name is not in [`MILESTONES`].
pub(crate) fn parse_source_milestone(source: &str) -> Result<Option<usize>, String> {
    let mut found = None;
    for line in source.lines() {
        let Some(value) = directive(line, "milestone") else {
            continue;
        };
        let parsed = rank(value).map_err(|err| format!("invalid `# milestone: {value}`: {err}"))?;
        found = Some(parsed);
    }
    Ok(found)
}

/// Returns the milestone rank a golden file declares, or `0` (`M0`) when absent.
///
/// Panics with `path` in the message if `# milestone:` names an unknown milestone.
#[allow(dead_code)] // Shared across four test suites; `cli` requires an explicit directive.
pub(crate) fn source_rank(path: &Path, source: &str) -> usize {
    parse_source_milestone(source)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .unwrap_or(0)
}
