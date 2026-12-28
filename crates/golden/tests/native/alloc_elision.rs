//! Tests that LLVM uses the allocator attributes on `ty_alloc` and
//! `ty_alloc_atomic` to elide a non-escaping heap allocation, while still
//! leaving the ones that escape in place and keeping the runtime correct under
//! GC pressure (DESIGN §5.1, §5.1.1).

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::build::{clang, output};
use crate::compiler::{Compiler, GC_STRESS};
use crate::proc::{RawRun, run_raw};
use crate::run::{Test, tests};
use crate::scratch::Scratch;

/// How long a program may run.
const LIMIT: Duration = Duration::from_secs(60);

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        atomic_struct_in_a_loop_is_removed_at_o2,
        scanned_struct_in_a_loop_is_removed_at_o2,
        escaping_struct_is_kept_and_survives_gc_stress,
        padded_struct_and_union_variants_are_correct_under_gc_stress,
        empty_struct_allocation_is_safe_under_gc_stress,
    ]
}

fn run(program: &Path) -> RawRun {
    run_raw(&mut Command::new(program), b"", LIMIT)
}

fn run_with_stress(program: &Path, stress: &str) -> RawRun {
    let mut command = Command::new(program);
    command.env(GC_STRESS, stress);
    run_raw(&mut command, b"", LIMIT)
}

/// Builds `source` as `name` in `scratch` with `--keep-temps` so the frontend
/// IR is left beside the binary, runs `clang -O2 -S -emit-llvm` on it, and
/// returns the paths of the binary and the optimized LLVM IR.
fn optimised_ir(cc: &Compiler, name: &str, source: &str, scratch: &Scratch) -> (PathBuf, String) {
    let binary = cc.build_source_with(name, source, scratch.path(), &["--keep-temps"]);
    let ll_in = binary.with_extension("ll");
    let ll_out = binary.with_extension("opt.ll");
    let mut command = clang();
    command.args(["-O2", "-S", "-emit-llvm"]).arg(&ll_in);
    command.arg("-o").arg(&ll_out);
    let out = output(&mut command);
    assert!(
        out.status.success(),
        "clang -O2 failed on {name}:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let ir = std::fs::read_to_string(&ll_out).expect("read optimised IR");
    (binary, ir)
}

/// Every `@ty_alloc` or `@ty_alloc_atomic` call that remains in `ir` after
/// `clang -O2`.
fn allocator_calls(ir: &str) -> Vec<&str> {
    ir.lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("declare") && !trimmed.starts_with(';')
        })
        .filter(|line| line.contains("@ty_alloc(") || line.contains("@ty_alloc_atomic("))
        .collect()
}

/// A loop that builds and reads a short-lived atomic struct (pure scalar
/// fields) once per iteration: `clang -O2` with the allocator attributes must
/// erase every `@ty_alloc_atomic` call from the optimised IR (DESIGN §5.2).
fn atomic_struct_in_a_loop_is_removed_at_o2(cc: &Compiler) {
    let source = "\
struct Pair {
    first: int,
    second: int,
}

fn sum_pairs(n: int) -> int {
    let mut acc: int = 0;
    for i in range(n) {
        let p = Pair(first=i, second=i + 1);
        acc = acc + p.first + p.second;
    }
    return acc;
}

fn main() {
    print(sum_pairs(1000));
}
";
    let scratch = Scratch::new("alloc-elision-atomic");
    let (binary, ir) = optimised_ir(cc, "atomic_loop", source, &scratch);
    let calls = allocator_calls(&ir);
    assert!(
        calls.is_empty(),
        "allocator calls remained after -O2:\n{}",
        calls.join("\n")
    );
    run(&binary).assert_is(0, b"1000000\n", b"");
}

/// A loop that builds and reads a short-lived struct with a pointer field
/// (a `str`): `clang -O2` with the allocator attributes must erase every
/// `@ty_alloc` call from the optimised IR as well.
fn scanned_struct_in_a_loop_is_removed_at_o2(cc: &Compiler) {
    let source = "\
struct Named {
    name: str,
    tag: int,
}

fn count_opens(labels: list<str>) -> int {
    let mut acc: int = 0;
    for label in labels {
        let n = Named(name=label, tag=len(label));
        if n.name.startswith(\"open\") {
            acc = acc + n.tag;
        }
    }
    return acc;
}

