//! The checks of a `match` allocate only what they pay for (RFC-0008 §4.4
//! #3). The usefulness search, its index and its search for missing values
//! build every list and map they grow as a `Paid` or a `PaidMap`, which
//! only the budget makes and which charge it before they grow
//! (`src/matching/usefulness/budget.rs`). This scan keeps any code under
//! `src/matching` from taking memory another way unnoticed.
//!
//! Every function in `src/matching.rs` and under `src/matching/`, outside
//! the tests, is scanned for the ways Rust code takes memory from the
//! heap: making or growing a `Vec`, a map, a set, a `String` or a box,
//! cloning, collecting, formatting, converting, and the slice methods that
//! copy. So are the functions of `src/bindings.rs` and `src/narrow.rs`
//! that the checks call for each arm or binding: [`CALLEES`]. A function
//! that does so is listed in [`ALLOWED`], with how many times and why what
//! it takes is bounded. A function that is not listed, or does so a
//! different number of times, fails the scan, and so does a listed
//! function that no longer does.
//!
//! The functions that make diagnostics are not scanned: the checks pay
//! for each diagnostic by its size once it is made, wherever it is made
//! (`diagnostic_words` in `src/matching/analysis.rs`), and a diagnostic is
//! at most as large as the declarations it quotes and the source it names.
//! Nor are the arm bodies, which are checked as any block is. The scan
//! finds the usual ways of allocating, not every way: `tests/match_heap.rs`
//! measures the heap itself on the shapes known to stress the checks.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// The ways code takes memory from the heap.
const ALLOCATING: &[&str] = &[
    "Vec::",
    "vec!",
    "HashMap::",
    "HashSet::",
    "BTreeMap::",
    "BTreeSet::",
    "VecDeque::",
    "BinaryHeap::",
    "String::",
    "Box::new",
    "Box::from",
    "Rc::new",
    "Rc::from",
    "Arc::",
    "format!",
    ".to_string()",
    ".to_owned()",
    ".to_vec()",
    ".clone()",
    ".cloned()",
    ".collect",
    ".extend(",
    ".push(",
    ".push_str(",
    ".insert(",
    ".entry(",
    ".append(",
    ".split_off(",
    ".resize(",
    ".reserve(",
    ".reserve_exact(",
    "with_capacity(",
    ".concat()",
    ".join(",
    ".repeat(",
    ".into()",
    "::from(",
    ".sort(",
    ".sort_by(",
    ".sort_by_key(",
    ".sort_by_cached_key(",
    ".or_default()",
    ".or_insert",
    "Default::default",
];

/// The budget itself: the one place a `Paid` or a `PaidMap` takes memory,
/// each time after charging for it, or an empty one, which takes none.
const BUDGET: &str = "the budget, after charging for the room it takes";
/// Checks one arm's pattern, once, against the subject's type.
const PATTERN: &str = "checks one arm's pattern once: in proportion to the pattern";
/// Lowers a `match` that was checked: one test and the bindings per arm,
/// a hidden local per part read more than once.
const LOWERING: &str = "lowers a checked `match`: in proportion to its patterns";
/// Builds or emits the decision tree of a checked `match`: at most
/// `MAX_DECISION_NODES` nodes emitted, and `MAX_DECISION_WORK` units of
/// work (pattern slots copied, and words of literal text numbered or
/// copied) while building it; the widths it measures are one per type it
/// reads, and the numbers it gives literals one per literal pattern of the
/// arms (`src/matching/tree.rs`).
const TREE: &str = "the decision tree: within its limits on nodes and on work";
/// Keeps a value per arm, per binding or per `|` level of one arm, or
/// clones the state before the `match` for each arm, as each branch of an
/// `if` does.
const PER_ARM: &str = "per arm, binding, or `|` an arm nests: in proportion to the source";
/// A diagnostic: at most one per arm or alternative, and the missing
/// patterns. Each is paid for by its size as soon as it is made.
const DIAGNOSTIC: &str = "a diagnostic, paid for by its size as soon as it is made";
/// The text of three missing patterns, each as large as its type: its size
/// is counted first, and it is made when what is left of the budget pays
/// for that. Counting keeps a size per `str` literal in the patterns.
const MISSING: &str = "the missing patterns, made once their size is known to be affordable";
/// A constructor is copied into the two tables of constructors when first
/// met: once per literal of the `match`'s patterns, and per constructor
/// of its types' domains. Only a `str` literal holds anything on the heap,
/// its text, which is paid for, for each copy, before it is copied.
const FIRST_MET: &str = "a constructor copied once, the first time it is met, paid for";

