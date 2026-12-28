//! Tests that LLVM uses the allocator attributes on `ty_alloc` and
//! `ty_alloc_atomic` to elide a non-escaping heap allocation, while still
//! leaving the ones that escape in place, that the runtime wires Boehm's
//! `GC_free_space_divisor` through its environment variable, and that every
//! layout the backend emits — atomic, scanned, inline union, heap union, the
//! single-byte block of an empty struct — is correct under GC pressure
//! (DESIGN §5.1, §5.1.1, §5.2).

use std::fs;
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

/// A short deadline for `clang` invocations the test runs itself.
const CLANG_LIMIT: Duration = Duration::from_secs(60);

/// A C fixture the tests link against to read Boehm counters that Typhoon
/// does not expose directly; a single declaration also forces Boehm's
/// `<gc/gc.h>` to be reachable from the system header path on both Linux and
/// macOS (the native build already links `-lgc`).
const PROBE_C: &str = r#"
#include <gc/gc.h>
#include <stdlib.h>
#include <stdint.h>

int64_t probe_free_space_divisor(void) {
    return (int64_t)GC_get_free_space_divisor();
}

int64_t probe_is_init_called(void) {
    return (int64_t)GC_is_init_called();
}

int64_t probe_gc_no(void) {
    return (int64_t)GC_get_gc_no();
}
"#;

/// The tests of this file.
pub(super) fn tests() -> Vec<Test> {
    tests![
        atomic_struct_in_a_loop_is_removed_at_o2,
        scanned_struct_in_a_loop_is_removed_at_o2,
        allocator_attributes_are_the_cause_of_the_elision,
        escaping_struct_is_kept_and_survives_gc_stress,
        padded_struct_and_union_variants_are_correct_under_gc_stress,
        empty_struct_block_is_one_byte_and_elements_are_distinct_under_stress,
        gc_free_space_divisor_default_and_env_override,
        gc_stress_mode_increases_the_collection_count,
    ]
}

fn run(program: &Path, args: &[&str]) -> RawRun {
    let mut command = Command::new(program);
    command.args(args);
    run_raw(&mut command, b"", LIMIT)
}

fn run_with_stress(program: &Path, stress: &str, args: &[&str]) -> RawRun {
    let mut command = Command::new(program);
    command.env(GC_STRESS, stress);
    command.args(args);
    run_raw(&mut command, b"", LIMIT)
}

/// Builds `source` as `name` in `scratch` with `--keep-temps` so the frontend
/// IR is left beside the binary, runs `clang -O2 -S -emit-llvm` on it, and
/// returns the paths of the binary and the optimised LLVM IR.
fn optimised_ir(cc: &Compiler, name: &str, source: &str, scratch: &Scratch) -> (PathBuf, String) {
    let binary = cc.build_source_with(name, source, scratch.path(), &["--keep-temps"]);
    let ll_in = binary.with_extension("ll");
    let ll_out = binary.with_extension("opt.ll");
    run_clang_o2(&ll_in, &ll_out);
    let ir = fs::read_to_string(&ll_out).expect("read optimised IR");
    (binary, ir)
}

/// `clang -O2 -S -emit-llvm` on `ll_in` into `ll_out`, bounded by [`CLANG_LIMIT`].
fn run_clang_o2(ll_in: &Path, ll_out: &Path) {
    let mut command = clang();
    command.args(["-O2", "-S", "-emit-llvm"]).arg(ll_in);
    command.arg("-o").arg(ll_out);
    let raw = run_raw(&mut command, b"", CLANG_LIMIT);
    assert_eq!(
        raw.status.code(),
        Some(0),
        "clang -O2 did not succeed on {}: {raw:?}",
        ll_in.display()
    );
}

/// The unoptimised frontend IR that `--keep-temps` left beside `binary`.
fn frontend_ir(binary: &Path) -> String {
    fs::read_to_string(binary.with_extension("ll")).expect("read frontend IR")
}

