//! Tests for the custom-kind fast path behind `ty_alloc_fixed[_atomic]`
//! (DESIGN §5.2): no padding, chain-safety guards for both kinds,
//! exact bucket rounding, survival under `TYPHOON_GC_STRESS`.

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

/// Base probe fixture: measurement helpers with no `constructor`,
/// so these probes do not disturb the start-callback or per-size
/// cache. Every probe takes integers only.
const BASE_PROBE_C: &str = r#"
#include <stdint.h>
#include <stddef.h>
#include <string.h>

typedef void (*gc_start_cb)(void);

extern size_t GC_size(const void *obj);
extern int GC_get_all_interior_pointers(void);
extern unsigned long GC_get_gc_no(void);
extern void GC_gcollect(void);
extern gc_start_cb GC_get_start_callback(void);
extern void GC_set_start_callback(gc_start_cb cb);
extern void *ty_alloc_fixed(size_t);
extern void *ty_alloc_fixed_atomic(size_t);
extern void *ty_alloc(size_t);
extern void *ty_alloc_atomic(size_t);
extern void GC_register_finalizer_no_order(void *, void (*)(void *, void *),
                                           void *, void (**)(void *, void *),
                                           void **);

int64_t probe_fixed_size(int64_t size) { return (int64_t)GC_size(ty_alloc_fixed((size_t)size)); }
int64_t probe_fixed_atomic_size(int64_t size) { return (int64_t)GC_size(ty_alloc_fixed_atomic((size_t)size)); }
int64_t probe_default_size(int64_t size) { return (int64_t)GC_size(ty_alloc((size_t)size)); }
int64_t probe_default_atomic_size(int64_t size) { return (int64_t)GC_size(ty_alloc_atomic((size_t)size)); }
int64_t probe_interior_pointers(void) { return (int64_t)GC_get_all_interior_pointers(); }
int64_t probe_gc_no(void) { return (int64_t)GC_get_gc_no(); }
void probe_force_collect(void) { GC_gcollect(); }
/// Non-NULL start callback means the runtime's drain callback is on.
int64_t probe_start_callback_is_installed(void) { return GC_get_start_callback() != NULL ? 1 : 0; }
int64_t probe_edge_scan(int64_t size) { return (int64_t)GC_size(ty_alloc_fixed((size_t)size)); }
int64_t probe_edge_atom(int64_t size) { return (int64_t)GC_size(ty_alloc_fixed_atomic((size_t)size)); }

/// Write-dirty + reuse. A `noinline` helper writes `0xAA` and
/// returns `~(uintptr_t)p` so the conservative scan sees no pointer.
/// Stack scrub + forced GC (asserts gc_no advanced), then search for
/// a reused tag that reads back zero. 1 success, 0 no reuse, -1
/// dirty, -2 gc_no did not advance.
__attribute__((noinline))
static uintptr_t probe_alloc_write_tag(int64_t size) {
    size_t sz = (size_t)size;
    unsigned char *p = (unsigned char *)ty_alloc_fixed(sz);
    for (size_t j = 0; j < sz; j++) { p[j] = 0xAA; }
    return ~(uintptr_t)p;
}