fn main() {
    let labels = [\"open-a\", \"close-b\", \"open-c\"];
    print(count_opens(labels));
}
";
    let scratch = Scratch::new("alloc-elision-scanned");
    let (binary, ir) = optimised_ir(cc, "scanned_loop", source, &scratch);
    // The only remaining allocation in this program is for the labels list in
    // `main`, which escapes `count_opens`; the short-lived `Named` must go.
    let calls = allocator_calls(&ir);
    let scanned: Vec<_> = calls
        .iter()
        .filter(|line| line.contains("@ty_alloc("))
        .copied()
        .collect();
    assert_eq!(
        scanned.len(),
        0,
        "scanned allocations remained after -O2:\n{}",
        scanned.join("\n")
    );
    run(&binary).assert_is(0, b"12\n", b"");
}

/// An object kept alive in a list across allocations must still be allocated
/// and must survive GC pressure with poisoning (DESIGN §5.1.1).
fn escaping_struct_is_kept_and_survives_gc_stress(cc: &Compiler) {
    let source = "\
struct Row {
    id: int,
    name: str,
}

fn build_rows(n: int) -> list<Row> {
    let mut rows: list<Row> = [];
    for i in range(n) {
        rows.append(Row(id=i, name=f\"row-{i}\"));
    }
    return rows;
}

fn main() {
    let rows = build_rows(1024);
    print(len(rows), rows[0].name, rows[1023].name);
}
";
    let scratch = Scratch::new("alloc-elision-escaping");
    let (binary, ir) = optimised_ir(cc, "escaping", source, &scratch);
    let scanned: Vec<_> = allocator_calls(&ir)
        .into_iter()
        .filter(|line| line.contains("@ty_alloc("))
        .collect();
    assert!(
        !scanned.is_empty(),
        "escaping `Row` allocation was wrongly elided from the IR"
    );
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress).assert_is(0, b"1024 row-0 row-1023\n", b"");
    }
}

/// A padded struct (an `int` next to a `bool`) and a union with every shape
/// (no fields, one field, two fields including a `str`) all go through the
/// allocator with the new attributes; both `-O0` and `-O2` under GC pressure
/// must produce the right bytes (DESIGN §5.1, §5.2).
fn padded_struct_and_union_variants_are_correct_under_gc_stress(cc: &Compiler) {
    let source = "\
struct Flagged {
    count: int,
    open: bool,
}

union Status {
    Idle
    Running(int)
    Named(str, int)
}

fn describe(s: Status) -> str {
    match s {
        Status.Idle => { return \"idle\"; }
        Status.Running(n) => { return f\"running:{n}\"; }
        Status.Named(name, n) => { return f\"{name}:{n}\"; }
    }
}

fn main() {
    let mut rows: list<Flagged> = [];
    for i in range(256) {
        rows.append(Flagged(count=i, open=i % 2 == 0));
    }
    print(rows[0].count, rows[0].open, rows[255].count, rows[255].open);

    let xs: list<Status> = [Status.Idle, Status.Running(7), Status.Named(\"svc\", 3)];
    let mut parts: list<str> = [];
    for s in xs {
        parts.append(describe(s));
    }
    print(\",\".join(parts));
}
";
    let scratch = Scratch::new("alloc-elision-padded");
    let expected = &b"0 True 255 False\nidle,running:7,svc:3\n"[..];
    for (level, stress) in [("0", ""), ("0", "16,poison"), ("2", ""), ("2", "16,poison")] {
        let name = format!("padded-O{level}");
        let binary = cc.build_source_with(&name, source, scratch.path(), &["-O", level]);
        run_with_stress(&binary, stress).assert_is(0, expected, b"");
    }
}

/// A struct with no fields allocates a single byte; its block must still be
/// kept alive while it is reachable, under GC pressure with poisoning.
fn empty_struct_allocation_is_safe_under_gc_stress(cc: &Compiler) {
    let source = "\
struct Tag {}

fn make_tags(n: int) -> list<Tag> {
    let mut xs: list<Tag> = [];
    for _ in range(n) {
        xs.append(Tag());
    }
    return xs;
}

fn main() {
    let xs = make_tags(2048);
    print(len(xs));
}
";
    let scratch = Scratch::new("alloc-elision-empty");
    let binary = cc.build_source("empty_tag", source, scratch.path());
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress).assert_is(0, b"2048\n", b"");
    }
}