/// Binds the names of an arm's pattern in its scope, and unbinds them after
/// it: in proportion to the source.
const SCOPE: &str = "binds an arm's names in its scope: in proportion to the source";
/// Joins the state one arm leaves into the one kept for the arms before
/// it, over the locals before the `match`: one such state is held at once.
const JOIN: &str = "joins one arm's state into the one kept: in proportion to the locals";
/// Finds the names the arm bodies of a `match` too complex to check might
/// assign: in proportion to the source.
const RECOVER: &str = "the names the unchecked arm bodies assign: in proportion to the source";
/// Counts what lowering a `match` arm by arm emits, only while a test has
/// every `match` lowered so (`src/matching/arm_by_arm.rs`): one entry per
/// `match`, and one statement per arm.
const COUNTING: &str = "a test's count of the arm-by-arm lowering: one entry per `match`";

/// The functions outside `src/matching` that the checks of a `match` call
/// for each arm or binding, by file under `src/`.
const CALLEES: &[(&str, &[&str])] = &[
    (
        "bindings.rs",
        &[
            "bind",
            "restore",
            "join",
            "truncate",
            "assume_assigned",
            "in_scope",
            "push_local",
            "declare_local",
            "declare_hidden",
        ],
    ),
    (
        "narrow.rs",
        &[
            "join",
            "assume_arms_ran",
            "assigned_names",
            "arm_names",
            "target_names",
            "pattern_names",
        ],
    ),
];

