//! Tests for the custom-kind fast path behind `ty_alloc_fixed[_atomic]`
//! (DESIGN §5.2): no interior-pointer padding, correct chain-safety
//! guards for both kinds, exact bucket rounding, and survival under
//! `TYPHOON_GC_STRESS`. Mounted from `alloc_elision.rs` via `#[path]`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use crate::build::clang;
use crate::compiler::{Compiler, GC_STRESS};
use crate::proc::{RawRun, run_raw};
use crate::run::{Test, tests};
use crate::scratch::Scratch;

const LIMIT: Duration = Duration::from_secs(60);
const CLANG_LIMIT: Duration = Duration::from_secs(60);

/// Base probe fixture: measurement helpers without any
/// `__attribute__((constructor))` so these probes do not disturb the
/// start-callback or the per-size cache. Every probe takes integers
/// only.
const BASE_PROBE_C: &str = r#"
#include <stdint.h>
#include <stddef.h>
#include <string.h>

extern size_t GC_size(const void *obj);
extern int GC_get_all_interior_pointers(void);
extern unsigned long GC_get_gc_no(void);
extern void GC_gcollect(void);
extern void *(*GC_get_start_callback(void))(void);
extern void *ty_alloc_fixed(size_t);
extern void *ty_alloc_fixed_atomic(size_t);
extern void *ty_alloc(size_t);
extern void *ty_alloc_atomic(size_t);
extern void GC_register_finalizer_no_order(void *, void (*)(void *, void *),
                                           void *, void (**)(void *, void *),
                                           void **);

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
int64_t probe_gc_no(void) {
    return (int64_t)GC_get_gc_no();
}
void probe_force_collect(void) { GC_gcollect(); }

/// `GC_get_start_callback() != NULL` — i.e. the runtime's own
/// `drain_fixed_heads` is installed and the per-size cache is active.
int64_t probe_start_callback_is_installed(void) {
    return GC_get_start_callback() != NULL ? 1 : 0;
}

int64_t probe_edge_scan(int64_t size) {
    return (int64_t)GC_size(ty_alloc_fixed((size_t)size));
}
int64_t probe_edge_atom(int64_t size) {
    return (int64_t)GC_size(ty_alloc_fixed_atomic((size_t)size));
}

/// Allocate `n` scanned blocks of `size`, writing `0xAA` to every byte
/// of each, and discard all references. After an explicit
/// `GC_gcollect`, allocate `m` more at the same size and read every
/// byte through `volatile` — any non-zero byte raises `dirty`.
int64_t probe_scanned_zero_after_reuse(int64_t size, int64_t n, int64_t m) {
    size_t sz = (size_t)size;
    for (int64_t i = 0; i < n; i++) {
        unsigned char *p = (unsigned char *)ty_alloc_fixed(sz);
        memset(p, 0xAA, sz);
    }
    GC_gcollect();
    int64_t dirty = 0;
    for (int64_t i = 0; i < m; i++) {
        volatile unsigned char *p = (volatile unsigned char *)ty_alloc_fixed(sz);
        for (size_t j = 0; j < sz; j++) {
            if (p[j] != 0) { dirty++; break; }
        }
    }
    return dirty;
}

/// Allocate `n` scanned blocks of `size` and check every byte reads 0
/// before any write (through `volatile` so the LLVM `alloc,zeroed`
/// attribute cannot fold the check out). `n` is chosen large enough
/// that chain refill is exercised more than once.
int64_t probe_scanned_zero_before_write(int64_t size, int64_t n) {
    size_t sz = (size_t)size;
    int64_t nonzero = 0;
    for (int64_t i = 0; i < n; i++) {
        volatile unsigned char *p = (volatile unsigned char *)ty_alloc_fixed(sz);
        for (size_t j = 0; j < sz; j++) {
            if (p[j] != 0) { nonzero++; break; }
        }
    }
    return nonzero;
}

