//! Tests that the custom-kind fast path behind `ty_alloc_fixed[_atomic]`
//! (DESIGN §5.2) delivers blocks of the requested size with no interior-
//! pointer padding, keeps a pointer stored in the tail word of a scanned
//! block visible to the collector, and stays correct under
//! `TYPHOON_GC_STRESS=<N>,poison`. The tests go through `cc.build` so that
//! the whole pipeline — compiler, runtime, Boehm — is exercised.
//!
//! The suite is mounted from `alloc_elision.rs` via `#[path]`; it shares its
//! `tests()` helper with that file, which keeps every test in this module
//! runnable through the same native integration entry point.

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

/// Probe fixture: thin `extern` declarations without `#include <gc/gc.h>` so
/// the headers' search path is not needed (macOS does not place them on the
/// default `clang` search path). The size probes allocate from the runtime
/// entry points themselves and return `GC_size` of the resulting block, so
/// the Typhoon side only ever passes integers.
///
/// A `__attribute__((constructor))` here runs at ELF load time, before
/// `ty_rt_init`: it calls `GC_INIT` to bring Boehm up, registers a
/// `start_callback` that only ticks a counter, and lets the runtime see
/// that callback already installed. The runtime must respect it (leave
/// it in place, mark the per-size cache as disabled), and the fixed
/// allocator must still work through the single-block `GC_malloc_kind`
/// slow path.
const PROBE_C: &str = r#"
#include <stdint.h>
#include <stddef.h>

extern size_t GC_size(const void *obj);
extern int GC_get_all_interior_pointers(void);
extern void *ty_alloc_fixed(size_t);
extern void *ty_alloc_fixed_atomic(size_t);
extern void *ty_alloc(size_t);
extern void *ty_alloc_atomic(size_t);
extern void GC_init(void);
extern void GC_gcollect(void);
extern unsigned long GC_get_gc_no(void);
extern void GC_set_start_callback(void (*cb)(void));
extern void (*GC_get_start_callback(void))(void);

static volatile int64_t PREINSTALLED_TICKS = 0;
static void (*PREINSTALLED_CALLBACK)(void) = 0;
static void preinstalled_start_cb(void) { PREINSTALLED_TICKS++; }

__attribute__((constructor))
static void preinstall_callback(void) {
    GC_init();
    GC_set_start_callback(preinstalled_start_cb);
    PREINSTALLED_CALLBACK = preinstalled_start_cb;
}

int64_t probe_fixed_size(int64_t size) {
    return (int64_t)GC_size(ty_alloc_fixed((size_t)size));
}

int64_t probe_fixed_atomic_size(int64_t size) {
    return (int64_t)GC_size(ty_alloc_fixed_atomic((size_t)size));
}

int64_t probe_default_size(int64_t size) {
    return (int64_t)GC_size(ty_alloc((size_t)size));
}

int64_t probe_default_atomic_size(int64_t size) {
    return (int64_t)GC_size(ty_alloc_atomic((size_t)size));
}

int64_t probe_interior_pointers(void) {
    return (int64_t)GC_get_all_interior_pointers();
}

/// Allocates a scanned block of `size` through the fast path and returns 1
/// when every byte in `[0, size)` reads as zero, 0 otherwise. The loop
/// reads through a `volatile` pointer so the compiler cannot use the
/// `allockind("alloc,zeroed")` attribute to hoist the whole check out as
/// true.
int64_t probe_fixed_zero_before_write(int64_t size) {
    size_t n = (size_t)size;
    volatile unsigned char *p = (volatile unsigned char *)ty_alloc_fixed(n);
    for (size_t i = 0; i < n; i++) {
        if (p[i] != 0) { return 0; }
    }
    return 1;
}

/// `GC_get_start_callback` value: non-null means someone has a callback
/// installed. The test compares it to the preinstalled address to tell
/// "ours", "theirs", and "none" apart.
int64_t probe_start_callback_is_preinstalled(void) {
    return GC_get_start_callback() == PREINSTALLED_CALLBACK ? 1 : 0;
}

/// Number of times the preinstalled callback has fired so far.
int64_t probe_preinstalled_ticks(void) {
    return PREINSTALLED_TICKS;
}