/// The functions that allocate other than out of the budget: the file,
/// under `src/`, the function, how many times, and why it is bounded.
const ALLOWED: &[(&str, &str, usize, &str)] = &[
    ("bindings.rs", "bind", 4, SCOPE),
    ("bindings.rs", "declare_hidden", 1, LOWERING),
    ("bindings.rs", "declare_local", 1, SCOPE),
    ("bindings.rs", "join", 1, JOIN),
    ("bindings.rs", "push_local", 2, SCOPE),
    ("bindings.rs", "restore", 1, SCOPE),
    ("matching.rs", "check_arm_bodies", 10, PER_ARM),
    ("matching.rs", "check_arm_patterns", 9, PER_ARM),
    ("matching.rs", "check_match_value", 2, LOWERING),
    ("matching.rs", "declare_pattern_bindings", 1, PER_ARM),
    ("matching.rs", "lower_match", 5, LOWERING),
    ("matching.rs", "store_match", 1, LOWERING),
    ("matching/analysis.rs", "alternatives", 1, PER_ARM),
    ("matching/analysis.rs", "alternatives_of_or", 2, PER_ARM),
    ("matching/analysis.rs", "binding_types", 3, PER_ARM),
    ("matching/analysis.rs", "bindings", 1, PER_ARM),
    ("matching/analysis.rs", "find_unreachable", 3, PER_ARM),
    ("matching/analysis.rs", "non_exhaustive", 3, DIAGNOSTIC),
    ("matching/analysis.rs", "report_too_complex", 1, DIAGNOSTIC),
    ("matching/analysis.rs", "unreachable_arm", 1, DIAGNOSTIC),
    ("matching/arm_by_arm.rs", "arm_by_arm", 1, COUNTING),
    ("matching/arm_by_arm.rs", "lower_counted", 2, COUNTING),
    ("matching/lower.rs", "arm_binds", 3, LOWERING),
    ("matching/lower.rs", "balanced", 3, LOWERING),
    ("matching/lower.rs", "collect_binds", 3, LOWERING),
    ("matching/lower.rs", "ctor_field", 2, LOWERING),
    ("matching/lower.rs", "ctor_field_types", 1, LOWERING),
    ("matching/lower.rs", "ctor_test", 8, LOWERING),
    ("matching/lower.rs", "lower_arms_linear", 7, LOWERING),
    ("matching/lower.rs", "match_done_local", 1, LOWERING),
    ("matching/lower.rs", "match_tag_local", 2, LOWERING),
    ("matching/lower.rs", "pattern_test", 5, LOWERING),
    ("matching/lower.rs", "present_value", 4, LOWERING),
    ("matching/lower/parts.rs", "count_parts", 4, LOWERING),
    ("matching/lower/parts.rs", "field_part", 6, LOWERING),
    ("matching/lower/parts.rs", "hoist", 13, LOWERING),
    ("matching/lower/parts.rs", "hoist_parts", 1, LOWERING),
    ("matching/lower/parts.rs", "part_test", 2, LOWERING),
    ("matching/lower/parts.rs", "plan", 3, LOWERING),
    ("matching/lower/parts.rs", "tag_of", 2, LOWERING),
    ("matching/patterns.rs", "binding_pattern", 4, PATTERN),
    ("matching/patterns.rs", "check_arm_pattern", 1, PATTERN),
    ("matching/patterns.rs", "check_patterns", 1, PATTERN),
    ("matching/patterns.rs", "literal_pattern", 2, PATTERN),
    ("matching/patterns.rs", "named_fields", 9, PATTERN),
    ("matching/patterns.rs", "named_for_tuple", 2, PATTERN),
    ("matching/patterns.rs", "no_payload", 2, PATTERN),
    ("matching/patterns.rs", "none_pattern", 1, PATTERN),
    ("matching/patterns.rs", "or_pattern", 4, PATTERN),
    ("matching/patterns.rs", "pattern_enum", 2, PATTERN),
    ("matching/patterns.rs", "pattern_mismatch", 2, PATTERN),
    ("matching/patterns.rs", "pattern_of", 1, PATTERN),
    ("matching/patterns.rs", "payload_ignored", 2, PATTERN),
    ("matching/patterns.rs", "positional_for_named", 2, PATTERN),
    ("matching/patterns.rs", "result_pattern", 2, PATTERN),
    ("matching/patterns.rs", "shadows_const", 1, PATTERN),
    ("matching/patterns.rs", "tuple_pattern", 3, PATTERN),
    ("matching/patterns.rs", "variant_fields", 4, PATTERN),
    ("matching/patterns.rs", "variant_pattern", 1, PATTERN),
    ("matching/patterns.rs", "wrap_present", 1, PATTERN),
    ("matching/patterns.rs", "wrong_count", 2, PATTERN),
    ("matching/render.rs", "literal", 1, MISSING),
    ("matching/render.rs", "new", 1, MISSING),
    ("matching/render.rs", "quote", 12, MISSING),
    ("matching/render.rs", "render", 2, MISSING),
    ("matching/render.rs", "text", 1, MISSING),
    ("matching/render.rs", "witness", 1, MISSING),
    ("matching/tree.rs", "build", 8, TREE),
    ("matching/tree.rs", "case", 14, TREE),
    ("matching/tree.rs", "copy", 1, TREE),
    ("matching/tree.rs", "expand_or", 4, TREE),
    ("matching/tree.rs", "field", 4, TREE),
    ("matching/tree.rs", "leaf", 2, TREE),
    ("matching/tree.rs", "node", 6, TREE),
    ("matching/tree.rs", "number_literals", 11, TREE),
    ("matching/tree.rs", "split", 11, TREE),
    ("matching/tree/emit.rs", "dispatch", 5, TREE),
    ("matching/tree/emit.rs", "dispatch_if", 1, TREE),
    ("matching/tree/emit.rs", "dispatch_str", 7, TREE),
    ("matching/tree/emit.rs", "emit_leaf", 3, TREE),
    ("matching/tree/emit.rs", "emit_test", 6, TREE),
    ("matching/tree/emit.rs", "emit_tree", 16, TREE),
    ("matching/tree/emit.rs", "switch_value", 1, TREE),
    ("matching/tree/emit.rs", "value", 1, TREE),
    ("matching/usefulness.rs", "ctor", 2, FIRST_MET),
    ("matching/usefulness/budget.rs", "add", 1, BUDGET),
    ("matching/usefulness/budget.rs", "copy", 1, BUDGET),
    ("matching/usefulness/budget.rs", "list", 1, BUDGET),
    ("matching/usefulness/budget.rs", "map", 1, BUDGET),
    ("matching/usefulness/budget.rs", "new", 1, BUDGET),
    ("matching/usefulness/budget.rs", "put", 2, BUDGET),
    ("matching/usefulness/budget.rs", "room", 1, BUDGET),
    ("matching/usefulness/budget.rs", "split_last", 2, BUDGET),
    ("narrow.rs", "assume_arms_ran", 2, RECOVER),
    ("narrow.rs", "join", 1, JOIN),
    ("narrow.rs", "pattern_names", 1, RECOVER),
    ("narrow.rs", "target_names", 3, RECOVER),
];