/// Allocate a stack-local array of `N <= 32` live scanned blocks at
/// `size`, write a unique interleaved pattern, verify it reads back,
/// and count distinct addresses. Returns `n` on success; a negative
/// value if any byte did not match.
int64_t probe_alive_distinct_self(int64_t size, int64_t n) {
    void *kept[32];
    size_t sz = (size_t)size;
    if (n > 32) { return -999; }
    for (int64_t i = 0; i < n; i++) {
        unsigned char *p = (unsigned char *)ty_alloc_fixed(sz);
        for (size_t j = 0; j < sz; j++) {
            p[j] = (unsigned char)(((i & 0xf) << 4) | (j & 0xf));
        }
        kept[i] = p;
    }
    for (int64_t i = 0; i < n; i++) {
        unsigned char *p = (unsigned char *)kept[i];
        for (size_t j = 0; j < sz; j++) {
            if (p[j] != (unsigned char)(((i & 0xf) << 4) | (j & 0xf))) { return -1; }
        }
    }
    int64_t distinct = 0;
    for (int64_t i = 0; i < n; i++) {
        int uniq = 1;
        for (int64_t k = 0; k < i; k++) {
            if (kept[i] == kept[k]) { uniq = 0; break; }
        }
        distinct += uniq;
    }
    return distinct;
}

/// Allocate one `size`-byte block (scanned when `atomic == 0`, else
/// atomic), then register a no-op finalizer and ask Boehm for the one
/// that was already there. Returns 1 if the previous finalizer was
/// non-null (poison mode), 0 otherwise.
static void probe_noop_finalizer(void *obj, void *data) { (void)obj; (void)data; }
int64_t probe_had_prior_finalizer(int64_t size, int64_t atomic) {
    void *p = atomic ? ty_alloc_fixed_atomic((size_t)size)
                     : ty_alloc_fixed((size_t)size);
    void (*old_fn)(void *, void *) = probe_noop_finalizer;
    void *old_cd = NULL;
    GC_register_finalizer_no_order(p, probe_noop_finalizer, NULL, &old_fn, &old_cd);
    return old_fn != NULL ? 1 : 0;
}

/// Stress-count: snap `GC_get_gc_no` before and after `n` scanned
/// (or atomic) allocations and return the delta.
int64_t probe_stress_count_scan(int64_t n) {
    unsigned long before = GC_get_gc_no();
    for (int64_t i = 0; i < n; i++) { (void)ty_alloc_fixed(16); }
    return (int64_t)(GC_get_gc_no() - before);
}
int64_t probe_stress_count_atom(int64_t n) {
    unsigned long before = GC_get_gc_no();
    for (int64_t i = 0; i < n; i++) { (void)ty_alloc_fixed_atomic(16); }
    return (int64_t)(GC_get_gc_no() - before);
}

/// Build a scanned 16-byte chain where only word 1 links to the next
/// node, walk it across a forced `GC_gcollect`, return the sum of
/// markers. Any miscollected node inflates the sum.
int64_t probe_scanned_chain_survival(int64_t n) {
    struct Node { int64_t marker; struct Node *tail; };
    struct Node *head = (struct Node *)ty_alloc_fixed(sizeof(struct Node));
    head->marker = 0; head->tail = NULL;
    struct Node *cur = head;
    for (int64_t i = 1; i < n; i++) {
        struct Node *next = (struct Node *)ty_alloc_fixed(sizeof(struct Node));
        next->marker = i; next->tail = NULL;
        cur->tail = next;
        cur = next;
    }
    GC_gcollect();
    int64_t sum = 0;
    for (struct Node *p = head; p != NULL; p = p->tail) { sum += p->marker; }
    return sum;
}

/// Allocate one 16 B scanned (or atomic) block, record its `GC_size`
/// and address; force a collection; allocate another 16 B block.
/// Returns `size * 10 + (a != b ? 1 : 0)` — tests expect `161`.
int64_t probe_scanned_cross_gc(void) {
    void *a = ty_alloc_fixed(16);
    size_t sz = GC_size(a);
    GC_gcollect();
    void *b = ty_alloc_fixed(16);
    return (int64_t)(sz * 10 + (a != b ? 1 : 0));
}
int64_t probe_atomic_cross_gc(void) {
    void *a = ty_alloc_fixed_atomic(16);
    size_t sz = GC_size(a);
    GC_gcollect();
    void *b = ty_alloc_fixed_atomic(16);
    return (int64_t)(sz * 10 + (a != b ? 1 : 0));
}
"#;

