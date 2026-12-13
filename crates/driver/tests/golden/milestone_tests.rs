//! Tests for the golden harness milestone ordering, validation, and override resolution.

use std::path::Path;

use libtest_mimic::{Failed, Trial};

use super::milestones::{MILESTONES, parse_source_milestone, rank as milestone_rank, source_rank};
use super::{CURRENT_MILESTONE, parse_directives, resolve_milestone};

/// Registers all milestone meta-tests for the golden harness.
pub(crate) fn trials() -> Vec<Trial> {
    vec![
        Trial::test("harness/milestones/order", milestone_order_check).with_kind("golden"),
        Trial::test(
            "harness/milestones/rejects_unknown",
            unknown_milestone_check,
        )
        .with_kind("golden"),
        Trial::test("harness/milestones/override", override_resolution_check).with_kind("golden"),
        Trial::test("harness/milestones/source", source_milestone_check).with_kind("golden"),
    ]
}

/// Every roadmap milestone parses to its exact position in the ordered table.
fn milestone_order_check() -> Result<(), Failed> {
    let expected = [
        "M0", "M1", "M2", "W1", "M3", "M4", "H1", "H2", "H3", "B1", "B2", "B3", "B4", "B5", "M5",
        "M6",
    ];
    if MILESTONES != expected {
        return Err(Failed::from(format!(
            "MILESTONES table is {MILESTONES:?}, expected {expected:?}"
        )));
    }

    for (expected_rank, &name) in expected.iter().enumerate() {
        let rank = milestone_rank(name).map_err(Failed::from)?;
        if rank != expected_rank {
            return Err(Failed::from(format!(
                "milestone_rank({name:?}) = {rank}, expected {expected_rank}"
            )));
        }
    }

    // Surrounding whitespace in directives or env vars is trimmed.
    let trimmed = milestone_rank("  H1\t").map_err(Failed::from)?;
    let exact = milestone_rank("H1").map_err(Failed::from)?;
    if trimmed != exact {
        return Err(Failed::from(format!(
            "whitespace-padded H1 ranked as {trimmed}, expected {exact}"
        )));
    }

    Ok(())
}

/// Unknown milestone names fail with an error listing every valid name.
fn unknown_milestone_check() -> Result<(), Failed> {
    let valid_list = MILESTONES.join(", ");
    let invalid = [
        "M10", "W2", "H0", "H4", "B0", "B6", "m1", "w1", "", "   ", "unknown",
    ];

    for bad in invalid {
        match milestone_rank(bad) {
            Ok(rank) => {
                return Err(Failed::from(format!(
                    "expected milestone_rank({bad:?}) to fail, got Ok({rank})"
                )));
            }
            Err(msg) => {
                if !msg.contains(&valid_list) {
                    return Err(Failed::from(format!(
                        "error for {bad:?} must list valid milestones ({valid_list}), got: {msg}"
                    )));
                }
                let trimmed = bad.trim();
                if !msg.contains(trimmed) {
                    return Err(Failed::from(format!(
                        "error for {bad:?} must mention `{trimmed}`, got: {msg}"
                    )));
                }
            }
        }
    }

    match parse_directives("# milestone: W2\nfn main() {}\n") {
        Ok(parsed) => Err(Failed::from(format!(
            "expected unknown `# milestone: W2` to fail, got {parsed:?}"
        ))),
        Err(msg) => {
            if !msg.contains("W2") || !msg.contains(&valid_list) {
                return Err(Failed::from(format!(
                    "directive error must mention W2 and valid milestones, got: {msg}"
                )));
            }
            Ok(())
        }
    }
}