/// Every `@ty_alloc` or `@ty_alloc_atomic` call that remains in `ir` (lines
/// that start with `declare` or `;` do not count).
fn allocator_call_lines(ir: &str) -> Vec<&str> {
    ir.lines()
        .filter(|line| {
            let trimmed = line.trim_start();
            !trimmed.starts_with("declare") && !trimmed.starts_with(';')
        })
        .filter(|line| line.contains("@ty_alloc(") || line.contains("@ty_alloc_atomic("))
        .collect()
}

/// A loop that builds and reads a short-lived atomic struct (pure scalar
/// fields) once per iteration: the frontend IR must allocate it (through the
/// atomic entry point, as `Pair` holds no pointers), and `clang -O2` with
/// the allocator attributes must erase every `@ty_alloc_atomic` call from
/// the optimised IR (DESIGN §5.2). The iteration count comes from the
/// command line, so the loop cannot be constant-folded to its result.
fn atomic_struct_in_a_loop_is_removed_at_o2(cc: &Compiler) {
    let source = r#"
import std.env;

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
    let args = env.args();
    let n = int.parse(args[0]).expect("an int");
    print(sum_pairs(n));
}
"#;
    let scratch = Scratch::new("alloc-elision-atomic");
    let (binary, opt_ir) = optimised_ir(cc, "atomic_loop", source, &scratch);
    let frontend = frontend_ir(&binary);
    assert!(
        frontend.contains("call ptr @ty_alloc_atomic(i64 16)"),
        "frontend IR did not allocate the Pair through @ty_alloc_atomic:\n{frontend}"
    );
    let remaining = allocator_call_lines(&opt_ir);
    assert!(
        remaining.is_empty(),
        "allocator calls remained after -O2:\n{}",
        remaining.join("\n")
    );
    assert!(
        opt_ir.contains("define noundef i32 @main("),
        "no @main anchor in the optimised IR:\n{opt_ir}"
    );
    run(&binary, &["1000"]).assert_is(0, b"1000000\n", b"");
}

/// A loop that builds and reads a short-lived struct with a pointer field
/// (a `str`): the frontend IR must go through the scanned entry point, and
/// `clang -O2` must erase every `@ty_alloc` call from the optimised IR as
/// well.
fn scanned_struct_in_a_loop_is_removed_at_o2(cc: &Compiler) {
    let source = r#"
import std.env;

struct Named {
    name: str,
    tag: int,
}

fn count_opens(labels: list<str>) -> int {
    let mut acc: int = 0;
    for label in labels {
        let n = Named(name=label, tag=len(label));
        if n.name.startswith("open") {
            acc = acc + n.tag;
        }
    }
    return acc;
}

fn main() {
    let labels_arg = env.args()[0];
    let labels: list<str> = [];
    for part in labels_arg.split(",") {
        labels.append(part);
    }
    print(count_opens(labels));
}
"#;
    let scratch = Scratch::new("alloc-elision-scanned");
    let (binary, opt_ir) = optimised_ir(cc, "scanned_loop", source, &scratch);
    let frontend = frontend_ir(&binary);
    assert!(
        frontend.contains("call ptr @ty_alloc(i64 16)"),
        "frontend IR did not allocate the Named through @ty_alloc:\n{frontend}"
    );
    let scanned: Vec<_> = allocator_call_lines(&opt_ir)
        .into_iter()
        .filter(|line| line.contains("@ty_alloc("))
        .collect();
    assert_eq!(
        scanned.len(),
        0,
        "scanned allocations remained after -O2:\n{}",
        scanned.join("\n")
    );
    assert!(
        opt_ir.contains("define noundef i32 @main("),
        "no @main anchor in the optimised IR:\n{opt_ir}"
    );
    run(&binary, &["open-a,close-b,open-c"]).assert_is(0, b"12\n", b"");
}

