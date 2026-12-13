//! Ordered milestone table shared by the workspace test suites (`docs/DESIGN.md` §8).

/// Ordered milestones matching `docs/DESIGN.md` section 8.
///
/// Each entry's index is its rank: a test case whose milestone ranks above the
/// enforced milestone is skipped or reported as ignored.
pub(crate) const MILESTONES: &[&str] = &[
    "M0", "M1", "M2", "W1", "M3", "M4", "H1", "H2", "H3", "B1", "B2", "B3", "B4", "B5", "M5", "M6",
];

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

/// Parses the `# milestone: <name>` directive in `source`, if present.
///
/// Returns `Ok(None)` when no `# milestone:` line appears, and `Err` when a
/// declared milestone name is not in [`MILESTONES`].
pub(crate) fn parse_source_milestone(source: &str) -> Result<Option<usize>, String> {
    let mut found = None;
    for line in source.lines() {
        let Some(rest) = line
            .trim()
            .strip_prefix('#')
            .and_then(|s| s.trim_start().strip_prefix("milestone:"))
        else {
            continue;
        };
        let value = rest.strip_prefix(' ').unwrap_or(rest);
        let parsed = rank(value).map_err(|err| format!("invalid `# milestone: {value}`: {err}"))?;
        found = Some(parsed);
    }
    Ok(found)
}
