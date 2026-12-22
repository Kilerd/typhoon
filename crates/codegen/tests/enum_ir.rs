//! LLVM IR snapshots pinning the three enum layout tiers (RFC-0008 §4.7,
//! §4.11 #3):
//!
//! * Tier 1: a value is its `i32` tag, and the derived `__repr__` is a
//!   `switch` over it;
//! * Tier 2: `%E.<n> = type { i32, slots... }`, built from a zero-filled
//!   aggregate so the inactive slots stay zero;
//! * Tier 3: a unit variant is a global singleton, a payload variant one
//!   allocation sized to it (`ty_alloc_atomic` when it holds no pointer), and
//!   `E | None` the null pointer.

#[path = "common/ir.rs"]
mod common;

use common::{assert_contains, ir};

#[test]
fn tier_1_is_an_i32_tag() {
    let ir = ir("\
@derive(Repr)
union Color {
    Red
    Green
    Blue
}

fn pick(n: int) -> Color {
    if n == 0 {
        return Color.Red;
    }
    return Color.Blue;
}

fn main() {
    print(repr(pick(1)));
}
");
    assert_contains(
        &ir,
        &[
            "define internal i32 @ty_user_pick(",
            "ret i32 0",
            "ret i32 2",
            "switch i64",
        ],
    );
    insta::assert_snapshot!(ir);
}

#[test]
fn tier_2_is_an_inline_aggregate_with_zeroed_slots() {
    let ir = ir("\
@derive(Eq)
union Token {
    Int(int)
    Flag(bool)
    End
}

fn make(n: int) -> Token {
    if n == 0 {
        return Token.End;
    }
    if n == 1 {
        return Token.Flag(True);
    }
    return Token.Int(n);
}

fn main() {
    print(make(2) == Token.Int(2));
}
");
    assert_contains(
        &ir,
        &[
            "%E.0 = type { i32, i8, i64 }",
            "define internal %E.0 @ty_user_make(",
            "insertvalue %E.0 zeroinitializer, i32 1, 0",
            "switch i64",
        ],
    );
    insta::assert_snapshot!(ir);
}

#[test]
fn tier_3_is_a_heap_object_singleton_or_null() {
    let ir = ir("\
union Expr {
    Num(int)
    Neg(Expr)
    Zero
}

fn build(n: int) -> Expr {
    if n == 0 {
        return Expr.Zero;
    }
    return Expr.Neg(Expr.Num(n));
}

fn maybe(n: int) -> Expr | None {
    if n < 0 {
        return None;
    }
    return build(n);
}

fn main() {
    print(maybe(1) is None);
}
");
    assert_contains(
        &ir,
        &[
            "%E.0.0 = type { i32, i64 }",
            "%E.0.1 = type { i32, ptr }",
            "@E.0.2 = private unnamed_addr constant %E.0.2 { i32 2 }, align 8",
            "define internal ptr @ty_user_build(",
            "@ty_alloc_atomic(i64 16)",
            "@ty_alloc(i64 16)",
            "ret ptr @E.0.2",
            "ret ptr null",
        ],
    );
    insta::assert_snapshot!(ir);
}

#[test]
fn a_struct_declared_before_its_enum_field_knows_its_pointers() {
    let ir = ir("\
struct Flat {
    t: Num
}

struct Named {
    t: Text
}

union Num {
    Int(int)
    Flag(bool)
}

union Text {
    Str(str)
    Flag(bool)
}

fn main() {
    let a = Flat(t=Num.Int(1));
    let b = Named(t=Text.Str(\"x\"));
    print(a is a, b is b);
}
");
    let main = &ir[ir.find("@ty_user_main()").expect("main is defined")..];
    // `Num` has no `ptr` slot and `Text` has one, so only `Named` is scanned.
    let atomic = main
        .find("@ty_alloc_atomic(i64 16)")
        .expect("Flat is atomic");
    let scanned = main.find("@ty_alloc(i64 16)").expect("Named is scanned");
    assert!(atomic < scanned, "{main}");
}

const GENERIC_ENUM_ALLOC_SRC: &str = "\
struct BeforePtr {
    p: Pair<WithStr>
}

struct BeforeFlat {
    p: Pair<OnlyScalar>
}

union Pair<T> {
    Both(T, T)
}

union WithStr {
    Text(str)
    Flag
}

union OnlyScalar {
    Num(int)
    Flag
}

struct AfterPtr {
    p: Pair<WithStr>
}

struct AfterFlat {
    p: Pair<OnlyScalar>
}

struct Box<T> {
    item: T
}

struct Holder<T> {
    p: Pair<T>
}

union Ping<T> {
    Stop(T)
    ToPong(Pong<T>)
}

union Pong<T> {
    Leaf(T)
    ToPing(Ping<T>)
}

fn make_before_ptr(s: str) -> BeforePtr {
    return BeforePtr(p=Pair.Both(WithStr.Text(s), WithStr.Flag));
}

fn make_after_ptr(s: str) -> AfterPtr {
    return AfterPtr(p=Pair.Both(WithStr.Text(s), WithStr.Flag));
}

fn make_before_flat(n: int) -> BeforeFlat {
    return BeforeFlat(p=Pair.Both(OnlyScalar.Num(n), OnlyScalar.Flag));
}

fn make_after_flat(n: int) -> AfterFlat {
    return AfterFlat(p=Pair.Both(OnlyScalar.Num(n), OnlyScalar.Flag));
}

fn make_box_ptr(s: str) -> bool {
    let b: Box<Pair<WithStr>> = Box(item=Pair.Both(WithStr.Text(s), WithStr.Flag));
    return b is b;
}

fn make_box_flat(n: int) -> bool {
    let b: Box<Pair<OnlyScalar>> = Box(item=Pair.Both(OnlyScalar.Num(n), OnlyScalar.Flag));
    return b is b;
}

fn make_holder_str(s: str) -> bool {
    let h: Holder<str> = Holder(p=Pair.Both(s, s));
    return h is h;
}

fn make_ping_cycle(n: int) -> bool {
    let p: Ping<int> = Ping.Stop(n);
    return match p {
        Ping.Stop(_) => { True }
        Ping.ToPong(_) => { False }
    };
}

fn make_pong_cycle(n: int) -> bool {
    let q: Pong<int> = Pong.Leaf(n);
    return match q {
        Pong.Leaf(_) => { True }
        Pong.ToPing(_) => { False }
    };
}

fn main() {
    let _ = make_before_ptr(\"a\");
    let _ = make_after_ptr(\"b\");
    let _ = make_before_flat(1);
    let _ = make_after_flat(2);
    print(
        make_box_ptr(\"c\"),
        make_box_flat(3),
        make_holder_str(\"d\"),
        make_ping_cycle(4),
        make_pong_cycle(5),
    );
}
";

fn fn_body<'a>(ir: &'a str, name: &str) -> &'a str {
    let needle = format!("@ty_user_{name}(");
    let start = ir
        .match_indices(&needle)
        .find_map(|(pos, _)| {
            let line_start = ir[..pos].rfind('\n').map_or(0, |i| i + 1);
            ir[line_start..pos]
                .starts_with("define ")
                .then_some(line_start)
        })
        .unwrap_or_else(|| panic!("missing definition for {name}"));
    let rest = &ir[start..];
    let end = rest.find("\n}\n").map_or(rest.len(), |i| i + 3);
    &rest[..end]
}

fn assert_alloc(ir: &str, name: &str, scanned: bool) {
    let fn_ir = fn_body(ir, name);
    let (want, forbid) = if scanned {
        ("@ty_alloc(", "@ty_alloc_atomic(")
    } else {
        ("@ty_alloc_atomic(", "@ty_alloc(")
    };
    assert!(fn_ir.contains(want), "{name} must call {want}:\n{fn_ir}");
    assert!(
        !fn_ir.contains(forbid),
        "{name} must not call {forbid}:\n{fn_ir}"
    );
}

#[test]
fn generic_enum_field_allocations_hold_in_either_declaration_order_and_box() {
    let ir = ir(GENERIC_ENUM_ALLOC_SRC);
    for name in [
        "make_before_ptr",
        "make_after_ptr",
        "make_box_ptr",
        "make_holder_str",
    ] {
        assert_alloc(&ir, name, true);
    }
    for name in [
        "make_before_flat",
        "make_after_flat",
        "make_box_flat",
        "make_ping_cycle",
        "make_pong_cycle",
    ] {
        assert_alloc(&ir, name, false);
    }
}

const ENUM_DICT_TIERS_SRC: &str = r#"
@derive(Eq, Hash, Repr)
union Color {
    Red
    Blue
}

@derive(Repr)
union HandUnit {
    A
    B
}

impl Eq for HandUnit {
    fn __eq__(self, other: Self) -> bool {
        match (self, other) {
            (HandUnit.A, HandUnit.A) => { return True; }
            (HandUnit.B, HandUnit.B) => { return True; }
            _ => { return False; }
        }
    }
}

impl Hash for HandUnit {
    fn __hash__(self) -> int {
        return 1;
    }
}

@derive(Eq, Hash)
union FlatVal {
    Zero
    Num(int)
}

@derive(Eq, Hash)
union PtrVal {
    Empty
    Text(str)
}

@derive(Eq, Hash)
union Tree {
    Leaf
    Node(Tree)
}

fn use_tier1_derived(c: Color) -> int {
    let d = {Color.Red: 1};
    return d[c];
}

fn use_tier1_hand(u: HandUnit) -> int {
    let d = {HandUnit.A: 1};
    return d[u];
}

fn use_tier2_flat(v: FlatVal) -> int {
    let d = {FlatVal.Num(1): 1};
    return d[v];
}

fn use_tier2_ptr(v: PtrVal) -> int {
    let d = {PtrVal.Text("a"): 1};
    return d[v];
}

fn use_tier3(t: Tree) -> int {
    let d = {Tree.Leaf: 1};
    return d[t];
}

fn main() {
    print(
        use_tier1_derived(Color.Red),
        use_tier1_hand(HandUnit.A),
        use_tier2_flat(FlatVal.Num(1)),
        use_tier2_ptr(PtrVal.Text("a")),
        use_tier3(Tree.Leaf),
    );
}
"#;

#[test]
fn enum_dict_keys_three_tiers_descriptors_and_probes() {
    let ir = ir(ENUM_DICT_TIERS_SRC);
    // Tier 1 derived: KEY_I32 = 6, zero callbacks, non-panicking find + key_missing.
    let t1 = fn_body(&ir, "use_tier1_derived");
    assert!(
        t1.contains("@ty_dict_new(i64 6, i64 8, i64 8, i8 1)"),
        "{t1}"
    );
    assert!(t1.contains("@ty_dict_find("), "{t1}");
    assert!(t1.contains("@ty_dict_key_missing("), "{t1}");
    assert!(!t1.contains("@ty_dict_get("), "{t1}");
    assert!(!t1.contains("@ty_dict_probe"), "{t1}");

    // Tier 1 hand (16455), Tier 2 flat (33031), Tier 2 ptr 64-bit (98567), Tier 3 (5).
    for (name, desc) in [
        ("use_tier1_hand", 16455u64),
        ("use_tier2_flat", 33031u64),
        ("use_tier2_ptr", 98567u64),
        ("use_tier3", 5u64),
    ] {
        let body = fn_body(&ir, name);
        let want = format!("@ty_dict_new(i64 {desc}, i64 8, i64 8, i8 1)");
        assert!(body.contains(&want), "{name}: {body}");
        assert!(body.contains("@ty_dict_probe_slot("), "{name}: {body}");
    }
    assert!(
        ir.contains("declare ptr @ty_dict_probe_key_ptr(ptr, i64)"),
        "{ir}"
    );
    assert!(
        ir.contains("declare ptr @ty_dict_probe_key(ptr, i64)"),
        "{ir}"
    );
}

#[test]
fn pure_enum_dict_key_uses_key_i32_without_derive() {
    let src = "\
enum Color {
    Red
    Blue
}

fn lookup(c: Color) -> int {
    let d = {Color.Red: 1};
    return d[c];
}

fn main() {
    print(lookup(Color.Red));
}
";
    let ir = ir(src);
    let body = fn_body(&ir, "lookup");
    assert!(
        body.contains("@ty_dict_new(i64 6, i64 8, i64 8, i8 1)"),
        "{body}"
    );
    assert!(body.contains("@ty_dict_find("), "{body}");
    assert!(body.contains("@ty_dict_key_missing("), "{body}");
    assert!(!body.contains("@ty_dict_get("), "{body}");
    assert!(!ir.contains("@ty_dict_probe"), "{ir}");
}
