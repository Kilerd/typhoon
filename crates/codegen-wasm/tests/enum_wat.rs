//! WAT snapshots pinning the three enum layout tiers (RFC-0008 §4.7,
//! §4.11 #3):
//!
//! * Tier 1: a value is its `i32` tag, and the derived `__repr__` is a
//!   `br_table` over it;
//! * Tier 2: the tag and the slots flattened into separate values, the
//!   inactive slots zero;
//! * Tier 3: a unit variant is a singleton `_start` writes with the string
//!   literals, a payload variant one allocation sized to it
//!   (`ty_alloc_atomic` when it holds no pointer), and `E | None` the null
//!   pointer.

#[path = "common/wat.rs"]
mod common;

use common::{assert_contains, wat};

#[test]
fn tier_1_is_an_i32_tag() {
    let wat = wat("\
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
        &wat,
        &["(func $ty_user_pick (;", "(result i32)", "br_table"],
    );
    insta::assert_snapshot!(wat);
}

#[test]
fn tier_2_is_flattened_with_zeroed_slots() {
    let wat = wat("\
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
    assert_contains(&wat, &["(result i32 i32 i64)", "br_table"]);
    insta::assert_snapshot!(wat);
}

#[test]
fn tier_3_is_a_heap_object_singleton_or_null() {
    let wat = wat("\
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
        &wat,
        &["call $ty_alloc_atomic", "call $ty_alloc\n", "i32.eqz"],
    );
    insta::assert_snapshot!(wat);
}

#[test]
fn a_struct_declared_before_its_enum_field_knows_its_pointers() {
    let wat = wat("\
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
    let main = &wat[wat.find("(func $ty_user_main").expect("main is defined")..];
    // `Num` has no `ptr` slot and `Text` has one, so only `Named` is scanned.
    let atomic = main.find("call $ty_alloc_atomic").expect("Flat is atomic");
    let scanned = main.find("call $ty_alloc\n").expect("Named is scanned");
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

fn fn_body<'a>(wat: &'a str, name: &str) -> &'a str {
    let marker = format!("(func $ty_user_{name} ");
    let start = wat
        .find(&marker)
        .unwrap_or_else(|| panic!("missing {name}"));
    let rest = &wat[start..];
    let end = rest.find("\n  )\n").map_or(rest.len(), |i| i + 5);
    &rest[..end]
}

fn assert_alloc(wat: &str, name: &str, scanned: bool) {
    let fn_wat = fn_body(wat, name);
    let (want, forbid) = if scanned {
        ("call $ty_alloc\n", "call $ty_alloc_atomic")
    } else {
        ("call $ty_alloc_atomic", "call $ty_alloc\n")
    };
    assert!(fn_wat.contains(want), "{name} must call {want}:\n{fn_wat}");
    assert!(
        !fn_wat.contains(forbid),
        "{name} must not call {forbid}:\n{fn_wat}"
    );
}

#[test]
fn generic_enum_field_allocations_hold_in_either_declaration_order_and_box() {
    let wat = wat(GENERIC_ENUM_ALLOC_SRC);
    for name in [
        "make_before_ptr",
        "make_after_ptr",
        "make_box_ptr",
        "make_holder_str",
    ] {
        assert_alloc(&wat, name, true);
    }
    for name in [
        "make_before_flat",
        "make_after_flat",
        "make_box_flat",
        "make_ping_cycle",
        "make_pong_cycle",
    ] {
        assert_alloc(&wat, name, false);
    }
}