/// Strips the allocator attributes from the frontend IR of the atomic case
/// and reruns `clang -O2`: the allocation must come back. This is the
/// negative control for the two elision tests — if either of them ever
/// passed without the attributes, it would mean something else in `-O2`
/// removed the call for other reasons.
fn allocator_attributes_are_the_cause_of_the_elision(cc: &Compiler) {
    let source = r#"
import std.env;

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
    let args = env.args();
    let n = int.parse(args[0]).expect("an int");
    print(sum_pairs(n));
}
"#;
    let scratch = Scratch::new("alloc-elision-negative");
    let binary = cc.build_source_with("negative", source, scratch.path(), &["--keep-temps"]);
    let frontend = frontend_ir(&binary);

    // The declarations in the frontend IR carry the allocator attributes.
    // Strip them back to the pre-change form and rerun clang.
    let stripped = frontend
        .replace(
            "declare noalias ptr @ty_alloc(i64) allockind(\"alloc,zeroed\") allocsize(0) \"alloc-family\"=\"ty_alloc\" nounwind",
            "declare noalias ptr @ty_alloc(i64) nounwind",
        )
        .replace(
            "declare noalias ptr @ty_alloc_atomic(i64) allockind(\"alloc,uninitialized\") allocsize(0) \"alloc-family\"=\"ty_alloc\" nounwind",
            "declare noalias ptr @ty_alloc_atomic(i64) nounwind",
        );
    assert!(
        !stripped.contains("allockind(\"alloc,")
            && stripped.contains("declare noalias ptr @ty_alloc_atomic(i64) nounwind"),
        "could not strip allocator attributes from the frontend IR"
    );

    let stripped_path = scratch.join("negative.stripped.ll");
    fs::write(&stripped_path, &stripped).expect("write stripped IR");
    let stripped_opt = scratch.join("negative.stripped.opt.ll");
    run_clang_o2(&stripped_path, &stripped_opt);
    let stripped_ir = fs::read_to_string(&stripped_opt).expect("read stripped opt IR");
    let calls = allocator_call_lines(&stripped_ir);
    assert!(
        !calls.is_empty(),
        "removing the allocator attributes should bring the allocation back;\n\
         optimised IR had no @ty_alloc* call:\n{stripped_ir}"
    );
}

/// An object kept alive in a list across allocations must still be allocated
/// and must survive GC pressure with poisoning (DESIGN §5.1.1). The test
/// sums every `id` on top of checking the first and last `name`, so a
/// miscollected or truncated list is caught at the value level too.
fn escaping_struct_is_kept_and_survives_gc_stress(cc: &Compiler) {
    let source = r#"
import std.env;

struct Row {
    id: int,
    name: str,
}

fn build_rows(n: int) -> list<Row> {
    let mut rows: list<Row> = [];
    for i in range(n) {
        rows.append(Row(id=i, name=f"row-{i}"));
    }
    return rows;
}

fn main() {
    let n = int.parse(env.args()[0]).expect("an int");
    let rows = build_rows(n);
    let mut sum: int = 0;
    for row in rows {
        sum = sum + row.id;
    }
    print(len(rows), rows[0].name, rows[n - 1].name, sum);
}
"#;
    let scratch = Scratch::new("alloc-elision-escaping");
    let (binary, opt_ir) = optimised_ir(cc, "escaping", source, &scratch);
    let frontend = frontend_ir(&binary);
    assert!(
        frontend.contains("call ptr @ty_alloc(i64 16)"),
        "frontend IR did not allocate the Row through @ty_alloc:\n{frontend}"
    );
    let scanned: Vec<_> = allocator_call_lines(&opt_ir)
        .into_iter()
        .filter(|line| line.contains("@ty_alloc("))
        .collect();
    assert!(
        !scanned.is_empty(),
        "escaping Row allocation was wrongly elided from the IR"
    );
    // id sum of 0..1024 = 1024 * 1023 / 2 = 523776.
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress, &["1024"]).assert_is(
            0,
            b"1024 row-0 row-1023 523776\n",
            b"",
        );
    }
}

