//! Tests that LLVM uses the allocator attributes on `ty_alloc` and
//! `ty_alloc_atomic` to elide a non-escaping heap allocation, while still
//! leaving the ones that escape in place, that the runtime wires Boehm's
//! `GC_free_space_divisor` through its environment variable, and that every
//! layout the backend emits — atomic, scanned, heap union with every shape
//! (including a static singleton for an empty variant), the single-byte
//! block of an empty struct, and a one-byte scalar struct whose value
//! survives GC pressure — is correct (DESIGN §5.1, §5.1.1, §5.2).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::build::clang;
use crate::compiler::{Compiler, GC_STRESS};
use crate::proc::{RawRun, run_raw};
use crate::run::{Test, tests};
use crate::scratch::Scratch;

/// How long a program may run.
const LIMIT: Duration = Duration::from_secs(60);

/// A short deadline for `clang` invocations the test runs itself.
const CLANG_LIMIT: Duration = Duration::from_secs(60);

/// A C fixture the tests link against to read Boehm counters that Typhoon
/// does not expose directly. It carries plain `extern` declarations, not
/// `#include <gc/gc.h>`: the Boehm header is in a search path on Linux but
/// not on macOS by default, where the runtime is still linked through the
/// Homebrew archive. Only the C ABI of the three symbols matters here.
const PROBE_C: &str = r#"
#include <stdint.h>

extern unsigned long GC_get_free_space_divisor(void);
extern int GC_is_init_called(void);
extern unsigned long GC_get_gc_no(void);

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
        heap_union_variants_match_the_backend_layout_under_gc_stress,
        empty_struct_allocates_exactly_one_byte,
        one_byte_sentinel_struct_survives_gc_stress,
        gc_free_space_divisor_default_and_env_override,
        gc_stress_mode_drives_many_more_collections,
    ]
}

fn run_args(program: &Path, args: &[&str]) -> RawRun {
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

/// `clang -O2 -c` on `c_path` into `obj_path`, bounded by [`CLANG_LIMIT`].
fn run_clang_compile_c(c_path: &Path, obj_path: &Path) {
    let mut command = clang();
    command.args(["-O2", "-c"]).arg(c_path);
    command.arg("-o").arg(obj_path);
    let raw = run_raw(&mut command, b"", CLANG_LIMIT);
    assert_eq!(
        raw.status.code(),
        Some(0),
        "clang -c did not succeed on {}: {raw:?}",
        c_path.display()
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
            let t = line.trim_start();
            !t.starts_with("declare") && !t.starts_with(';')
        })
        .filter(|line| line.contains("@ty_alloc(") || line.contains("@ty_alloc_atomic("))
        .collect()
}

/// Whether `ir` defines `@main`, independent of the LLVM attribute string
/// (which varies between toolchain versions and host targets).
fn has_main_definition(ir: &str) -> bool {
    ir.lines()
        .any(|line| line.starts_with("define ") && line.contains(" @main("))
}

/// Whether a `call ptr @{family}(i64 {size})` in `ir` is directly followed
/// by a `store i32 {tag}` into the same SSA pointer: the backend's heap
/// variant construction stores the tag immediately after the allocation.
///
/// The pointer match looks for `, ptr {ssa},` so `%t1` cannot be mistaken
/// for `%t10` or any other register that shares the same prefix.
fn allocates_heap_variant(ir: &str, atomic: bool, size: u32, tag: u32) -> bool {
    let family = if atomic {
        "ty_alloc_atomic"
    } else {
        "ty_alloc"
    };
    let call = format!("call ptr @{family}(i64 {size})");
    let lines: Vec<&str> = ir.lines().collect();
    for (i, line) in lines.iter().enumerate() {
        let Some(hit) = line.find(&call) else {
            continue;
        };
        let before = line[..hit].trim_end();
        let Some(eq) = before.rfind('=') else {
            continue;
        };
        let ssa = before[..eq].trim();
        let store = format!("store i32 {tag}, ptr {ssa},");
        if lines.get(i + 1).is_some_and(|next| next.contains(&store)) {
            return true;
        }
    }
    false
}