/// Runs a full collection, so the preinstalled callback (or whichever
/// callback the collector currently holds) fires once.
void probe_force_collect(void) {
    GC_gcollect();
}

/// The collector's current collection count.
int64_t probe_gc_no(void) {
    return (int64_t)GC_get_gc_no();
}
"#;

/// The tests this module contributes to the `alloc_elision` suite.
pub(super) fn tests() -> Vec<Test> {
    tests![
        fixed_scanned_block_sizes_match_bucket,
        fixed_atomic_block_sizes_match_bucket,
        default_kind_keeps_padding,
        large_fixed_struct_above_last_bucket_still_works,
        tail_word_pointer_in_16byte_struct_survives_gc_stress,
        atomic_fixed_struct_contents_survive_gc_stress,
        alignment_edge_cases_route_without_corruption,
        preinstalled_start_callback_is_kept_and_fires,
        fixed_scanned_block_is_zero_before_the_first_write,
        every_edge_size_rounds_to_its_expected_bucket,
        impossibly_large_request_exits_with_code_101,
        scanned_chain_survives_non_stress_collections,
    ]
}

fn run_args(program: &Path, args: &[&str]) -> RawRun {
    let mut command = Command::new(program);
    // A `TYPHOON_GC_STRESS` inherited from the test harness would turn a
    // plain run into a pressure run and change the bucket path: scrub it
    // so this helper really does run under default settings.
    command.env_remove(GC_STRESS);
    command.args(args);
    run_raw(&mut command, b"", LIMIT)
}

fn run_with_stress(program: &Path, stress: &str, args: &[&str]) -> RawRun {
    let mut command = Command::new(program);
    if stress.is_empty() {
        command.env_remove(GC_STRESS);
    } else {
        command.env(GC_STRESS, stress);
    }
    command.args(args);
    run_raw(&mut command, b"", LIMIT)
}

/// Builds the probe fixture into an object file inside `scratch` and
/// returns its path.
fn build_probe_object(scratch: &Scratch) -> PathBuf {
    let c_path = scratch.join("probe.c");
    fs::write(&c_path, PROBE_C).expect("write probe.c");
    let obj_path = scratch.join("probe.o");
    let mut command = clang();
    command.args(["-O2", "-c"]).arg(&c_path);
    command.arg("-o").arg(&obj_path);
    let raw = run_raw(&mut command, b"", CLANG_LIMIT);
    assert_eq!(
        raw.status.code(),
        Some(0),
        "clang -c did not succeed on {}: {raw:?}",
        c_path.display()
    );
    obj_path
}

/// Writes `source` into a temporary directory alongside a copy of the probe
/// object, compiles it as `name`, and returns both the binary path and the
/// `Scratch` that owns it so the caller can keep the on-disk directory alive
/// until the binary has been spawned.
fn build_with_probe(cc: &Compiler, name: &str, source: &str) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(&format!("alloc-fastpath-{name}"));
    let obj = build_probe_object(&scratch);
    let source_dir = Scratch::new(&format!("alloc-fastpath-{name}-src"));
    fs::copy(&obj, source_dir.join("probe.o")).expect("copy probe.o");
    let src = source_dir.join(&format!("{name}.ty"));
    fs::write(&src, source).expect("write source");
    let binary = scratch.join(name);
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("{name} did not compile:\n{err}"));
    (scratch, binary)
}

/// For a scanned-kind block, `GC_size` equals the bucket size (16, 32, 48,
/// 64) — no `GC_all_interior_pointers` trailing byte. Intra-bucket sizes
/// (24, 40, 56) round up to the next bucket.
fn fixed_scanned_block_sizes_match_bucket(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_fixed_size(size: int) -> int; }

fn main() {
    print(
        gc_probe.probe_fixed_size(16),
        gc_probe.probe_fixed_size(24),
        gc_probe.probe_fixed_size(32),
        gc_probe.probe_fixed_size(48),
        gc_probe.probe_fixed_size(64),
        gc_probe.probe_fixed_size(128),
    );
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "sizes_scan", source);
    run_args(&binary, &[]).assert_is(0, b"16 32 32 48 64 128\n", b"");
}

/// The atomic custom kind produces the same no-padding bucket sizes.
fn fixed_atomic_block_sizes_match_bucket(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_fixed_atomic_size(size: int) -> int; }