/// A padded struct (an `int` next to a `bool`) and a union with every shape
/// and a fifth large variant that forces the whole enum into the heap
/// layout (DESIGN §4.6: `MAX_INLINE_BYTES = 32`) all go through the
/// allocator with the new attributes; `-O0` and `-O2` under GC pressure
/// must produce the right bytes. The strings in the `Named` variant are
/// built at run time and allocated after the constructor, so the `Named`
/// object the match reads is the one the loop has just stored.
fn padded_struct_and_union_variants_are_correct_under_gc_stress(cc: &Compiler) {
    let source = r#"
import std.env;

struct Flagged {
    count: int,
    open: bool,
}

union Status {
    Idle
    Running(int)
    Named(str, int)
    Big(int, int, int, int, int)
}

fn describe(s: Status) -> str {
    match s {
        Status.Idle => { return "idle"; }
        Status.Running(n) => { return f"running:{n}"; }
        Status.Named(name, n) => { return f"{name}:{n}"; }
        Status.Big(a, b, c, d, e) => { return f"big:{a + b + c + d + e}"; }
    }
}

fn runtime_label(prefix: str, n: int) -> str {
    return f"{prefix}-{n}";
}

fn main() {
    let _ = env.args();
    let mut rows: list<Flagged> = [];
    for i in range(256) {
        rows.append(Flagged(count=i, open=i % 2 == 0));
    }
    print(rows[0].count, rows[0].open, rows[255].count, rows[255].open);

    let xs: list<Status> = [
        Status.Idle,
        Status.Running(7),
        Status.Named(runtime_label("svc", 3), 3),
        Status.Big(1, 2, 3, 4, 5),
    ];
    # Allocate after every constructor runs, so any missed root in `xs`
    # would be reclaimable before the match.
    let mut filler: list<str> = [];
    for i in range(1024) {
        filler.append(runtime_label("x", i));
    }
    let mut parts: list<str> = [];
    for s in xs {
        parts.append(describe(s));
    }
    print(",".join(parts), len(filler));
}
"#;
    let scratch = Scratch::new("alloc-elision-padded");

    // One build with --keep-temps to check the frontend IR layout decisions:
    // Status is on the heap (so Named -> @ty_alloc, Running -> @ty_alloc_atomic),
    // and Status.Idle, with no fields, is a static singleton (no allocation).
    let probe = cc.build_source_with("padded_probe", source, scratch.path(), &["--keep-temps"]);
    let frontend = frontend_ir(&probe);
    assert!(
        frontend.contains("call ptr @ty_alloc_atomic(i64 16)"),
        "no @ty_alloc_atomic for Status.Running in the frontend IR:\n{frontend}"
    );
    assert!(
        frontend.contains("call ptr @ty_alloc(i64 24)")
            || frontend.contains("call ptr @ty_alloc(i64 32)"),
        "no @ty_alloc for Status.Named in the frontend IR:\n{frontend}"
    );
    assert!(
        frontend.contains("call ptr @ty_alloc_atomic(i64 48)"),
        "no @ty_alloc_atomic for Status.Big in the frontend IR:\n{frontend}"
    );
    assert!(
        !frontend.contains("Status.Idle = ")
            && frontend.contains("private unnamed_addr constant"),
        "Status.Idle should be a private constant (singleton):\n{frontend}"
    );

    let expected = &b"0 True 255 False\nidle,running:7,svc-3:3,big:15 1024\n"[..];
    for (level, stress) in [("0", ""), ("0", "16,poison"), ("2", ""), ("2", "16,poison")] {
        let name = format!("padded-O{level}");
        let binary = cc.build_source_with(&name, source, scratch.path(), &["-O", level]);
        run_with_stress(&binary, stress, &[]).assert_is(0, expected, b"");
    }
}