/// The Rust files of `src/matching.rs` and `src/matching/`, outside the
/// tests, by their path under `src/`.
fn sources(src: &Path) -> Vec<(String, PathBuf)> {
    let mut found = vec![("matching.rs".to_string(), src.join("matching.rs"))];
    let mut dirs = vec![src.join("matching")];
    while let Some(dir) = dirs.pop() {
        let entries = fs::read_dir(&dir).unwrap_or_else(|err| panic!("{}: {err}", dir.display()));
        for entry in entries {
            let path = entry
                .unwrap_or_else(|err| panic!("{}: {err}", dir.display()))
                .path();
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                if name != "tests" {
                    dirs.push(path);
                }
            } else if name.ends_with(".rs") && name != "tests.rs" {
                let rel = path
                    .strip_prefix(src)
                    .map(|rel| rel.to_string_lossy().replace('\\', "/"))
                    .unwrap_or_default();
                found.push((rel, path));
            }
        }
    }
    found.sort();
    found
}

/// The name of the function `code` begins, if it begins one, with any
/// visibility.
fn fn_name(code: &str) -> Option<&str> {
    let mut code = code.trim_start();
    if let Some(rest) = code.strip_prefix("pub") {
        code = match rest.strip_prefix('(') {
            Some(scope) => scope.split_once(") ").map_or("", |(_, rest)| rest),
            None => rest.trim_start(),
        };
    }
    let rest = code.strip_prefix("fn ")?;
    let end = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_'))
        .unwrap_or(rest.len());
    Some(&rest[..end])
}

/// How many times each function of `text` takes memory from the heap, by
/// name; outside any function, by the empty name. Comments are skipped,
/// and an item that starts at the margin ends the function before it.
fn allocations(text: &str) -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    let mut current = String::new();
    for line in text.lines() {
        let code = line.split("//").next().unwrap_or("");
        if code.starts_with(|c: char| c.is_alphabetic() || c == '#') {
            current.clear();
        }
        if let Some(name) = fn_name(code) {
            current = name.to_string();
        }
        let count: usize = ALLOCATING
            .iter()
            .map(|token| code.matches(token).count())
            .sum();
        if count > 0 {
            *found.entry(current.clone()).or_insert(0) += count;
        }
    }
    found
}

#[test]
fn the_checks_of_a_match_allocate_only_what_they_pay_for() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut found = BTreeMap::new();
    for (rel, path) in sources(&src) {
        let text = fs::read_to_string(&path).unwrap_or_else(|err| panic!("{rel}: {err}"));
        for (function, count) in allocations(&text) {
            found.insert((rel.clone(), function), count);
        }
    }
    for &(file, functions) in CALLEES {
        let text = fs::read_to_string(src.join(file)).unwrap_or_else(|err| panic!("{file}: {err}"));
        let defined: Vec<&str> = text
            .lines()
            .filter_map(|line| fn_name(line.split("//").next().unwrap_or("")))
            .collect();
        let counts = allocations(&text);
        for &function in functions {
            assert!(
                defined.contains(&function),
                "{file} has no function `{function}`"
            );
            if let Some(&count) = counts.get(function) {
                found.insert((file.to_string(), function.to_string()), count);
            }
        }
    }
    let allowed: BTreeMap<(String, String), usize> = ALLOWED
        .iter()
        .map(|&(file, function, count, _)| ((file.to_string(), function.to_string()), count))
        .collect();
    let mut wrong = Vec::new();
    for ((file, function), count) in &found {
        match allowed.get(&(file.clone(), function.clone())) {
            Some(listed) if listed == count => {}
            Some(listed) => wrong.push(format!(
                "{file} `{function}` allocates {count} times, listed as {listed}"
            )),
            None => wrong.push(format!(
                "{file} `{function}` allocates {count} times and is not listed"
            )),
        }
    }
    for (file, function) in allowed.keys() {
        if !found.contains_key(&(file.clone(), function.clone())) {
            wrong.push(format!(
                "{file} `{function}` is listed but allocates nothing"
            ));
        }
    }
    assert!(
        wrong.is_empty(),
        "allocations under src/matching other than out of the budget, each \
         to go through `Paid` or `PaidMap` or be listed with why it is \
         bounded:\n{}",
        wrong.join("\n")
    );
}

#[test]
fn the_budget_is_charged_in_one_place() {
    // Work is counted only by `Budget::charge`: no other function under
    // `src/matching` adds to what is spent.
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for (rel, path) in sources(&src) {
        let text = fs::read_to_string(&path).unwrap_or_else(|err| panic!("{rel}: {err}"));
        let mut current = String::new();
        for line in text.lines() {
            let code = line.split("//").next().unwrap_or("");
            if let Some(name) = fn_name(code) {
                current = name.to_string();
            }
            if code.contains("spent =") || code.contains("spent +=") {
                assert_eq!(
                    (rel.as_str(), current.as_str()),
                    ("matching/usefulness/budget.rs", "charge"),
                    "work counted outside `Budget::charge`: {line}"
                );
            }
        }
    }
}