fn main() {
    print(
        gc_probe.probe_fixed_atomic_size(16),
        gc_probe.probe_fixed_atomic_size(24),
        gc_probe.probe_fixed_atomic_size(32),
        gc_probe.probe_fixed_atomic_size(64),
        gc_probe.probe_fixed_atomic_size(112),
    );
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "sizes_atom", source);
    run_args(&binary, &[]).assert_is(0, b"16 32 32 64 112\n", b"");
}

/// The default kinds (`ty_alloc`, `ty_alloc_atomic`), still used for
/// `str`, `list`, `bytes` and `dict`, keep the one trailing byte of
/// padding that `GC_all_interior_pointers = 1` requires. A request of
/// 16 bytes therefore lives inside a 32-byte Boehm block, 32 in 48, 48
/// in 64 — the no-padding benefit is scoped to fixed-size structs and
/// heap union variants (DESIGN §5.1). The run also calls
/// `probe_interior_pointers` so the attribute's actual value is checked
/// against the padding evidence, and both the scanned and atomic default
/// entry points are exercised (the padding rule is the same for either).
fn default_kind_keeps_padding(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe {
    fn probe_default_size(size: int) -> int;
    fn probe_default_atomic_size(size: int) -> int;
    fn probe_interior_pointers() -> int;
}

fn main() {
    print(
        gc_probe.probe_interior_pointers(),
        gc_probe.probe_default_size(16),
        gc_probe.probe_default_size(32),
        gc_probe.probe_default_size(48),
        gc_probe.probe_default_atomic_size(16),
        gc_probe.probe_default_atomic_size(32),
        gc_probe.probe_default_atomic_size(48),
    );
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "default_padded", source);
    run_args(&binary, &[]).assert_is(0, b"1 32 48 64 32 48 64\n", b"");
}

/// A struct larger than the top bucket (128 bytes) still allocates
/// correctly through `GC_malloc_kind` on the custom kind: the path is not
/// the per-size free list but goes through Boehm's shared kind free list.
/// The test checks that the program runs correctly, not the exact
/// `GC_size` — the custom kind on an out-of-bucket request may still cost
/// a trailing padding byte depending on Boehm's defaults, which is a
/// documented and harmless outcome (the backend does not rely on the
/// block size matching the request there).
fn large_fixed_struct_above_last_bucket_still_works(cc: &Compiler) {
    let source = r#"
import std.env;

struct Big {
    f0: int, f1: int, f2: int, f3: int, f4: int, f5: int, f6: int, f7: int,
    f8: int, f9: int, f10: int, f11: int, f12: int, f13: int, f14: int, f15: int,
    f16: int, f17: int, f18: int, f19: int,
}

fn main() {
    let n = int.parse(env.args()[0]).expect("an int");
    let mut xs: list<Big> = [];
    let mut i: int = 0;
    while i < n {
        xs.append(Big(
            f0=i, f1=i+1, f2=i+2, f3=i+3, f4=i+4,
            f5=i+5, f6=i+6, f7=i+7, f8=i+8, f9=i+9,
            f10=i+10, f11=i+11, f12=i+12, f13=i+13, f14=i+14,
            f15=i+15, f16=i+16, f17=i+17, f18=i+18, f19=i+19,
        ));
        i = i + 1;
    }
    let mut mismatches: int = 0;
    let mut k: int = 0;
    while k < n {
        let b = xs[k];
        if b.f0 != k { mismatches = mismatches + 1; }
        if b.f19 != k + 19 { mismatches = mismatches + 1; }
        k = k + 1;
    }
    print(mismatches, len(xs));
}
"#;
    let scratch = Scratch::new("alloc-fastpath-big");
    let source_dir = Scratch::new("alloc-fastpath-big-src");
    let src = source_dir.join("big.ty");
    fs::write(&src, source).expect("write source");
    let binary = scratch.join("big");
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("big did not compile:\n{err}"));
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress, &["256"]).assert_is(0, b"0 256\n", b"");
    }
}