/// `TYPHOON_MILESTONE` overrides work for any valid milestone and reject unknown ones.
fn override_resolution_check() -> Result<(), Failed> {
    let default_rank = milestone_rank(CURRENT_MILESTONE).map_err(Failed::from)?;

    if resolve_milestone(None).map_err(Failed::from)? != default_rank {
        return Err(Failed::from("unset override must use CURRENT_MILESTONE"));
    }
    if resolve_milestone(Some("")).map_err(Failed::from)? != default_rank {
        return Err(Failed::from("empty override must use CURRENT_MILESTONE"));
    }

    for &(raw, canonical) in &[
        ("M0", "M0"),
        ("W1", "W1"),
        ("H2", "H2"),
        ("B4", "B4"),
        (" M6 ", "M6"),
    ] {
        let got = resolve_milestone(Some(raw)).map_err(Failed::from)?;
        let want = milestone_rank(canonical).map_err(Failed::from)?;
        if got != want {
            return Err(Failed::from(format!(
                "resolve_milestone(Some({raw:?})) = {got}, expected {want} ({canonical})"
            )));
        }
    }

    match resolve_milestone(Some("M99")) {
        Ok(rank) => Err(Failed::from(format!(
            "expected TYPHOON_MILESTONE=M99 to fail, got Ok({rank})"
        ))),
        Err(msg) => {
            if source_rank(Path::new("case.ty"), "fn main() {}\n") != 0 {
        return Err(Failed::from("absent milestone must default to rank 0 (M0)"));
    }
    if source_rank(Path::new("case.ty"), "# milestone: H1\nfn main() {}\n") != h1 {
        return Err(Failed::from("source_rank must return declared rank H1"));
    }

    let valid_list = MILESTONES.join(", ");
            if !msg.contains("TYPHOON_MILESTONE")
                || !msg.contains("M99")
                || !msg.contains(&valid_list)
            {
                return Err(Failed::from(format!(
                    "override error must mention TYPHOON_MILESTONE, M99, and valid milestones, \
                     got: {msg}"
                )));
            }
            Ok(())
        }
    }
}

/// Shared `# milestone:` source parsing used across workspace test suites.
fn source_milestone_check() -> Result<(), Failed> {
    let h1 = milestone_rank("H1").map_err(Failed::from)?;
    let b5 = milestone_rank("B5").map_err(Failed::from)?;
    let w1 = milestone_rank("W1").map_err(Failed::from)?;

    if parse_source_milestone("# milestone: H1\nfn main() {}\n").map_err(Failed::from)? != Some(h1)
    {
        return Err(Failed::from("expected `# milestone: H1` to parse as H1"));
    }
    if parse_source_milestone("#milestone:B5\nfn main() {}\n").map_err(Failed::from)? != Some(b5) {
        return Err(Failed::from("expected `#milestone:B5` to parse as B5"));
    }
    if parse_source_milestone("  #  milestone:  W1  \n").map_err(Failed::from)? != Some(w1) {
        return Err(Failed::from("expected padded W1 directive to parse as W1"));
    }
    if parse_source_milestone("fn main() {\n    print(1) # milestone: M1\n}\n")
        .map_err(Failed::from)?
        .is_some()
    {
        return Err(Failed::from(
            "trailing comment must not parse as a milestone",
        ));
    }

    if source_rank(Path::new("case.ty"), "fn main() {}\n") != 0 {
        return Err(Failed::from("absent milestone must default to rank 0 (M0)"));
    }
    if source_rank(Path::new("case.ty"), "# milestone: H1\nfn main() {}\n") != h1 {
        return Err(Failed::from("source_rank must return declared rank H1"));
    }

    let valid_list = MILESTONES.join(", ");
    match parse_source_milestone("# milestone: W2\nfn main() {}\n") {
        Ok(parsed) => Err(Failed::from(format!(
            "expected unknown `# milestone: W2` to fail, got {parsed:?}"
        ))),
        Err(msg) => {
            if !msg.contains("W2") || !msg.contains(&valid_list) {
                return Err(Failed::from(format!(
                    "source milestone error must mention W2 and valid milestones, got: {msg}"
                )));
            }
            Ok(())
        }
    }
}