/// A loop that builds and reads a short-lived atomic struct (pure scalar
/// fields) once per iteration: the frontend IR allocates it through the
/// atomic entry point, and `clang -O2` with the allocator attributes must
/// erase both `@ty_alloc` and `@ty_alloc_atomic` calls from the optimised
/// IR (DESIGN §5.2). The iteration count comes from the command line, so
/// the loop cannot be constant-folded.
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
        "frontend IR did not allocate Pair through @ty_alloc_atomic:\n{frontend}"
    );
    let remaining = allocator_call_lines(&opt_ir);
    assert!(
        remaining.is_empty(),
        "allocator calls remained after -O2 (expected both families gone):\n{}",
        remaining.join("\n")
    );
    assert!(
        has_main_definition(&opt_ir),
        "no @main definition in the optimised IR:\n{opt_ir}"
    );
    run_args(&binary, &["1000"]).assert_is(0, b"1000000\n", b"");
}

/// A loop that builds and reads a short-lived struct with a pointer field
/// (a `str`): the frontend IR goes through the scanned entry point, and
/// `clang -O2` must erase both `@ty_alloc` and `@ty_alloc_atomic` calls
/// from the optimised IR.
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
        "frontend IR did not allocate Named through @ty_alloc:\n{frontend}"
    );
    let remaining = allocator_call_lines(&opt_ir);
    assert!(
        remaining.is_empty(),
        "allocator calls remained after -O2 (expected both families gone):\n{}",
        remaining.join("\n")
    );
    assert!(
        has_main_definition(&opt_ir),
        "no @main definition in the optimised IR:\n{opt_ir}"
    );
    run_args(&binary, &["open-a,close-b,open-c"]).assert_is(0, b"12\n", b"");
}

/// Strips the allocator attributes from the frontend IR of both elision
/// cases and reruns `clang -O2`: the allocation must come back in each one.
/// This is the negative control for the two elision tests — without it,
/// each of them passing would still be consistent with some other `-O2`
/// pass removing the call for an unrelated reason.
fn allocator_attributes_are_the_cause_of_the_elision(cc: &Compiler) {
    let atomic = r#"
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
    let n = int.parse(env.args()[0]).expect("an int");
    print(sum_pairs(n));
}
"#;
    let scanned = r#"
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
    let labels: list<str> = [];
    for part in env.args()[0].split(",") {
        labels.append(part);
    }
    print(count_opens(labels));
}
"#;
    let scratch = Scratch::new("alloc-elision-negative");
    strip_and_check(cc, &scratch, "neg_atomic", atomic, "@ty_alloc_atomic(");
    strip_and_check(cc, &scratch, "neg_scanned", scanned, "@ty_alloc(");
}

/// Builds `source` under `name`, strips the new allocator attributes from
/// its frontend IR, reruns `clang -O2`, and asserts that at least one
/// non-declaration call to `family` is in the optimised IR.
fn strip_and_check(cc: &Compiler, scratch: &Scratch, name: &str, source: &str, family: &str) {
    let binary = cc.build_source_with(name, source, scratch.path(), &["--keep-temps"]);
    let frontend = frontend_ir(&binary);
    let stripped = frontend
        .replace(
            r#"declare noalias ptr @ty_alloc(i64) allockind("alloc,zeroed") allocsize(0) "alloc-family"="ty_alloc" nounwind"#,
            "declare noalias ptr @ty_alloc(i64) nounwind",
        )
        .replace(
            r#"declare noalias ptr @ty_alloc_atomic(i64) allockind("alloc,uninitialized") allocsize(0) "alloc-family"="ty_alloc" nounwind"#,
            "declare noalias ptr @ty_alloc_atomic(i64) nounwind",
        );
    assert!(
        !stripped.contains("allockind(\"alloc,"),
        "could not strip allocator attributes from {name}'s frontend IR"
    );
    let stripped_path = scratch.join(&format!("{name}.stripped.ll"));
    let stripped_opt = scratch.join(&format!("{name}.stripped.opt.ll"));
    fs::write(&stripped_path, &stripped).expect("write stripped IR");
    run_clang_o2(&stripped_path, &stripped_opt);
    let ir = fs::read_to_string(&stripped_opt).expect("read stripped opt IR");
    let calls: Vec<_> = allocator_call_lines(&ir)
        .into_iter()
        .filter(|line| line.contains(family))
        .collect();
    assert!(
        !calls.is_empty(),
        "stripping the allocator attributes should have brought the {family} \
         allocation back in {name}; optimised IR had none"
    );
    assert!(
        has_main_definition(&ir),
        "no @main definition in stripped optimised IR for {name}:\n{ir}"
    );
}