/// A chain of 16-byte scanned structs, each linked to the next only through
/// its second word (byte offset 8..16), must survive repeated full
/// collections. The custom scanned kind's `GC_DS_LENGTH, 1, 1` descriptor
/// covers the whole block to the final byte, so the tail pointer is
/// visible to the collector; the test runs under `TYPHOON_GC_STRESS=16,poison`
/// as well, which forces a collection before every sixteenth allocation
/// and poisons any block the collector finds unreachable.
fn tail_word_pointer_in_16byte_struct_survives_gc_stress(cc: &Compiler) {
    let source = r#"
struct Node {
    marker: int,
    tail: Node | None,
}

fn build_chain(n: int) -> Node {
    let head = Node(marker=0, tail=None);
    let mut cur = head;
    let mut i: int = 1;
    while i < n {
        let next = Node(marker=i, tail=None);
        cur.tail = next;
        cur = next;
        i = i + 1;
    }
    return head;
}

fn walk(head: Node) -> int {
    let mut cur: Node | None = head;
    let mut sum: int = 0;
    while True {
        if cur is None { return sum; }
        let node = cur;
        sum = sum + node.marker;
        cur = node.tail;
    }
    return sum;
}

fn main() {
    # 2000 * (2000 - 1) / 2 = 1999000. Each Node is 16 bytes: the `marker`
    # int and the `tail` pointer. The tail pointer is in the block's second
    # word (offset 8), i.e. the final 8 bytes — the ones a default-kind
    # block would have outside its scanned length under GC_all_interior_pointers.
    let head = build_chain(2000);
    # Churn a lot of unrelated allocations so a missed tail-word root would
    # get reclaimed (or poisoned under stress) well before the walk.
    let mut filler: list<int> = [];
    for i in range(80000) {
        filler.append(i);
    }
    print(walk(head), len(filler));
}
"#;
    let scratch = Scratch::new("alloc-fastpath-tail");
    let binary = scratch.join("tail");
    let source_dir = Scratch::new("alloc-fastpath-tail-src");
    let src = source_dir.join("tail.ty");
    fs::write(&src, source).expect("write source");
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("tail did not compile:\n{err}"));
    let expected = &b"1999000 80000\n"[..];
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress, &[]).assert_is(0, expected, b"");
    }
}

/// An atomic fixed struct (every field is an `int`) held in a list across
/// GC pressure must keep its field values intact. A poisoned block, or one
/// miscollected and reused, would raise `mismatches` above zero. The
/// struct's size (two `int`s = 16 bytes) is a bucket entry, so the test
/// exercises the per-size free list under stress.
fn atomic_fixed_struct_contents_survive_gc_stress(cc: &Compiler) {
    let source = r#"
import std.env;

struct Point { x: int, y: int }

fn main() {
    let n = int.parse(env.args()[0]).expect("an int");
    let mut points: list<Point> = [];
    let mut i: int = 0;
    while i < n {
        points.append(Point(x=i, y=i * 2));
        i = i + 1;
    }
    # Churn so a missed root would be reclaimed (or poisoned).
    let mut filler: list<str> = [];
    for j in range(n) {
        filler.append(f"f{j}");
    }
    let mut mismatches: int = 0;
    let mut k: int = 0;
    while k < n {
        let p = points[k];
        if p.x != k { mismatches = mismatches + 1; }
        if p.y != k * 2 { mismatches = mismatches + 1; }
        k = k + 1;
    }
    print(mismatches, len(points), len(filler));
}
"#;
    let scratch = Scratch::new("alloc-fastpath-points");
    let binary = scratch.join("points");
    let source_dir = Scratch::new("alloc-fastpath-points-src");
    let src = source_dir.join("points.ty");
    fs::write(&src, source).expect("write source");
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("points did not compile:\n{err}"));
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress, &["2048"]).assert_is(0, b"0 2048 2048\n", b"");
    }
}