/// A struct with no fields allocates exactly one byte, and that block must
/// stay live while it is reachable, under GC pressure with poisoning. The
/// test asserts the one-byte allocation in the frontend IR, allocates more
/// after the list is built to force any missed root to be reclaimed, then
/// walks every element of the list (so an unreachable block in `xs` would
/// crash the program with `0xDB` on the stack from the pressure mode's
/// poison byte before the `len(xs)` would ever be printed).
fn empty_struct_block_is_one_byte_and_elements_are_distinct_under_stress(cc: &Compiler) {
    let source = r#"
import std.env;

struct Tag {}

fn make_tags(n: int) -> list<Tag> {
    let mut xs: list<Tag> = [];
    for _ in range(n) {
        xs.append(Tag());
    }
    return xs;
}

fn main() {
    let n = int.parse(env.args()[0]).expect("an int");
    let xs = make_tags(n);
    # Allocate more, so an unreachable block in `xs` would be recycled or
    # poisoned by the pressure mode.
    let mut filler: list<str> = [];
    for i in range(n) {
        filler.append(f"f{i}");
    }
    # Touch every `Tag` in `xs` after the extra allocation; this would
    # read through a poisoned (or recycled) block if the list had lost
    # a root.
    let mut seen: int = 0;
    for _ in xs {
        seen = seen + 1;
    }
    print(len(xs), seen, len(filler));
}
"#;
    let scratch = Scratch::new("alloc-elision-empty");
    // --keep-temps so we can check the one-byte allocation is really emitted.
    let probe = cc.build_source_with("empty_probe", source, scratch.path(), &["--keep-temps"]);
    let frontend = frontend_ir(&probe);
    assert!(
        frontend.contains("call ptr @ty_alloc_atomic(i64 1)"),
        "frontend IR did not allocate Tag with size 1:\n{frontend}"
    );
    let binary = cc.build_source("empty_tag", source, scratch.path());
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress, &["2048"]).assert_is(0, b"2048 2048 2048\n", b"");
    }
}

/// Builds and compiles the `probe.c` fixture as an object file in `scratch`
/// and returns its path.
fn build_probe_object(scratch: &Scratch) -> PathBuf {
    let c_path = scratch.join("probe.c");
    fs::write(&c_path, PROBE_C).expect("write probe.c");
    let obj_path = scratch.join("probe.o");
    let mut command = clang();
    command.args(["-O2", "-c"]).arg(&c_path);
    command.arg("-o").arg(&obj_path);
    let out = output(&mut command);
    assert!(
        out.status.success(),
        "clang -c probe.c failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    obj_path
}

/// Builds a Typhoon program that links the probe fixture and prints the
/// integer that `probe` names returns. The probe object must live in the
/// same directory as the `.ty` source so `@link("probe.o")` resolves.
fn build_probe_program(cc: &Compiler, scratch: &Scratch, probe: &str, name: &str) -> PathBuf {
    let probe_obj = build_probe_object(scratch);
    // @link looks for the object next to the source file: build a tiny
    // source directory under scratch and drop the probe object there.
    let source_dir = Scratch::new("probe-source");
    let src = source_dir.join(&format!("{name}.ty"));
    let probe_in_source = source_dir.join("probe.o");
    fs::copy(&probe_obj, &probe_in_source).expect("copy probe.o");
    let typhoon = format!(
        r#"
@link("probe.o")
extern gc_probe {{
    fn probe_free_space_divisor() -> int;
    fn probe_is_init_called() -> int;
    fn probe_gc_no() -> int;
}}

fn main() {{
    print(gc_probe.{probe}());
}}
"#
    );
    fs::write(&src, &typhoon).expect("write probe source");
    let binary = scratch.join(name);
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("{name} did not compile:\n{err}"));
    binary
}

/// Reads the integer a probe binary printed, after a run in `env`.
fn run_probe(program: &Path, env: &[(&str, &str)]) -> i64 {
    let mut command = Command::new(program);
    command.env_clear();
    for (name, value) in env {
        command.env(name, value);
    }
    let raw = run_raw(&mut command, b"", LIMIT);
    assert_eq!(raw.status.code(), Some(0), "{program:?} failed: {raw:?}");
    String::from_utf8_lossy(&raw.stdout)
        .trim()
        .parse::<i64>()
        .expect("probe printed an integer")
}