/// Preinstall fixture: a C constructor pre-registers its own start
/// callback before `ty_rt_init`. Only the preinstalled-callback test
/// uses this source; every other probe binary links `BASE_PROBE_C` so
/// the per-size cache is on.
const PREINSTALL_PROBE_C: &str = r#"
#include <stdint.h>
#include <stddef.h>

extern void GC_init(void);
extern void GC_set_start_callback(void (*cb)(void));
extern void GC_gcollect(void);
extern size_t GC_size(const void *obj);
extern void *ty_alloc_fixed(size_t);
extern void *(*GC_get_start_callback(void))(void);

static volatile int64_t PREINSTALLED_TICKS = 0;
static void (*PREINSTALLED_CALLBACK)(void) = 0;
static void preinstalled_start_cb(void) { PREINSTALLED_TICKS++; }

__attribute__((constructor))
static void preinstall_callback(void) {
    GC_init();
    GC_set_start_callback(preinstalled_start_cb);
    PREINSTALLED_CALLBACK = preinstalled_start_cb;
}

int64_t probe_start_callback_is_preinstalled(void) {
    return GC_get_start_callback() == PREINSTALLED_CALLBACK ? 1 : 0;
}
int64_t probe_preinstalled_ticks(void) { return PREINSTALLED_TICKS; }
void probe_force_collect(void) { GC_gcollect(); }
int64_t probe_fixed_size(int64_t size) {
    return (int64_t)GC_size(ty_alloc_fixed((size_t)size));
}
"#;

pub(super) fn tests() -> Vec<Test> {
    tests![
        base_probe_sees_drain_callback_installed,
        fixed_scanned_block_sizes_match_bucket,
        fixed_atomic_block_sizes_match_bucket,
        default_kind_keeps_padding,
        large_fixed_struct_above_last_bucket_still_works,
        tail_word_pointer_in_16byte_struct_survives_gc_stress,
        atomic_fixed_struct_contents_survive_gc_stress,
        edge_sizes_0_to_129_round_to_expected_buckets,
        every_bucket_size_blocks_are_live_distinct_and_patterned,
        scanned_blocks_are_zero_before_write_across_refills,
        scanned_blocks_are_zero_after_reuse,
        impossibly_large_request_exits_with_code_101,
        scanned_bucket_chain_survives_cross_gc,
        atomic_bucket_chain_survives_cross_gc,
        scanned_chain_walk_survives_internal_collection,
        scanned_stress_counts_collections,
        atomic_stress_counts_collections,
        poison_finalizer_is_registered_only_with_poison_mode,
        preinstalled_start_callback_is_kept_and_fires,
    ]
}

fn run_args(program: &Path, args: &[&str]) -> RawRun {
    let mut command = Command::new(program);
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

enum Fixture {
    Base,
    Preinstall,
}

fn build_probe_object(scratch: &Scratch, fixture: &Fixture) -> PathBuf {
    let c_path = scratch.join("probe.c");
    let source = match fixture {
        Fixture::Base => BASE_PROBE_C,
        Fixture::Preinstall => PREINSTALL_PROBE_C,
    };
    fs::write(&c_path, source).expect("write probe.c");
    let obj_path = scratch.join("probe.o");
    let mut command = clang();
    command.args(["-O2", "-c"]).arg(&c_path);
    command.arg("-o").arg(&obj_path);
    let raw = run_raw(&mut command, b"", CLANG_LIMIT);
    assert_eq!(
        raw.status.code(),
        Some(0),
        "clang -c failed on {}: {raw:?}",
        c_path.display()
    );
    obj_path
}

fn build_with_probe_fixture(
    cc: &Compiler,
    name: &str,
    source: &str,
    fixture: Fixture,
) -> (Scratch, PathBuf) {
    let scratch = Scratch::new(&format!("alloc-fastpath-{name}"));
    let obj = build_probe_object(&scratch, &fixture);
    let source_dir = Scratch::new(&format!("alloc-fastpath-{name}-src"));
    fs::copy(&obj, source_dir.join("probe.o")).expect("copy probe.o");
    let src = source_dir.join(&format!("{name}.ty"));
    fs::write(&src, source).expect("write source");
    let binary = scratch.join(name);
    cc.build(&src, &binary, &[])
        .unwrap_or_else(|err| panic!("{name} did not compile:\n{err}"));
    (scratch, binary)
}

fn build_with_probe(cc: &Compiler, name: &str, source: &str) -> (Scratch, PathBuf) {
    build_with_probe_fixture(cc, name, source, Fixture::Base)
}

/// Baseline sanity: the base probe fixture observes the runtime's own
/// start callback installed. Every later base-fixture test relies on
/// this invariant for the per-size cache to be on.
fn base_probe_sees_drain_callback_installed(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_start_callback_is_installed() -> int; }
fn main() { print(gc_probe.probe_start_callback_is_installed()); }
"#;
    let (_scratch, binary) = build_with_probe(cc, "callback_installed", source);
    run_args(&binary, &[]).assert_is(0, b"1\n", b"");
}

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