/// Every one of the bucket boundaries — the bucket sizes themselves and the
/// off-bucket sizes right next to them — produces a correct program. The
/// size 1 struct exercises the empty-struct path (one byte, routed to
/// `GC_malloc_kind` since 1 is outside the bucket), 8 a single-scalar
/// struct (also outside the bucket), 16/24/32/48/64 the bucket entries,
/// and 40 a between-bucket size (outside the free list but still custom
/// kind). All run under stress to confirm no routing path trips up the
/// collector.
fn alignment_edge_cases_route_without_corruption(cc: &Compiler) {
    let source = r#"
import std.env;

struct S1 {}
struct S8 { a: int }
struct S16 { a: int, b: int }
struct S24 { a: int, b: int, c: int }
struct S32 { a: int, b: int, c: int, d: int }
struct S40 { a: int, b: int, c: int, d: int, e: int }
struct S48 { a: int, b: int, c: int, d: int, e: int, f: int }
struct S64 { a: int, b: int, c: int, d: int, e: int, f: int, g: int, h: int }

fn fingerprint(n: int) -> int {
    let s1 = S1();
    let s8 = S8(a=n);
    let s16 = S16(a=n, b=n + 1);
    let s24 = S24(a=n, b=n + 1, c=n + 2);
    let s32 = S32(a=n, b=n + 1, c=n + 2, d=n + 3);
    let s40 = S40(a=n, b=n + 1, c=n + 2, d=n + 3, e=n + 4);
    let s48 = S48(a=n, b=n + 1, c=n + 2, d=n + 3, e=n + 4, f=n + 5);
    let s64 = S64(a=n, b=n + 1, c=n + 2, d=n + 3, e=n + 4, f=n + 5, g=n + 6, h=n + 7);
    let s1_marker = 1;
    let _ = s1;
    return s1_marker + s8.a + s16.b + s24.c + s32.d + s40.e + s48.f + s64.h;
}

fn main() {
    let rounds = int.parse(env.args()[0]).expect("an int");
    let mut acc: int = 0;
    let mut i: int = 0;
    while i < rounds {
        acc = acc + fingerprint(i);
        i = i + 1;
    }
    print(acc, rounds);
}
"#;
    let scratch = Scratch::new("alloc-fastpath-edge");
    let binary = scratch.join("edge");
    let source_dir = Scratch::new("alloc-fastpath-edge-src");
    let src = source_dir.join("edge.ty");
    fs::write(&src, source).expect("write source");
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("edge did not compile:\n{err}"));
    // For a single call with `n=k`, fingerprint returns
    //   1 + k + (k+1) + (k+2) + (k+3) + (k+4) + (k+5) + (k+7)
    // = 7*k + 1 + (0 + 1 + 2 + 3 + 4 + 5 + 7) = 7*k + 23.
    // Summed over k in 0..n: 7 * n * (n - 1) / 2 + 23 * n.
    let rounds: i64 = 256;
    let acc: i64 = 7 * rounds * (rounds - 1) / 2 + 23 * rounds;
    let expected = format!("{acc} {rounds}\n");
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress, &[&rounds.to_string()]).assert_is(
            0,
            expected.as_bytes(),
            b"",
        );
    }
}

/// A C constructor runs `GC_INIT` and installs a tick-counter start
/// callback before `ty_rt_init`. The runtime's `init_fixed` must observe
/// the callback already in place (`GC_get_start_callback` non-null) and
/// leave it alone — turning the per-size cache off instead of displacing
/// the caller's callback — while the fixed allocator must still work
/// through the single-block `GC_malloc_kind` slow path. A forced
/// collection confirms the preinstalled callback itself still fires.
fn preinstalled_start_callback_is_kept_and_fires(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe {
    fn probe_start_callback_is_preinstalled() -> int;
    fn probe_preinstalled_ticks() -> int;
    fn probe_force_collect();
    fn probe_fixed_size(size: int) -> int;
}

fn main() {
    let kept = gc_probe.probe_start_callback_is_preinstalled();
    let before = gc_probe.probe_preinstalled_ticks();
    gc_probe.probe_force_collect();
    let after = gc_probe.probe_preinstalled_ticks();
    # Fixed allocator must still return a bucket-sized block.
    let sz = gc_probe.probe_fixed_size(16);
    print(kept, after - before, sz);
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "preinstalled", source);
    // The runtime must have kept the preinstalled callback, the collection
    // must have fired it at least once, and the fixed allocation must
    // have returned a 16-byte bucket block even with the per-size cache
    // disabled.
    let out = run_args(&binary, &[]);
    assert_eq!(out.status.code(), Some(0), "preinstalled: {out:?}");
    assert_eq!(out.stderr, b"", "preinstalled: {out:?}");
    let text = std::str::from_utf8(&out.stdout).expect("utf-8 stdout");
    let fields: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "preinstalled stdout: {text:?}");
    assert_eq!(
        fields[0], "1",
        "preinstalled callback was displaced: {text:?}"
    );
    let delta: i64 = fields[1]
        .parse()
        .unwrap_or_else(|_| panic!("delta is an int: {text:?}"));
    assert!(delta >= 1, "preinstalled callback never fired: {text:?}");
    assert_eq!(fields[2], "16", "fixed(16) must return 16 bytes: {text:?}");
}