/// An object kept alive in a list across allocations must still be allocated
/// and must survive GC pressure with poisoning (DESIGN §5.1.1). The test
/// sums every `id` on top of checking the first and last `name`, so a
/// miscollected or truncated list would show up as a wrong sum as well as
/// a wrong name.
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
        "frontend IR did not allocate Row through @ty_alloc:\n{frontend}"
    );
    // The frontend immediately writes id/name into the slot: the SSA
    // pointer returned by @ty_alloc is the one `build_rows` stores
    // through, not an unrelated dead value.
    assert!(
        allocates_row(&frontend),
        "frontend IR did not link the Row allocation to the list write:\n{frontend}"
    );
    let scanned: Vec<_> = allocator_call_lines(&opt_ir)
        .into_iter()
        .filter(|line| line.contains("@ty_alloc("))
        .collect();
    assert!(
        !scanned.is_empty(),
        "escaping Row allocation was wrongly elided from the IR"
    );
    assert!(
        has_main_definition(&opt_ir),
        "no @main definition in the escaping optimised IR:\n{opt_ir}"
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

/// Within `@...build_rows`, whether a `call ptr @ty_alloc(i64 16)`'s SSA
/// result is stored into a `list` element slot: the pointer is the value
/// of a `store ptr <row>, ptr <slot>` where `<slot>` is the result of
/// `getelementptr inbounds ptr, ptr <data>, i64 <idx>`, and the same
/// function body walks a `%TyList`'s `i32 0, i32 2` data field. Matching
/// is scoped to `build_rows` so an allocation in another function cannot
/// be mistaken for this one, and it requires an actual `store ptr` of
/// the fresh pointer so that field-initialising `getelementptr`s near
/// the allocation (which only use it as a base) do not satisfy it.
fn allocates_row(ir: &str) -> bool {
    let Some(body) = function_body_lines(ir, "build_rows") else {
        return false;
    };
    let needle = "call ptr @ty_alloc(i64 16)";
    for line in &body {
        let Some(hit) = line.find(needle) else {
            continue;
        };
        let before = line[..hit].trim_end();
        let Some(eq) = before.rfind('=') else {
            continue;
        };
        let row = before[..eq].trim();
        if stores_into_list_slot(&body, row) {
            return true;
        }
    }
    false
}

/// The lines of the first function in `ir` whose `define` line names a
/// function ending in `name_suffix`, spanning from the `define` line to
/// the first line that starts with `}`. Returns `None` if there is no
/// such function.
fn function_body_lines<'a>(ir: &'a str, name_suffix: &str) -> Option<Vec<&'a str>> {
    let needle = format!("{name_suffix}(");
    let lines: Vec<&str> = ir.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.starts_with("define ") && line.contains(&needle))?;
    let end = lines
        .iter()
        .enumerate()
        .skip(start + 1)
        .find(|(_, line)| line.starts_with('}'))
        .map(|(j, _)| j)?;
    Some(lines[start..=end].to_vec())
}

/// Pull the `%tN` out of a line shaped like `  %tN = <rhs>`, if any.
fn ssa_assignment(line: &str) -> Option<&str> {
    let trimmed = line.trim();
    if !trimmed.starts_with('%') {
        return None;
    }
    let (lhs, _) = trimmed.split_once(" = ")?;
    Some(lhs.trim())
}