/// The default kinds keep the one trailing byte of padding
/// `GC_all_interior_pointers = 1` requires. Covers both entry points
/// so the probe functions are not dead code.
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

/// A chain of 16-byte scanned structs with the tail pointer in word 1
/// survives repeated collections. The scanned kind's full-length
/// descriptor keeps the tail word visible to the collector; the test
/// runs under `TYPHOON_GC_STRESS=16,poison` as well.
fn tail_word_pointer_in_16byte_struct_survives_gc_stress(cc: &Compiler) {
    let source = r#"
struct Node { marker: int, tail: Node | None }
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
    let head = build_chain(2000);
    let mut filler: list<int> = [];
    for i in range(80000) { filler.append(i); }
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
    for stress in ["", "16,poison"] {
        run_with_stress(&binary, stress, &[]).assert_is(0, b"1999000 80000\n", b"");
    }
}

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
    let mut filler: list<str> = [];
    for j in range(n) { filler.append(f"f{j}"); }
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

/// Continuous sweep over sizes 0..=129, on both entry points. 0..=128
/// come out at the bucket size (`.max(1) - 1) >> 4` → bucket table);
/// 129 goes through `GC_malloc_kind` and comes out `>= 129`.
fn edge_sizes_0_to_129_round_to_expected_buckets(cc: &Compiler) {
    let source = r#"
import std.env;
@link("probe.o")
extern gc_probe {
    fn probe_edge_scan(size: int) -> int;
    fn probe_edge_atom(size: int) -> int;
}
fn main() {
    let args = env.args();
    let size = int.parse(args[0]).expect("size");
    let mode = args[1];
    if mode == "scan" { print(gc_probe.probe_edge_scan(size)); }
    else { print(gc_probe.probe_edge_atom(size)); }
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "edge_sweep", source);
    for size in 0i64..=129 {
        let expected: i64 = if size <= 128 {
            let idx = ((size.max(1) - 1) >> 4) as usize;
            [16, 32, 48, 64, 80, 96, 112, 128][idx]
        } else {
            0
        };
        let size_s = size.to_string();
        for mode in ["scan", "atom"] {
            let out = run_args(&binary, &[&size_s, mode]);
            assert_eq!(out.status.code(), Some(0), "edge({size}, {mode}): {out:?}");
            assert_eq!(out.stderr, b"", "edge({size}, {mode}): {out:?}");
            let got: i64 = std::str::from_utf8(&out.stdout)
                .unwrap()
                .trim()
                .parse()
                .unwrap_or_else(|_| panic!("edge({size}, {mode}) stdout: {:?}", out.stdout));
            if size <= 128 {
                assert_eq!(got, expected, "edge({size}, {mode})");
            } else {
                assert!(got >= 129, "edge({size}, {mode}): {got} < 129");
            }
        }
    }
}

/// Hold 16 scanned blocks live per bucket size, write an interleaved
/// pattern and read it back, confirm the pointers are pairwise
/// distinct. The whole handshake is C-side, so `-O2` cannot elide the
/// allocation. Runs under plain and both `=16` / `=16,poison` modes.
fn every_bucket_size_blocks_are_live_distinct_and_patterned(cc: &Compiler) {
    let source = r#"
import std.env;
@link("probe.o")
extern gc_probe { fn probe_alive_distinct_self(size: int, n: int) -> int; }
fn main() {
    let args = env.args();
    let size = int.parse(args[0]).expect("size");
    print(gc_probe.probe_alive_distinct_self(size, 16));
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "alive_distinct", source);
    for &size in &[16i64, 32, 48, 64, 80, 96, 112, 128] {
        let size_s = size.to_string();
        for stress in ["", "16", "16,poison"] {
            run_with_stress(&binary, stress, &[&size_s]).assert_is(0, b"16\n", b"");
        }
    }
}

