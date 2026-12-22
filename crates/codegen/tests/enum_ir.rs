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
enum Color {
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
enum Token {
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
enum Expr {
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

enum Num {
    Int(int)
    Flag(bool)
}

enum Text {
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

#[test]
fn generic_enum_field_allocations_hold_in_either_declaration_order_and_box() {
    let ir = ir("\
struct BeforePtr {
    p: Pair<WithStr>
}

struct BeforeFlat {
    p: Pair<OnlyScalar>
}

enum Pair<T> {
    One(T)
    Two(T)
}

enum WithStr {
    Text(str)
    Flag(bool)
}

enum OnlyScalar {
    Num(int)
    Flag(bool)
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

fn make_before_ptr(s: str) -> BeforePtr {
    return BeforePtr(p=Pair.One(WithStr.Text(s)));
}

fn make_after_ptr(s: str) -> AfterPtr {
    return AfterPtr(p=Pair.One(WithStr.Text(s)));
}

fn make_box_ptr(s: str) -> Box<Pair<WithStr>> {
    return Box(item=Pair.One(WithStr.Text(s)));
}

fn make_before_flat(n: int) -> BeforeFlat {
    return BeforeFlat(p=Pair.One(OnlyScalar.Num(n)));
}

fn make_after_flat(n: int) -> AfterFlat {
    return AfterFlat(p=Pair.One(OnlyScalar.Num(n)));
}

fn make_box_flat(n: int) -> Box<Pair<OnlyScalar>> {
    return Box(item=Pair.One(OnlyScalar.Num(n)));
}

fn main() {
    let _ = make_before_ptr(\"a\");
    let _ = make_after_ptr(\"b\");
    let _ = make_box_ptr(\"c\");
    let _ = make_before_flat(1);
    let _ = make_after_flat(2);
    let _ = make_box_flat(3);
}
");
    let body = |name: &str| {
        let marker = format!("define internal ptr @ty_user_{name}(");
        let start = ir.find(&marker).unwrap_or_else(|| panic!("missing {name}"));
        let rest = &ir[start..];
        let end = rest.find("\n}\n").map_or(rest.len(), |i| i + 3);
        &rest[..end]
    };
    for name in ["make_before_ptr", "make_after_ptr", "make_box_ptr"] {
        let fn_ir = body(name);
        assert!(
            fn_ir.contains("@ty_alloc("),
            "{name} must use scanned ty_alloc:\n{fn_ir}"
        );
        assert!(
            !fn_ir.contains("@ty_alloc_atomic("),
            "{name} must not use ty_alloc_atomic:\n{fn_ir}"
        );
    }
    for name in ["make_before_flat", "make_after_flat", "make_box_flat"] {
        let fn_ir = body(name);
        assert!(
            fn_ir.contains("@ty_alloc_atomic("),
            "{name} must use ty_alloc_atomic:\n{fn_ir}"
        );
        assert!(
            !fn_ir.contains("@ty_alloc("),
            "{name} must not use scanned ty_alloc:\n{fn_ir}"
        );
    }
}