__attribute__((noinline))
static void probe_scrub_stack(void) {
    volatile uintptr_t buf[512];
    for (int i = 0; i < 512; i++) { buf[i] = 0; }
    __asm__ __volatile__("" :: "r"(buf) : "memory");
}
int64_t probe_scanned_dirty_reuse(int64_t size, int64_t max_attempts) {
    size_t sz = (size_t)size;
    enum { CAND = 256 };
    uintptr_t tags[CAND];
    for (int i = 0; i < CAND; i++) { tags[i] = probe_alloc_write_tag(size); }
    probe_scrub_stack();
    unsigned long gc_no_before = GC_get_gc_no();
    GC_gcollect();
    if (GC_get_gc_no() <= gc_no_before) { return -2; }
    for (int64_t attempt = 0; attempt < max_attempts; attempt++) {
        volatile unsigned char *q = (volatile unsigned char *)ty_alloc_fixed(sz);
        uintptr_t qt = ~(uintptr_t)q;
        for (int i = 0; i < CAND; i++) {
            if (tags[i] == qt) {
                for (size_t j = 0; j < sz; j++) {
                    if (q[j] != 0) { return -1; }
                }
                return 1;
            }
        }
    }
    return 0;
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

/// Classify the prior-finalizer report with presetted sentinel
/// outputs. Returns 1 with poison (prior fn+cd), 0 without (both
/// nulled); -1 sentinel preserved, -2/-3 inconsistent half-sets.
static void probe_sentinel_fn(void *obj, void *data) { (void)obj; (void)data; }
static void probe_noop_finalizer(void *obj, void *data) { (void)obj; (void)data; }
int64_t probe_had_prior_finalizer(int64_t size, int64_t atomic) {
    void *p = atomic ? ty_alloc_fixed_atomic((size_t)size)
                     : ty_alloc_fixed((size_t)size);
    void (*old_fn)(void *, void *) = probe_sentinel_fn;
    void *old_cd = (void *)(uintptr_t)0x1;
    GC_register_finalizer_no_order(p, probe_noop_finalizer, NULL, &old_fn, &old_cd);
    if (old_fn == probe_sentinel_fn) { return -1; }
    if (old_fn == NULL) {
        return old_cd == NULL ? 0 : -2;
    }
    return old_cd != NULL ? 1 : -3;
}

/// Stress-count: gc_no delta across `n` scanned/atomic allocations.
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

struct FixedChainNode { int64_t marker; struct FixedChainNode *tail; };

/// Build a scanned 16-byte tail-pointer chain, walk it across a
/// forced `GC_gcollect`. Asserts `sizeof(Node) == 16`,
/// `offsetof(Node, tail) == 8`, `GC_size == 16` at head/middle/tail,
/// `GC_get_gc_no` strictly advanced, exact node count. Returns the
/// marker sum on success, a negative sentinel per failing assert.
int64_t probe_scanned_chain_survival(int64_t n) {
    if (sizeof(struct FixedChainNode) != 16) { return -1; }
    if (offsetof(struct FixedChainNode, tail) != 8) { return -2; }
    struct FixedChainNode *head =
        (struct FixedChainNode *)ty_alloc_fixed(sizeof(struct FixedChainNode));
    head->marker = 0; head->tail = NULL;
    struct FixedChainNode *cur = head;
    struct FixedChainNode *mid = NULL;
    for (int64_t i = 1; i < n; i++) {
        struct FixedChainNode *next =
            (struct FixedChainNode *)ty_alloc_fixed(sizeof(struct FixedChainNode));
        next->marker = i; next->tail = NULL;
        cur->tail = next;
        cur = next;
        if (i == n / 2) { mid = next; }
    }
    if (GC_size(head) != 16) { return -3; }
    if (mid != NULL && GC_size(mid) != 16) { return -4; }
    if (GC_size(cur) != 16) { return -5; }
    unsigned long gc_no_before = GC_get_gc_no();
    GC_gcollect();
    if (GC_get_gc_no() <= gc_no_before) { return -6; }
    int64_t sum = 0;
    int64_t count = 0;
    for (struct FixedChainNode *p = head; p != NULL; p = p->tail) {
        sum += p->marker;
        count++;
    }
    if (count != n) { return -7; }
    return sum;
}

/// Continuous sweep 0..=129, both entry points, 4 live blocks per
/// (size, kind). Writes a per-(sz, slot, byte) XOR byte and reads it
/// back on every block, plus a pairwise-distinct check over all `2 *
/// 130 * 4` addresses. `strict_bucket_size != 0` asserts exact bucket
/// `GC_size`; under `TYPHOON_GC_STRESS` the alloc goes through
/// `GC_malloc_kind` which may pad, so the pass drops to `>= max(sz,
/// 1)`. 1 on success, negative on fail.
int64_t probe_dual_entry_continuous_hold(int64_t strict_bucket_size) {
    enum { N = 130, K = 4 };
    void *scan[N][K];
    void *atom[N][K];
    for (int sz = 0; sz < N; sz++) {
        for (int i = 0; i < K; i++) {
            scan[sz][i] = ty_alloc_fixed((size_t)sz);
            atom[sz][i] = ty_alloc_fixed_atomic((size_t)sz);
            if (sz > 0) {
                unsigned char *s = (unsigned char *)scan[sz][i];
                unsigned char *a = (unsigned char *)atom[sz][i];
                for (int j = 0; j < sz; j++) {
                    unsigned char pat =
                        (unsigned char)((sz & 0xff) ^ (i & 0xff) ^ (j & 0xff));
                    s[j] = pat;
                    a[j] = (unsigned char)(pat ^ 0xA5);
                }
            }
        }
    }
    for (int sz = 1; sz < N; sz++) {
        for (int i = 0; i < K; i++) {
            unsigned char *s = (unsigned char *)scan[sz][i];
            unsigned char *a = (unsigned char *)atom[sz][i];
            for (int j = 0; j < sz; j++) {
                unsigned char pat =
                    (unsigned char)((sz & 0xff) ^ (i & 0xff) ^ (j & 0xff));
                if (s[j] != pat) { return -(sz * 100 + i); }
                if (a[j] != (unsigned char)(pat ^ 0xA5)) {
                    return -(1000 + sz * 10 + i);
                }
            }
        }
    }
    static const size_t BUCKETS[8] = {16, 32, 48, 64, 80, 96, 112, 128};
    for (int sz = 0; sz < N; sz++) {
        size_t min_sz = sz == 0 ? 1u : (size_t)sz;
        for (int i = 0; i < K; i++) {
            size_t ss = GC_size(scan[sz][i]);
            size_t aa = GC_size(atom[sz][i]);
            if (strict_bucket_size) {
                if (sz <= 128) {
                    int idx = sz == 0 ? 0 : (int)(((size_t)sz - 1) >> 4);
                    if (ss != BUCKETS[idx]) { return -2000 - sz; }
                    if (aa != BUCKETS[idx]) { return -3000 - sz; }
                } else {
                    if (ss < 129) { return -4000 - sz; }
                    if (aa < 129) { return -5000 - sz; }
                }
            } else {
                if (ss < min_sz) { return -2000 - sz; }
                if (aa < min_sz) { return -3000 - sz; }
            }
        }
    }
    void *all[2 * N * K];
    int m = 0;
    for (int sz = 0; sz < N; sz++) {
        for (int i = 0; i < K; i++) {
            all[m++] = scan[sz][i];
            all[m++] = atom[sz][i];
        }
    }
    for (int a = 0; a < m; a++) {
        for (int b = a + 1; b < m; b++) {
            if (all[a] == all[b]) { return -6000 - a; }
        }
    }
    return 1;
}

static volatile int probe_dummy_ticks = 0;
static void probe_dummy_start_cb(void) { probe_dummy_ticks++; }

/// Callback-swap safety; one run per `first_kind` (0 = scanned,
/// 1 = atomic). Prime both buckets (warm `GC_size == 16`, one byte
/// each), snapshot non-NULL `orig`, swap to the counting dummy, GC,
/// SAVE `after` + `ticks` and restore `orig` FIRST, then assert
/// `after > before && ticks >= 1`. The first post-swap 16 B request
/// on `first_kind` must land via single-block `GC_malloc_kind`:
/// strictly `GC_get_all_interior_pointers() != 0 && GC_size == 32`.
/// Each `fresh` block is written as it is allocated; a final sweep
/// re-reads every warm/fresh byte and checks pairwise-distinct
/// addresses across all 32 blocks.
int64_t probe_swap_callback_sequence(int64_t first_kind) {
    enum { WARM = 8, FRESH = 8 };
    void *scan_warm[WARM];
    void *atom_warm[WARM];
    for (int i = 0; i < WARM; i++) {
        scan_warm[i] = ty_alloc_fixed(16);
        atom_warm[i] = ty_alloc_fixed_atomic(16);
        if (GC_size(scan_warm[i]) != 16) { return -10 - i; }
        if (GC_size(atom_warm[i]) != 16) { return -20 - i; }
        ((unsigned char *)scan_warm[i])[0] = (unsigned char)(0x80 | i);
        ((unsigned char *)atom_warm[i])[0] = (unsigned char)(0xC0 | i);
    }
    gc_start_cb orig = GC_get_start_callback();
    if (orig == NULL) { return -1; }
    probe_dummy_ticks = 0;
    GC_set_start_callback(probe_dummy_start_cb);
    unsigned long gc_no_before = GC_get_gc_no();
    GC_gcollect();
    unsigned long gc_no_after = GC_get_gc_no();
    int ticks = probe_dummy_ticks;
    GC_set_start_callback(orig);
    if (gc_no_after <= gc_no_before) { return -2; }
    if (ticks < 1) { return -3; }
    if (GC_get_all_interior_pointers() == 0) { return -4; }
    void *scan_fresh[FRESH];
    void *atom_fresh[FRESH];
    void **first_slot = first_kind == 0 ? &scan_fresh[0] : &atom_fresh[0];
    *first_slot = first_kind == 0 ? ty_alloc_fixed(16) : ty_alloc_fixed_atomic(16);
    if (GC_size(*first_slot) != 32) { return -5; }
    ((unsigned char *)*first_slot)[7] = (unsigned char)(first_kind == 0 ? 0x10 : 0x20);
    void **second_slot = first_kind == 0 ? &atom_fresh[0] : &scan_fresh[0];
    *second_slot = first_kind == 0 ? ty_alloc_fixed_atomic(16) : ty_alloc_fixed(16);
    ((unsigned char *)*second_slot)[7] = (unsigned char)(first_kind == 0 ? 0x20 : 0x10);
    for (int i = 1; i < FRESH; i++) {
        scan_fresh[i] = ty_alloc_fixed(16);
        ((unsigned char *)scan_fresh[i])[7] = (unsigned char)(0x10 | i);
        atom_fresh[i] = ty_alloc_fixed_atomic(16);
        ((unsigned char *)atom_fresh[i])[7] = (unsigned char)(0x20 | i);
    }
    for (int i = 0; i < FRESH; i++) {
        if (((unsigned char *)scan_fresh[i])[7] != (unsigned char)(0x10 | i)) { return -30 - i; }
        if (((unsigned char *)atom_fresh[i])[7] != (unsigned char)(0x20 | i)) { return -40 - i; }
    }
    for (int i = 0; i < WARM; i++) {
        if (((unsigned char *)scan_warm[i])[0] != (unsigned char)(0x80 | i)) { return -50 - i; }
        if (((unsigned char *)atom_warm[i])[0] != (unsigned char)(0xC0 | i)) { return -60 - i; }
    }
    void *all[2 * WARM + 2 * FRESH];
    int m = 0;
    for (int i = 0; i < WARM; i++) { all[m++] = scan_warm[i]; all[m++] = atom_warm[i]; }
    for (int i = 0; i < FRESH; i++) { all[m++] = scan_fresh[i]; all[m++] = atom_fresh[i]; }
    for (int a = 0; a < m; a++) {
        for (int b = a + 1; b < m; b++) {
            if (all[a] == all[b]) { return -200 - a; }
        }
    }
    return 1;
}

/// Allocate 16 B, record `GC_size`; force GC (asserting gc_no
/// advanced); allocate another 16 B. Returns `size * 10 + (a != b)`,
/// tests expect 161; -1 if gc_no did not advance.
int64_t probe_scanned_cross_gc(void) {
    void *a = ty_alloc_fixed(16);
    size_t sz = GC_size(a);
    unsigned long before = GC_get_gc_no();
    GC_gcollect();
    if (GC_get_gc_no() <= before) { return -1; }
    void *b = ty_alloc_fixed(16);
    return (int64_t)(sz * 10 + (a != b ? 1 : 0));
}
int64_t probe_atomic_cross_gc(void) {
    void *a = ty_alloc_fixed_atomic(16);
    size_t sz = GC_size(a);
    unsigned long before = GC_get_gc_no();
    GC_gcollect();
    if (GC_get_gc_no() <= before) { return -1; }
    void *b = ty_alloc_fixed_atomic(16);
    return (int64_t)(sz * 10 + (a != b ? 1 : 0));
}
"#;

/// Preinstall fixture: a C constructor pre-registers its own start
/// callback before `ty_rt_init`. Only the preinstalled-callback test
/// links this; every other binary uses `BASE_PROBE_C`.
const PREINSTALL_PROBE_C: &str = r#"
#include <stdint.h>
#include <stddef.h>

typedef void (*gc_start_cb)(void);

extern void GC_init(void);
extern void GC_set_start_callback(gc_start_cb cb);
extern void GC_gcollect(void);
extern size_t GC_size(const void *obj);
extern void *ty_alloc_fixed(size_t);
extern gc_start_cb GC_get_start_callback(void);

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
        continuous_sweep_holds_both_kinds_live,
        scanned_blocks_are_zero_before_write_across_refills,
        scanned_block_is_reused_after_collection_and_reads_as_zero,
        impossibly_large_request_exits_with_code_101,
        scanned_bucket_chain_survives_cross_gc,
        atomic_bucket_chain_survives_cross_gc,
        scanned_chain_walk_survives_internal_collection,
        callback_swap_sequence_safe_under_cache_fallback,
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

/// Baseline sanity: the base fixture sees the runtime's start
/// callback installed, so the per-size cache is on everywhere.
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

/// Default kinds keep the one trailing byte of padding that
/// `GC_all_interior_pointers = 1` requires. Covers both entry points.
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

/// 16-byte scanned chain with the tail pointer in word 1 survives
/// repeated collections. The scanned kind's full-length descriptor
/// keeps the tail word visible to the collector. Also runs under
/// `TYPHOON_GC_STRESS=16,poison`.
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

/// Continuous 0..=129 sweep on both entry points, 4 live blocks per
/// (size, kind). The C probe writes a per-(sz, slot, byte) XOR byte
/// and reads it back on every block, plus a pairwise-distinct check
/// across all `2 * 130 * 4` addresses. `strict_bucket_size = 1`
/// asserts exact bucket `GC_size`; under `TYPHOON_GC_STRESS` the
/// alloc goes through `GC_malloc_kind` which may pad, so the pass
/// drops to `>= max(sz, 1)`.
fn continuous_sweep_holds_both_kinds_live(cc: &Compiler) {
    let source = r#"
import std.env;
@link("probe.o")
extern gc_probe { fn probe_dual_entry_continuous_hold(strict: int) -> int; }
fn main() {
    let args = env.args();
    let strict = int.parse(args[0]).expect("strict");
    print(gc_probe.probe_dual_entry_continuous_hold(strict));
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "continuous_sweep", source);
    run_args(&binary, &["1"]).assert_is(0, b"1\n", b"");
    for stress in ["16", "16,poison"] {
        run_with_stress(&binary, stress, &["0"]).assert_is(0, b"1\n", b"");
    }
}

/// Scanned blocks read as all-zero before any write, across both
/// in-bucket and above-bucket sizes, with counts large enough to
/// force multiple chain refills.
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

/// Reuse evidence: a `noinline` helper writes `0xAA` to a scanned
/// block and returns `~(uintptr_t)p` (an obfuscated pattern the
/// collector cannot mistake for a root). The caller forces a GC,
/// asserts `GC_get_gc_no()` advanced, then re-allocates until one
/// request lands at the original address and reads every byte as
/// zero. Runs under plain / `=16` / `=16,poison`.
fn scanned_block_is_reused_after_collection_and_reads_as_zero(cc: &Compiler) {
    let source = r#"
import std.env;
@link("probe.o")
extern gc_probe {
    fn probe_scanned_dirty_reuse(size: int, max_attempts: int) -> int;
}
fn main() {
    let args = env.args();
    let size = int.parse(args[0]).expect("size");
    print(gc_probe.probe_scanned_dirty_reuse(size, 65536));
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "dirty_reuse", source);
    for stress in ["", "16", "16,poison"] {
        run_with_stress(&binary, stress, &["16"]).assert_is(0, b"1\n", b"");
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

/// Scanned bucket survives one `GC_gcollect` between two 16 B
/// allocations. The normal start callback drains every head on the
/// collection, so the second 16 B lands in an empty bucket and goes
/// through the usual batched refill (not a mismatch fallback): first
/// `GC_size == 16`, second's address differs. No stress, no
/// preinstalled callback.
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

/// Atomic bucket chain survives one `GC_gcollect` — the drain
/// callback together with the per-kind `gc_no` guard rejects any
/// chain whose collection count has changed, so the pop falls back
/// to `GC_malloc_kind` without dereferencing `*p`.
fn atomic_bucket_chain_survives_cross_gc(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_atomic_cross_gc() -> int; }
fn main() { print(gc_probe.probe_atomic_cross_gc()); }
"#;
    let (_scratch, binary) = build_with_probe(cc, "atomic_cross", source);
    run_args(&binary, &[]).assert_is(0, b"161\n", b"");
}

/// 1024-node scanned chain across a forced GC. The C probe asserts
/// `sizeof(Node) == 16`, `offsetof(Node, tail) == 8`, `GC_size ==
/// 16` at head/middle/tail, `GC_get_gc_no` advanced, exact node
/// count 1024 and sum `523776`.
fn scanned_chain_walk_survives_internal_collection(cc: &Compiler) {
    let source = r#"
@link("probe.o")
extern gc_probe { fn probe_scanned_chain_survival(n: int) -> int; }
fn main() { print(gc_probe.probe_scanned_chain_survival(1024)); }
"#;
    let (_scratch, binary) = build_with_probe(cc, "chain_walk", source);
    run_args(&binary, &[]).assert_is(0, b"523776\n", b"");
}

/// Swap-callback safety. Runs twice in independent subprocesses,
/// one per `first_kind`. The C probe restores the original callback
/// FIRST (right after the dummy-callback collection), THEN does the
/// first `fresh` 16 B request on `first_kind`: the chain still holds
/// a stale head whose `gc_no_slot` is behind the just-bumped counter,
/// so the mismatch guard discards it and the request must land via
/// single-block `GC_malloc_kind` (strictly `GC_size == 32` under
/// `GC_all_interior_pointers = 1`).
fn callback_swap_sequence_safe_under_cache_fallback(cc: &Compiler) {
    let source = r#"
import std.env;
@link("probe.o")
extern gc_probe { fn probe_swap_callback_sequence(first_kind: int) -> int; }
fn main() {
    let args = env.args();
    let first = int.parse(args[0]).expect("first_kind");
    print(gc_probe.probe_swap_callback_sequence(first));
}
"#;
    let (_scratch, binary) = build_with_probe(cc, "swap_cb", source);
    run_args(&binary, &["0"]).assert_is(0, b"1\n", b"");
    run_args(&binary, &["1"]).assert_is(0, b"1\n", b"");
}

/// Stress loop must cross `GC_get_gc_no` at least `1024 / 16 = 64`
/// times on the stressed path; plain still exits 0 with a lower delta.
fn stress_counts_body(cc: &Compiler, kind: &str, probe: &str) {
    let source = format!(
        r#"
@link("probe.o")
extern gc_probe {{ fn {probe}(n: int) -> int; }}
fn main() {{ print(gc_probe.{probe}(1024)); }}
"#
    );
    let parse = |b: &[u8]| -> i64 { std::str::from_utf8(b).unwrap().trim().parse().expect("int") };
    let (_scratch, binary) = build_with_probe(cc, &format!("stress_{kind}"), &source);
    let out = run_with_stress(&binary, "16", &[]);
    assert_eq!(out.status.code(), Some(0), "stress {kind}: {out:?}");
    let delta = parse(&out.stdout);
    assert!(delta >= 64, "stress {kind}: {delta} < 64");
    let plain = run_args(&binary, &[]);
    assert_eq!(plain.status.code(), Some(0), "plain {kind}: {plain:?}");
    let base = parse(&plain.stdout);
    assert!(delta > base, "stress ({delta}) must beat plain ({base})");
}

fn scanned_stress_counts_collections(cc: &Compiler) {
    stress_counts_body(cc, "scan", "probe_stress_count_scan");
}
fn atomic_stress_counts_collections(cc: &Compiler) {
    stress_counts_body(cc, "atom", "probe_stress_count_atom");
}

/// The probe presets `(old_fn, old_cd)` to sentinel values before
/// `GC_register_finalizer_no_order`, so a registration that quietly
/// failed (still sentinel) is distinguished from one that cleared
/// them (plain mode). Returns `1` under `=16,poison` (prior
/// finalizer and non-null client data) and `0` under `=16`
/// (both outputs nulled). Any other value is a bug.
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

/// Isolated preinstall test: its own binary with the preinstall fixture.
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
    assert_eq!(out.stderr, b"", "preinstalled stderr: {out:?}");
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