/// Whether `body` writes `value_ssa` into a `list` element slot: there is
/// a `store ptr <value_ssa>, ptr <slot>` whose `<slot>` is produced by a
/// `getelementptr inbounds ptr, ptr <data>, i64 <idx>` elsewhere in the
/// body, and the body walks the `%TyList` layout's `i32 0, i32 2` data
/// field (so the slot is a list data slot, not any other `ptr` array).
fn stores_into_list_slot(body: &[&str], value_ssa: &str) -> bool {
    let has_tylist_data_gep = body.iter().any(|line| {
        let t = line.trim();
        t.contains("getelementptr inbounds %TyList") && t.contains("i32 0, i32 2")
    });
    if !has_tylist_data_gep {
        return false;
    }
    let slot_ssas: Vec<&str> = body
        .iter()
        .filter_map(|line| {
            let t = line.trim();
            let name = ssa_assignment(line)?;
            if t.contains("getelementptr inbounds ptr, ptr ") && t.contains(", i64 ") {
                Some(name)
            } else {
                None
            }
        })
        .collect();
    for slot in slot_ssas {
        let store = format!("store ptr {value_ssa}, ptr {slot},");
        if body.iter().any(|l| l.trim().contains(&store)) {
            return true;
        }
    }
    false
}

/// Within `body`, whether `singleton` (a global like `@E.<id>.0`) is
/// stored into index `0` of the data array of a `ty_list_new(..., i64
/// <capacity>)` call. The chain of IR the backend emits is:
///
/// - `%list = call ptr @ty_list_new(i64 _, i8 _, i64 <capacity>)`
/// - `%data_slot = getelementptr inbounds %TyList, ptr %list, i32 0, i32 2`
/// - `%data = load ptr, ptr %data_slot, align _`
/// - `%slot0 = getelementptr inbounds ptr, ptr %data, i64 0`
/// - `store ptr <singleton>, ptr %slot0, align _`
///
/// Every link must be present with its SSA threaded through, so finding a
/// match proves the singleton really is `xs[0]`, not any other list write.
fn singleton_is_stored_into_slot_zero(body: &[&str], singleton: &str, capacity: u32) -> bool {
    let list_suffix = format!(", i64 {capacity})");
    let Some(list) = body.iter().find_map(|line| {
        let t = line.trim();
        let name = ssa_assignment(line)?;
        (t.contains("call ptr @ty_list_new(") && t.ends_with(&list_suffix)).then_some(name)
    }) else {
        return false;
    };
    let data_slot_needle = format!("getelementptr inbounds %TyList, ptr {list}, i32 0, i32 2");
    let Some(data_slot) = body.iter().find_map(|line| {
        let t = line.trim();
        let name = ssa_assignment(line)?;
        t.contains(&data_slot_needle).then_some(name)
    }) else {
        return false;
    };
    let load_needle = format!("load ptr, ptr {data_slot},");
    let Some(data_ptr) = body.iter().find_map(|line| {
        let t = line.trim();
        let name = ssa_assignment(line)?;
        t.contains(&load_needle).then_some(name)
    }) else {
        return false;
    };
    let slot0_needle = format!("getelementptr inbounds ptr, ptr {data_ptr}, i64 0");
    let Some(slot0) = body.iter().find_map(|line| {
        let t = line.trim();
        let name = ssa_assignment(line)?;
        t.contains(&slot0_needle).then_some(name)
    }) else {
        return false;
    };
    let store = format!("store ptr {singleton}, ptr {slot0},");
    body.iter().any(|l| l.trim().contains(&store))
}