/// Every allocation path returns a block whose bytes are all zero before
/// any write: the scanned custom kind's `clear = 1` fills the block
/// before Boehm hands it out, and the bucket pop clears the one word
/// Boehm wrote the free-list next pointer into. The probe reads through
/// a `volatile` pointer so the `allockind("alloc,zeroed")` attribute
/// cannot let the compiler fold the check out. Verified across
/// first/refill/reuse and across both an in-bucket (16, 32, 64, 128)
/// and an out-of-bucket (129, 160) request, under the default, light
/// and poisoning pressure modes.
fn fixed_scanned_block_is_zero_before_the_first_write(cc: &Compiler) {
    let source = r#"
import std.env;

@link("probe.o")
extern gc_probe {
    fn probe_fixed_zero_before_write(size: int) -> int;
}

fn main() {
    let args = env.args();
    let size = int.parse(args[0]).expect("size");
    let rounds = int.parse(args[1]).expect("rounds");
    let mut i: int = 0;
    let mut nonzero: int = 0;
    while i < rounds {
        if gc_probe.probe_fixed_zero_before_write(size) == 0 {
            nonzero = nonzero + 1;
        }
        i = i + 1;
    }
    print(nonzero);
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "zero_before_write", source);
    for &size in &[16, 32, 64, 128, 129, 160] {
        for stress in ["", "16", "16,poison"] {
            let size_s = size.to_string();
            run_with_stress(&binary, stress, &[&size_s, "64"]).assert_is(0, b"0\n", b"");
        }
    }
}

/// Every one of the canonical edge-size requests routes into the
/// expected block: 0 and 1 go to the 16-byte bucket (`.max(1) - 1` makes
/// 0 fall into bucket 0), 15/16 stay at 16, 17/24/32 at 32, 33/48 at
/// 48, 49/64 at 64, 65/80 at 80, 81/96 at 96, 97/112 at 112,
/// 113/127/128 at 128, and 129 escapes the bucket set and goes through
/// `GC_malloc_kind`, which with 16-byte granules returns a 144-byte
/// block (the first multiple of the granule that fits the request).
/// The probe returns `GC_size` of the fresh block, so the mapping is
/// read against Boehm's own view of the block length.
fn every_edge_size_rounds_to_its_expected_bucket(cc: &Compiler) {
    let source = r#"
import std.env;

@link("probe.o")
extern gc_probe {
    fn probe_fixed_size(size: int) -> int;
    fn probe_fixed_atomic_size(size: int) -> int;
}

fn main() {
    let args = env.args();
    let size = int.parse(args[0]).expect("size");
    let mode = args[1];
    if mode == "scan" {
        print(gc_probe.probe_fixed_size(size));
    } else {
        print(gc_probe.probe_fixed_atomic_size(size));
    }
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "edge_sizes", source);
    // Requests of `size` → expected `GC_size` in bytes.
    let cases: &[(i64, i64)] = &[
        (0, 16),
        (1, 16),
        (8, 16),
        (15, 16),
        (16, 16),
        (17, 32),
        (24, 32),
        (32, 32),
        (33, 48),
        (48, 48),
        (49, 64),
        (64, 64),
        (65, 80),
        (80, 80),
        (81, 96),
        (96, 96),
        (97, 112),
        (112, 112),
        (113, 128),
        (127, 128),
        (128, 128),
        // Above the top bucket: 129 B goes through `GC_malloc_kind` on
        // the custom kind. Boehm rounds up to the next 16-byte granule
        // (16 B over the request), giving 144.
        (129, 144),
    ];
    for &(size, expected) in cases {
        let size_s = size.to_string();
        let exp = format!("{expected}\n");
        run_args(&binary, &[&size_s, "scan"]).assert_is(0, exp.as_bytes(), b"");
        run_args(&binary, &[&size_s, "atom"]).assert_is(0, exp.as_bytes(), b"");
    }
}