/// Scanned blocks read as all-zero before the first write across
/// in-bucket and above-bucket sizes, with the per-block count large
/// enough to force multiple chain refills.
fn scanned_blocks_are_zero_before_write_across_refills(cc: &Compiler) {
    let source = r#"
import std.env;
@link("probe.o")
extern gc_probe { fn probe_scanned_zero_before_write(size: int, n: int) -> int; }
fn main() {
    let args = env.args();
    let size = int.parse(args[0]).expect("size");
    let n = int.parse(args[1]).expect("n");
    print(gc_probe.probe_scanned_zero_before_write(size, n));
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "zero_before_write", source);
    for &(size, n) in &[
        (16i64, 400i64),
        (32, 300),
        (64, 300),
        (128, 128),
        (129, 32),
        (160, 32),
    ] {
        let size_s = size.to_string();
        let n_s = n.to_string();
        for stress in ["", "16", "16,poison"] {
            run_with_stress(&binary, stress, &[&size_s, &n_s]).assert_is(0, b"0\n", b"");
        }
    }
}

/// Write `0xAA` into N scanned blocks, drop all references, force a
/// GC, allocate M more at the same size — every byte must still read
/// as 0. Covers the "block comes back to the cache" case.
fn scanned_blocks_are_zero_after_reuse(cc: &Compiler) {
    let source = r#"
import std.env;
@link("probe.o")
extern gc_probe {
    fn probe_scanned_zero_after_reuse(size: int, n: int, m: int) -> int;
}
fn main() {
    let args = env.args();
    let size = int.parse(args[0]).expect("size");
    let n = int.parse(args[1]).expect("n");
    let m = int.parse(args[2]).expect("m");
    print(gc_probe.probe_scanned_zero_after_reuse(size, n, m));
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "zero_after_reuse", source);
    for stress in ["", "16"] {
        run_with_stress(&binary, stress, &["16", "256", "128"]).assert_is(0, b"0\n", b"");
    }
}

fn impossibly_large_request_exits_with_code_101(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_fixed_size(size: int) -> int; }
fn main() {
    let huge = 1 << 60;
    let _ = gc_probe.probe_fixed_size(huge);
    print(0);
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "oom", source);
    let out = run_args(&binary, &[]);
    assert_eq!(out.status.code(), Some(101), "oom: {out:?}");
    let stderr = std::str::from_utf8(&out.stderr).unwrap_or("");
    assert!(
        stderr.contains("panic: out of memory"),
        "oom stderr: {stderr:?}"
    );
}

/// Scanned bucket survives one explicit `GC_gcollect` between two
/// 16 B allocations: the first's `GC_size` is exactly 16 and the
/// second allocation's address differs. No stress, no preinstalled
/// callback — the straight path through the per-size cache.
fn scanned_bucket_chain_survives_cross_gc(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_scanned_cross_gc() -> int; }
fn main() { print(gc_probe.probe_scanned_cross_gc()); }
"#;
    let (_scratch, binary) = build_with_probe(cc, "scanned_cross", source);
    // 16 * 10 + 1 = 161.
    run_args(&binary, &[]).assert_is(0, b"161\n", b"");
}

/// Atomic bucket chain survives one explicit `GC_gcollect` — the
/// `drain_fixed_heads` callback combined with the `atomic_gc_no`
/// guard rejects any chain whose collection count has changed, so
/// the pop falls back to `GC_malloc_kind` without dereferencing `*p`.
fn atomic_bucket_chain_survives_cross_gc(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_atomic_cross_gc() -> int; }
fn main() { print(gc_probe.probe_atomic_cross_gc()); }
"#;
    let (_scratch, binary) = build_with_probe(cc, "atomic_cross", source);
    run_args(&binary, &[]).assert_is(0, b"161\n", b"");
}

/// A 1024-node scanned chain walked across a forced `GC_gcollect`:
/// every node must survive through its tail-word pointer, so the
/// sum is `0 + 1 + ... + 1023 = 523776`.
fn scanned_chain_walk_survives_internal_collection(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_scanned_chain_survival(n: int) -> int; }
fn main() { print(gc_probe.probe_scanned_chain_survival(1024)); }
"#;
    let (_scratch, binary) = build_with_probe(cc, "chain_walk", source);
    run_args(&binary, &[]).assert_is(0, b"523776\n", b"");
}