/// A union that spans every shape the heap layout can emit — an empty
/// variant (becomes a private constant singleton), one atomic payload
/// (`Running(int)` → `@ty_alloc_atomic(i64 16)`), one scanned payload
/// (`Named(str, int)` → `@ty_alloc(i64 24)`), and one five-integer payload
/// that pushes the inline canonical size past `MAX_INLINE_BYTES = 32`
/// (`Big(int, int, int, int, int)` → `@ty_alloc_atomic(i64 48)`;
/// the threshold lives in `compiler/sema/types_enums.ty`, the decision in
/// `compiler/sema/types_layout.ty`). The frontend IR must show each
/// allocation followed by `store i32 <tag>, ptr <same-ssa>`, and the
/// `Idle` variant must appear as `@E.<id>.0 = private unnamed_addr
/// constant %E.<id>.0 { i32 0 }` and then be written into the `xs` list.
/// Four combinations of `-O0`/`-O2` × unstressed/`TYPHOON_GC_STRESS=16,poison`
/// must agree on the output.
fn heap_union_variants_match_the_backend_layout_under_gc_stress(cc: &Compiler) {
    let source = r#"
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
    let xs: list<Status> = [
        Status.Idle,
        Status.Running(7),
        Status.Named(runtime_label("svc", 3), 3),
        Status.Big(1, 2, 3, 4, 5),
    ];
    # Allocate more after `xs` is built, so a missed root in `xs` would be
    # reclaimable (or, under pressure, poisoned) before the match.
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
    let scratch = Scratch::new("alloc-elision-heap-union");
    let probe = cc.build_source_with(
        "heap_union_probe",
        source,
        scratch.path(),
        &["--keep-temps"],
    );
    let frontend = frontend_ir(&probe);

    // Running is variant 1: `@ty_alloc_atomic(i64 16)` followed by `store i32 1, ptr %tN`.
    assert!(
        allocates_heap_variant(&frontend, true, 16, 1),
        "no @ty_alloc_atomic(i64 16) + store i32 1 pair for Running:\n{frontend}"
    );
    // Named is variant 2: `@ty_alloc(i64 24)` followed by `store i32 2, ptr %tN`.
    assert!(
        allocates_heap_variant(&frontend, false, 24, 2),
        "no @ty_alloc(i64 24) + store i32 2 pair for Named:\n{frontend}"
    );
    // Big is variant 3: `@ty_alloc_atomic(i64 48)` followed by `store i32 3, ptr %tN`.
    assert!(
        allocates_heap_variant(&frontend, true, 48, 3),
        "no @ty_alloc_atomic(i64 48) + store i32 3 pair for Big:\n{frontend}"
    );
    // Idle is variant 0 of this enum: the backend emits one private
    // singleton constant of the matching variant type and then writes its
    // address into `xs[0]` of the capacity-4 initial list. The constant's
    // content must be `{ i32 0 }` (the tag of variant 0), its backing
    // type must be the variant 0 type of the same enum id, and the
    // pointer must flow through the `ty_list_new` → `%TyList` data ptr →
    // `i64 0` slot chain so that no unrelated `store ptr @E.<id>.0`
    // somewhere in the module can pass for `xs[0]`.
    let singleton = regex_find_one(&frontend, |line| {
        line.starts_with("@E.") && line.contains(".0 = private unnamed_addr constant")
    });
    let global = singleton.unwrap_or_else(|| {
        panic!("no `@E.<id>.0 = private unnamed_addr constant` for Idle:\n{frontend}")
    });
    let name = global.split_whitespace().next().expect("@E.<id>.0 name");
    let id = name
        .strip_prefix("@E.")
        .and_then(|rest| rest.split_once('.'))
        .map(|(id, _)| id)
        .expect("name is @E.<id>.0");
    assert!(
        global.contains(&format!(
            "= private unnamed_addr constant %E.{id}.0 {{ i32 0 }}"
        )),
        "Idle singleton {name} must be `constant %E.{id}.0 {{ i32 0 }}`:\n{global}"
    );
    let user_main = function_body_lines(&frontend, "@ty_user_main")
        .unwrap_or_else(|| panic!("no `@ty_user_main` definition in frontend IR:\n{frontend}"));
    assert!(
        singleton_is_stored_into_slot_zero(&user_main, name, 4),
        "Idle singleton {name} is not stored into xs[0] of the capacity-4 list in ty_user_main:\n{frontend}"
    );

    let expected = &b"idle,running:7,svc-3:3,big:15 1024\n"[..];
    for (level, stress) in [("0", ""), ("0", "16,poison"), ("2", ""), ("2", "16,poison")] {
        let name = format!("heap-union-O{level}");
        let binary = cc.build_source_with(&name, source, scratch.path(), &["-O", level]);
        run_with_stress(&binary, stress, &[]).assert_is(0, expected, b"");
    }
}