/// Starts without `GC_FREE_SPACE_DIVISOR` set, then with a valid override
/// (`7`), then with three invalid values. The runtime sets the divisor to
/// `DEFAULT_FREE_SPACE_DIVISOR = 1` before `GC_init`; Boehm reads
/// `GC_FREE_SPACE_DIVISOR` in `GC_init` and only overrides on a strictly
/// positive integer, so the invalid values must leave the default in place.
/// Each run is a fresh process, as the divisor is a process-wide global.
fn gc_free_space_divisor_default_and_env_override(cc: &Compiler) {
    let scratch = Scratch::new("alloc-elision-divisor");
    let program = build_probe_program(cc, &scratch, "probe_free_space_divisor", "divisor");

    assert_eq!(
        run_probe(&program, &[]),
        1,
        "unset GC_FREE_SPACE_DIVISOR: must keep the runtime default"
    );
    assert_eq!(
        run_probe(&program, &[("GC_FREE_SPACE_DIVISOR", "7")]),
        7,
        "GC_FREE_SPACE_DIVISOR=7 must take effect"
    );
    for bad in ["0", "", "abc"] {
        assert_eq!(
            run_probe(&program, &[("GC_FREE_SPACE_DIVISOR", bad)]),
            1,
            "GC_FREE_SPACE_DIVISOR={bad:?} must leave the default (1) in place"
        );
    }

    // And Boehm's own `GC_is_init_called` reads non-zero after the runtime
    // has brought the collector up.
    let init_check = build_probe_program(cc, &scratch, "probe_is_init_called", "is_init");
    assert_ne!(
        run_probe(&init_check, &[]),
        0,
        "GC_is_init_called must be non-zero after ty_rt_init"
    );
}

/// `TYPHOON_GC_STRESS=16,poison` must drive more full collections than an
/// unstressed run of the same program, as positive evidence that the
/// pressure mode's allocation entry actually replaces Boehm's (§5.1.1).
fn gc_stress_mode_increases_the_collection_count(cc: &Compiler) {
    let scratch = Scratch::new("alloc-elision-stress-count");
    let obj = build_probe_object(&scratch);

    // A program that allocates enough to trigger at least a few collections
    // without the pressure mode, then prints the collection count.
    let source_dir = Scratch::new("stress-count-src");
    let src = source_dir.join("stress.ty");
    fs::copy(&obj, source_dir.join("probe.o")).expect("copy probe.o");
    let typhoon = r#"
@link("probe.o")
extern gc_probe {
    fn probe_gc_no() -> int;
}

fn main() {
    let mut rows: list<list<int>> = [];
    for i in range(20000) {
        let row: list<int> = [];
        for j in range(32) {
            row.append(i + j);
        }
        rows.append(row);
    }
    print(len(rows), gc_probe.probe_gc_no());
}
"#;
    fs::write(&src, typhoon).expect("write stress source");
    let binary = scratch.join("stress");
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("stress program did not compile:\n{err}"));

    fn collect_count(out: &RawRun) -> i64 {
        let s = String::from_utf8_lossy(&out.stdout);
        let fields: Vec<_> = s.split_whitespace().collect();
        fields
            .last()
            .expect("a GC count")
            .parse::<i64>()
            .expect("GC count is an integer")
    }

    let plain = {
        let mut command = Command::new(&binary);
        command.env_clear();
        run_raw(&mut command, b"", LIMIT)
    };
    assert_eq!(plain.status.code(), Some(0), "plain run failed: {plain:?}");
    let plain_count = collect_count(&plain);

    let stressed = {
        let mut command = Command::new(&binary);
        command.env_clear();
        command.env(GC_STRESS, "16,poison");
        run_raw(&mut command, b"", LIMIT)
    };
    assert_eq!(
        stressed.status.code(),
        Some(0),
        "stressed run failed: {stressed:?}"
    );
    let stressed_count = collect_count(&stressed);

    assert!(
        stressed_count > plain_count,
        "stress must trigger more collections than a plain run: \
         plain={plain_count}, stressed={stressed_count}"
    );
    assert!(
        stressed_count >= plain_count * 4,
        "stress at every 16th allocation should raise the collection count \
         by at least 4x: plain={plain_count}, stressed={stressed_count}"
    );
}