/// A stress run over a pure `ty_alloc_fixed` loop must cross
/// `GC_get_gc_no()` many more times than a plain run.
fn scanned_stress_counts_collections(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_stress_count_scan(n: int) -> int; }
fn main() { print(gc_probe.probe_stress_count_scan(1024)); }
"#;
    let (_scratch, binary) = build_with_probe(cc, "stress_scan", source);
    let out = run_with_stress(&binary, "16", &[]);
    assert_eq!(out.status.code(), Some(0), "stress scan: {out:?}");
    let delta: i64 = std::str::from_utf8(&out.stdout)
        .unwrap()
        .trim()
        .parse()
        .expect("int");
    assert!(delta >= 50, "stress scan: {delta} < 50");
    let plain = run_args(&binary, &[]);
    let base: i64 = std::str::from_utf8(&plain.stdout)
        .unwrap()
        .trim()
        .parse()
        .expect("int");
    assert!(delta > base, "stress ({delta}) must beat plain ({base})");
}

fn atomic_stress_counts_collections(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_stress_count_atom(n: int) -> int; }
fn main() { print(gc_probe.probe_stress_count_atom(1024)); }
"#;
    let (_scratch, binary) = build_with_probe(cc, "stress_atom", source);
    let out = run_with_stress(&binary, "16", &[]);
    assert_eq!(out.status.code(), Some(0), "stress atom: {out:?}");
    let delta: i64 = std::str::from_utf8(&out.stdout)
        .unwrap()
        .trim()
        .parse()
        .expect("int");
    assert!(delta >= 50, "stress atom: {delta} < 50");
    let plain = run_args(&binary, &[]);
    let base: i64 = std::str::from_utf8(&plain.stdout)
        .unwrap()
        .trim()
        .parse()
        .expect("int");
    assert!(delta > base, "stress ({delta}) must beat plain ({base})");
}

/// With `=16,poison` the fixed allocator must register a poison
/// finalizer on every block: a second `GC_register_finalizer_no_order`
/// then sees a non-null previous finalizer. Without `,poison` it sees
/// null.
fn poison_finalizer_is_registered_only_with_poison_mode(cc: &Compiler) {
    let source = r#"
import std.env;
@link("probe.o")
extern gc_probe { fn probe_had_prior_finalizer(size: int, atomic: int) -> int; }
fn main() {
    let args = env.args();
    let atom = int.parse(args[0]).expect("atom");
    print(gc_probe.probe_had_prior_finalizer(16, atom));
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "poison_fin", source);
    for atomic in ["0", "1"] {
        run_with_stress(&binary, "16,poison", &[atomic]).assert_is(0, b"1\n", b"");
        run_with_stress(&binary, "16", &[atomic]).assert_is(0, b"0\n", b"");
    }
}

/// Isolated preinstall test: its own binary with the preinstall
/// fixture, so no other probe binary sees the C constructor and the
/// per-size cache is on everywhere else.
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
    let sz = gc_probe.probe_fixed_size(16);
    print(kept, after - before, sz);
}
"#;
    let (_scratch, binary) =
        build_with_probe_fixture(cc, "preinstalled", source, Fixture::Preinstall);
    let out = run_args(&binary, &[]);
    assert_eq!(out.status.code(), Some(0), "preinstalled: {out:?}");
    let text = std::str::from_utf8(&out.stdout).unwrap();
    let fields: Vec<&str> = text.split_whitespace().collect();
    assert_eq!(fields.len(), 3, "preinstalled stdout: {text:?}");
    assert_eq!(
        fields[0], "1",
        "preinstalled callback was displaced: {text:?}"
    );
    let delta: i64 = fields[1].parse().unwrap();
    assert!(delta >= 1, "preinstalled callback never fired: {text:?}");
    // Batch off + size 16 goes through `GC_malloc_kind(16)` →
    // 32 B block (1-byte interior-pointer padding + granule rounding).
    assert_eq!(
        fields[2], "32",
        "fixed(16) must round to a 32 B kind block with batch off: {text:?}"
    );
}
