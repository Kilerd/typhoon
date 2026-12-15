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

/// Compiles `src` to WAT, panicking with the rendered diagnostics on failure.
#[track_caller]
fn wat(src: &str) -> String {
    let module = typhoon_codegen_wasm::compile_to_wasm("main.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    wasmprinter::print_bytes(&module).expect("the module prints")
}

#[track_caller]
fn assert_contains(wat: &str, needles: &[&str]) {
    for needle in needles {
        assert!(wat.contains(needle), "missing `{needle}` in:\n{wat}");
    }
}

#[test]
fn tier_1_is_an_i32_tag() {
    let wat = wat("\
@derive(Repr)
enum Color {
    Red
    Green
    Blue
}

fn pick(n: int) -> Color {
    if n == 0 {
        return Color.Red
    }
    return Color.Blue
}

fn main() {
    print(repr(pick(1)))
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
enum Token {
    Int(int)
    Flag(bool)
    End
}

fn make(n: int) -> Token {
    if n == 0 {
        return Token.End
    }
    if n == 1 {
        return Token.Flag(True)
    }
    return Token.Int(n)
}

fn main() {
    print(make(2) == Token.Int(2))
}
");
    assert_contains(&wat, &["(result i32 i32 i64)", "br_table"]);
    insta::assert_snapshot!(wat);
}

#[test]
fn tier_3_is_a_heap_object_singleton_or_null() {
    let wat = wat("\
enum Expr {
    Num(int)
    Neg(Expr)
    Zero
}

fn build(n: int) -> Expr {
    if n == 0 {
        return Expr.Zero
    }
    return Expr.Neg(Expr.Num(n))
}

fn maybe(n: int) -> Expr | None {
    if n < 0 {
        return None
    }
    return build(n)
}

fn main() {
    print(maybe(1) is None)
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

enum Num {
    Int(int)
    Flag(bool)
}

enum Text {
    Str(str)
    Flag(bool)
}

fn main() {
    let a = Flat(t=Num.Int(1))
    let b = Named(t=Text.Str(\"x\"))
    print(a is a, b is b)
}
");
    let main = &wat[wat.find("(func $ty_user_main").expect("main is defined")..];
    // `Num` has no `ptr` slot and `Text` has one, so only `Named` is scanned.
    let atomic = main.find("call $ty_alloc_atomic").expect("Flat is atomic");
    let scanned = main.find("call $ty_alloc\n").expect("Named is scanned");
    assert!(atomic < scanned, "{main}");
}
