use std::collections::BTreeMap;

use super::{Change, Exception, differences, judge, report};
use crate::manifest::Manifest;

fn manifest(entries: &[(&str, &[(&str, &str)])]) -> Manifest {
    Manifest {
        format: 1,
        runtimes: BTreeMap::from([("typhoon_rt.wasm".to_string(), "aa".to_string())]),
        entries: entries
            .iter()
            .map(|(name, artifacts)| {
                let artifacts = artifacts
                    .iter()
                    .map(|(k, v)| (k.to_string(), v.to_string()))
                    .collect();
                (name.to_string(), artifacts)
            })
            .collect(),
    }
}

fn exception(entry: &str, artifact: Option<&str>, change: Change) -> Exception {
    Exception {
        entry: entry.to_string(),
        artifact: artifact.map(str::to_string),
        change,
        reason: "test".to_string(),
    }
}

#[test]
fn identical_manifests_have_no_difference() {
    let m = manifest(&[("run/a", &[("native ir", "x")])]);
    assert!(differences(&m, &m).is_empty());
    assert!(judge(Vec::new(), &[]).is_clean());
}

#[test]
fn entries_and_artifacts_are_compared_one_by_one() {
    let base = manifest(&[
        ("fail/old", &[("native diagnostics", "e")]),
        ("run/a", &[("native ir", "x\ny"), ("hir", "h")]),
    ]);
    let mut head = manifest(&[
        ("run/a", &[("native ir", "x\nz"), ("wasm sha256", "w")]),
        ("run/new", &[("native ir", "n")]),
    ]);
    head.runtimes
        .insert("typhoon_rt.wasm".to_string(), "bb".to_string());
    let found: Vec<(String, Option<String>, Change)> = differences(&base, &head)
        .into_iter()
        .map(|d| (d.entry, d.artifact, d.change))
        .collect();
    let s = |v: &str| v.to_string();
    assert_eq!(
        found,
        [
            (s("fail/old"), None, Change::Removed),
            (s("run/a"), Some(s("hir")), Change::Removed),
            (s("run/a"), Some(s("native ir")), Change::Changed),
            (s("run/a"), Some(s("wasm sha256")), Change::Added),
            (s("run/new"), None, Change::Added),
            (s("runtime"), Some(s("typhoon_rt.wasm")), Change::Changed),
        ]
    );
    let detail = &differences(&base, &head)[2].detail;
    assert_eq!(detail, "line 2: `y` became `z`");
}

#[test]
fn every_difference_must_be_listed_and_every_exception_used() {
    let base = manifest(&[("fail/old", &[]), ("run/a", &[("hir", "h")])]);
    let head = manifest(&[("run/a", &[("hir", "g")]), ("run/new", &[])]);
    let listed = [
        exception("fail/old", None, Change::Removed),
        exception("run/new", None, Change::Added),
        exception("run/a", Some("hir"), Change::Changed),
    ];
    assert!(judge(differences(&base, &head), &listed).is_clean());

    let outcome = judge(differences(&base, &head), &listed[..2]);
    assert!(!outcome.is_clean());
    assert!(report(&outcome, &listed[..2], 2).contains("**unexpected**"));

    let extra = [
        listed.to_vec(),
        vec![exception("run/b", None, Change::Added)],
    ]
    .concat();
    let outcome = judge(differences(&base, &head), &extra);
    assert_eq!(outcome.stale, [3]);
    assert!(!outcome.is_clean());
}