/// The first line of `ir` that matches `predicate`, if any.
fn regex_find_one(ir: &str, predicate: impl Fn(&str) -> bool) -> Option<&str> {
    ir.lines().find(|line| predicate(line))
}

/// A struct with no fields allocates exactly one byte: a check on the
/// frontend IR. The corresponding `for` loop reads nothing out of each
/// element, so this test does not observe the block's content under
/// pressure; [`one_byte_sentinel_struct_survives_gc_stress`] does that.
fn empty_struct_allocates_exactly_one_byte(cc: &Compiler) {
    let source = r#"
struct Tag {}

fn main() {
    let mut xs: list<Tag> = [];
    for _ in range(4) {
        xs.append(Tag());
    }
    print(len(xs));
}
"#;
    let scratch = Scratch::new("alloc-elision-empty");
    let binary = cc.build_source_with("empty_tag", source, scratch.path(), &["--keep-temps"]);
    let frontend = frontend_ir(&binary);
    assert!(
        frontend.contains("call ptr @ty_alloc_atomic(i64 1)"),
        "frontend IR did not allocate Tag with size 1:\n{frontend}"
    );
    run_args(&binary, &[]).assert_is(0, b"4\n", b"");
}

/// A struct with a single `bool` field allocates one byte (its one field
/// fills it) and goes through the atomic entry point. The test runs in
/// two phases on the same list so GC stress has a chance to hit both
/// shapes:
///
/// 1. Fill `n` `Flag`s with `False`, allocate `n` strings as filler to
///    put the collector to work, then count `True`/`False` across the
///    whole list. The assertion is strict: `0 True` and `n False` — if
///    `xs[n // 2]` were poisoned, a `True` reading would show up.
/// 2. Write `xs[n // 2].on = True`, iterate again and compare each
///    element's `on` to `i == n // 2`. The assertion is `0 mismatches`:
///    every other index must still read `False`, and the midpoint must
///    read `True` (both because writes went to the right cell and
///    because nothing leaked into it from somewhere else).
///
/// Writing `False` on purpose: `TYPHOON_GC_STRESS=16,poison` fills a
/// reclaimed block with `POISON_BYTE = 0xDB`, which reads back through
/// `trunc i8 to i1` as `1` (`True`); phase 1 writing `True` would be
/// indistinguishable from a poisoned read, so the sentinel writes
/// `False` and treats any `True` reading as evidence of poisoning or
/// an aliased block.
fn one_byte_sentinel_struct_survives_gc_stress(cc: &Compiler) {
    let source = r#"
import std.env;

struct Flag { on: bool }

fn make_flags(n: int) -> list<Flag> {
    let mut xs: list<Flag> = [];
    for _ in range(n) {
        xs.append(Flag(on=False));
    }
    return xs;
}

fn main() {
    let n = int.parse(env.args()[0]).expect("an int");
    let xs = make_flags(n);
    # Churn memory so any missed root would get reclaimed or poisoned.
    let mut filler: list<str> = [];
    for i in range(n) {
        filler.append(f"f{i}");
    }
    # Phase 1: every element must still read False. A poisoned xs[n/2]
    # would read True and raise phase1_true above zero.
    let mut phase1_true: int = 0;
    let mut phase1_false: int = 0;
    for x in xs {
        if x.on { phase1_true = phase1_true + 1; }
        else    { phase1_false = phase1_false + 1; }
    }
    # Phase 2: flip exactly xs[n/2] to True, then every other index must
    # still read False. Any mismatch (a flipped bit elsewhere, or the
    # midpoint read as False) counts in phase2_mismatches.
    let flipped = n // 2;
    xs[flipped].on = True;
    let mut phase2_mismatches: int = 0;
    let mut i: int = 0;
    while i < n {
        if xs[i].on {
            if i == flipped { } else { phase2_mismatches = phase2_mismatches + 1; }
        } else {
            if i == flipped { phase2_mismatches = phase2_mismatches + 1; }
        }
        i = i + 1;
    }
    print(len(xs), phase1_true, phase1_false, phase2_mismatches, len(filler));
}
"#;
    let scratch = Scratch::new("alloc-elision-sentinel");
    let binary = cc.build_source_with("sentinel_flag", source, scratch.path(), &["--keep-temps"]);
    let frontend = frontend_ir(&binary);
    assert!(
        frontend.contains("call ptr @ty_alloc_atomic(i64 1)"),
        "frontend IR did not allocate Flag with size 1:\n{frontend}"
    );
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress, &["2048"]).assert_is(0, b"2048 0 2048 0 2048\n", b"");
    }
}