/// An impossibly large request panics with `out of memory` on stderr and
/// exits with code 101: the fast path returns null to `ty_alloc_fixed`,
/// which calls `out_of_memory` (DESIGN §5.2 + `crates/runtime/src/lib.rs`).
/// The test runs as its own subprocess so the panic exit does not kill
/// the harness.
fn impossibly_large_request_exits_with_code_101(cc: &Compiler) {
    let source = r#"
import std.env;

@link("probe.o")
extern gc_probe {
    fn probe_fixed_size(size: int) -> int;
}

fn main() {
    # Larger than any machine's address space: forces a null return
    # from the fast path, which panics with `out of memory`.
    let huge = 1 << 60;
    let _ = gc_probe.probe_fixed_size(huge);
    print(0);
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "oom_subprocess", source);
    let out = run_args(&binary, &[]);
    assert_eq!(
        out.status.code(),
        Some(101),
        "oom: expected exit 101, got {out:?}"
    );
    let stderr = std::str::from_utf8(&out.stderr).unwrap_or("");
    assert!(
        stderr.contains("panic: out of memory"),
        "oom: expected `panic: out of memory` on stderr, got {stderr:?}"
    );
}

/// A scanned chain of 16-byte structs linked only through the tail word
/// survives across several explicit `GC_gcollect()` calls, with no
/// `TYPHOON_GC_STRESS` set: the `drain_fixed_heads` pre-mark callback
/// drops bucket chains before each mark so the atomic chain cannot keep
/// a dangling link, and the scanned-kind descriptor covers the whole
/// block, so the tail pointer remains visible. Runs the collection
/// through `probe_force_collect` so the test does not rely on Boehm
/// deciding to collect on its own, and reads back `GC_get_gc_no()` to
/// prove collections actually ran.
fn scanned_chain_survives_non_stress_collections(cc: &Compiler) {
    let source = r#"
import std.env;

@link("probe.o")
extern gc_probe {
    fn probe_force_collect();
    fn probe_gc_no() -> int;
}

struct Node {
    marker: int,
    tail: Node | None,
}

fn build_chain(n: int) -> Node {
    let head = Node(marker=0, tail=None);
    let mut cur = head;
    let mut i: int = 1;
    while i < n {
        let next = Node(marker=i, tail=None);
        cur.tail = next;
        cur = next;
        i = i + 1;
    }
    return head;
}

fn walk(head: Node) -> int {
    let mut cur: Node | None = head;
    let mut sum: int = 0;
    while True {
        if cur is None { return sum; }
        let node = cur;
        sum = sum + node.marker;
        cur = node.tail;
    }
    return sum;
}

fn main() {
    let head = build_chain(1024);
    let before = gc_probe.probe_gc_no();
    let mut round: int = 0;
    while round < 4 {
        gc_probe.probe_force_collect();
        # Keep allocating so refills exercise the bucket path after the
        # pre-mark callback has drained each chain.
        let mut filler: list<int> = [];
        let mut k: int = 0;
        while k < 1000 {
            filler.append(k);
            k = k + 1;
        }
        let sum = walk(head);
        if sum != 523776 { print(-1, round); return; }
        round = round + 1;
    }
    let after = gc_probe.probe_gc_no();
    # 1024 * 1023 / 2 = 523776; delta >= 4 because we forced four collections.
    print(walk(head), after - before);
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "nonstress_chain", source);
    let out = run_args(&binary, &[]);
    assert_eq!(out.status.code(), Some(0), "nonstress chain: {out:?}");
    assert_eq!(out.stderr, b"", "nonstress chain: {out:?}");
    let text = std::str::from_utf8(&out.stdout).expect("utf-8 stdout");
    let fields: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(fields.len(), 2, "nonstress chain stdout: {text:?}");
    assert_eq!(
        fields[0], "523776",
        "nonstress chain: chain walk returned wrong sum ({text:?})"
    );
    let delta: i64 = fields[1]
        .parse()
        .unwrap_or_else(|_| panic!("delta is an int: {text:?}"));
    assert!(
        delta >= 4,
        "nonstress chain: expected at least 4 forced collections, got {delta}"
    );
}
