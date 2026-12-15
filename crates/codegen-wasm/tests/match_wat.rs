//! WAT snapshots pinning how a `match` lowers (RFC-0008 §4.8 #2, §4.11 #3):
//! a test on an enum is one `br_table` indexed by its tag; a test on an
//! `int` is a `br_table` indexed by the offset from the smallest literal,
//! after an unsigned bounds check, when the literals are close together,
//! and one `i64.eq` per literal otherwise; and an arm several paths reach
//! runs from one switch on the arm the decision tree chose.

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
fn an_enum_match_is_one_br_table_on_the_tag() {
    let wat = wat("\
enum Dir {
    North
    East
    South
    West
}

fn turn(d: Dir) -> Dir {
    match d {
        Dir.North => { return Dir.East }
        Dir.East => { return Dir.South }
        Dir.South => { return Dir.West }
        Dir.West => { return Dir.North }
    }
}

fn main() {
    match turn(Dir.North) {
        Dir.East => { print(\"east\") }
        _ => { print(\"other\") }
    }
}
");
    assert_contains(&wat, &["(func $ty_user_turn (;", "br_table"]);
    insta::assert_snapshot!(wat);
}

#[test]
fn an_int_match_is_a_checked_br_table_or_a_chain() {
    let wat = wat("\
fn dense(n: int) -> str {
    match n {
        -1 => { return \"minus-one\" }
        1 | 2 | 3 => { return \"small\" }
        _ => { return \"other\" }
    }
}

fn sparse(n: int) -> str {
    match n {
        1 => { return \"one\" }
        100 => { return \"hundred\" }
        10000 => { return \"ten-thousand\" }
        _ => { return \"other\" }
    }
}

fn main() {
    print(dense(2), sparse(100))
}
");
    assert_contains(&wat, &["i64.lt_u", "br_table", "i64.const 10000", "i64.eq"]);
    insta::assert_snapshot!(wat);
}