/// Builds and compiles the `probe.c` fixture as an object file in `scratch`
/// and returns its path.
fn build_probe_object(scratch: &Scratch) -> PathBuf {
    let c_path = scratch.join("probe.c");
    fs::write(&c_path, PROBE_C).expect("write probe.c");
    let obj_path = scratch.join("probe.o");
    run_clang_compile_c(&c_path, &obj_path);
    obj_path
}

/// Builds a Typhoon program that `@link`s the probe object and prints the
/// integer that the named probe returns. The probe object must live in the
/// same directory as the `.ty` source so `@link("probe.o")` resolves.
fn build_probe_program(cc: &Compiler, scratch: &Scratch, probe: &str, name: &str) -> PathBuf {
    let obj = build_probe_object(scratch);
    let source_dir = Scratch::new("probe-source");
    fs::copy(&obj, source_dir.join("probe.o")).expect("copy probe.o");
    let src = source_dir.join(&format!("{name}.ty"));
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

/// Runs `program` with `env` and returns its [`RawRun`].
fn run_probe_raw(program: &Path, env: &[(&str, &str)]) -> RawRun {
    let mut command = Command::new(program);
    command.env_clear();
    for (name, value) in env {
        command.env(name, value);
    }
    run_raw(&mut command, b"", LIMIT)
}

/// The divisor runs without `GC_FREE_SPACE_DIVISOR`, with a valid override
/// (`7`), and with three invalid values. A fresh process each time, as the
/// divisor is a process-wide global. Valid runs end with the expected
/// integer on stdout and nothing on stderr; invalid values keep the
/// runtime default (`1`) and may or may not print a Boehm warning on
/// stderr — the test is tolerant of that.
fn gc_free_space_divisor_default_and_env_override(cc: &Compiler) {
    let scratch = Scratch::new("alloc-elision-divisor");
    let program = build_probe_program(cc, &scratch, "probe_free_space_divisor", "divisor");

    for (env, expected, allow_stderr) in [
        (&[][..], 1, false),
        (&[("GC_FREE_SPACE_DIVISOR", "7")][..], 7, false),
        (&[("GC_FREE_SPACE_DIVISOR", "0")][..], 1, true),
        (&[("GC_FREE_SPACE_DIVISOR", "")][..], 1, true),
        (&[("GC_FREE_SPACE_DIVISOR", "abc")][..], 1, true),
    ] {
        let out = run_probe_raw(&program, env);
        assert_eq!(out.status.code(), Some(0), "divisor {env:?}: {out:?}");
        assert_eq!(
            out.stdout,
            format!("{expected}\n").as_bytes(),
            "divisor {env:?}: unexpected stdout"
        );
        if !allow_stderr {
            assert_eq!(out.stderr, b"", "divisor {env:?}: expected empty stderr");
        }
    }

    let init_check = build_probe_program(cc, &scratch, "probe_is_init_called", "is_init");
    let out = run_probe_raw(&init_check, &[]);
    assert_eq!(out.status.code(), Some(0), "is_init: {out:?}");
    assert_eq!(out.stderr, b"", "is_init: expected empty stderr");
    let line = std::str::from_utf8(&out.stdout).expect("utf-8 stdout");
    let value = line.trim().parse::<i64>().expect("is_init is an integer");
    assert_ne!(
        value, 0,
        "GC_is_init_called must be non-zero after ty_rt_init"
    );
}

/// `TYPHOON_GC_STRESS=16,poison` must drive many more full collections
/// than an unstressed run of the same program: positive evidence that the
/// pressure mode's allocation entry replaces Boehm's at startup. The
/// program measures the collection count across exactly the 20 000-iteration
/// work loop (`GC_get_gc_no()` before and after), so the comparison is
/// isolated from whatever collections ran during start-up.
///
/// Poisoning itself (the block gets `0xDB` once a collection finds it
/// unreachable) is covered by `crates/runtime/src/gc_tests.rs` and by the
/// heap tests above; this one is about the collection count alone.
fn gc_stress_mode_drives_many_more_collections(cc: &Compiler) {
    let scratch = Scratch::new("alloc-elision-stress-count");
    let obj = build_probe_object(&scratch);
    let source_dir = Scratch::new("stress-count-src");
    fs::copy(&obj, source_dir.join("probe.o")).expect("copy probe.o");
    let src = source_dir.join("stress.ty");
    let typhoon = r#"
@link("probe.o")
extern gc_probe {
    fn probe_gc_no() -> int;
}

fn main() {
    let start = gc_probe.probe_gc_no();
    let mut rows: list<list<int>> = [];
    for i in range(20000) {
        let row: list<int> = [];
        for j in range(32) {
            row.append(i + j);
        }
        rows.append(row);
    }
    let end = gc_probe.probe_gc_no();
    print(len(rows), end - start);
}
"#;
    fs::write(&src, typhoon).expect("write stress source");
    let binary = scratch.join("stress");
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("stress program did not compile:\n{err}"));

    let parse_count = |out: &RawRun, label: &str| -> i64 {
        assert_eq!(out.status.code(), Some(0), "{label}: {out:?}");
        assert_eq!(out.stderr, b"", "{label}: expected empty stderr");
        let text = std::str::from_utf8(&out.stdout).expect("utf-8 stdout");
        let line = text.strip_suffix('\n').unwrap_or(text);
        assert!(
            !line.contains('\n'),
            "{label}: expected one line, got {text:?}"
        );
        let fields: Vec<&str> = line.split_whitespace().collect();
        assert_eq!(fields.len(), 2, "{label}: expected 2 fields, got {text:?}");
        assert_eq!(
            fields[0], "20000",
            "{label}: first field must be 20000, got {text:?}"
        );
        fields[1].parse::<i64>().expect("delta is an integer")
    };

    let plain = run_probe_raw(&binary, &[]);
    let baseline = parse_count(&plain, "plain");
    // On a host with a large initial heap the plain run can genuinely
    // drive no collections at all; the absolute floor below catches the
    // "pressure mode never ran" case anyway.
    assert!(baseline >= 0, "plain collection count must be non-negative");

    let stressed_out = run_probe_raw(&binary, &[(GC_STRESS, "16,poison")]);
    let stressed = parse_count(&stressed_out, "stressed");

    assert!(
        stressed > baseline,
        "stress must drive more collections than a plain run: \
         plain={baseline}, stressed={stressed}"
    );
    assert!(
        stressed >= 1000,
        "stress on a 20 000-iteration loop should drive at least 1000 collections: \
         stressed={stressed}"
    );
    if baseline > 0 {
        assert!(
            stressed >= baseline.saturating_mul(4),
            "stress at every 16th allocation should raise collections at least 4x: \
             plain={baseline}, stressed={stressed}"
        );
    }
}
