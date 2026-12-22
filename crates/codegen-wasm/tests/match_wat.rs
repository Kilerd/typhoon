//! WAT snapshots pinning how a `match` lowers (RFC-0008 §4.8 #2, §4.11 #3):
//! a test on an enum is one `br_table` indexed by its tag; a test on an
//! `int` is a `br_table` indexed by the offset from the smallest literal,
//! after an unsigned bounds check, when the literals are close together,
//! and one `i64.eq` per literal otherwise; and an arm several paths reach
//! runs from one switch on the arm the decision tree chose.

#[path = "common/wat.rs"]
mod common;

use common::{assert_contains, wat};

#[test]
fn an_enum_match_is_one_br_table_on_the_tag() {
    let wat = wat("\
union Dir {
    North
    East
    South
    West
}

fn turn(d: Dir) -> Dir {
    match d {
        Dir.North => { return Dir.East; }
        Dir.East => { return Dir.South; }
        Dir.South => { return Dir.West; }
        Dir.West => { return Dir.North; }
    }
}

fn main() {
    match turn(Dir.North) {
        Dir.East => { print(\"east\"); }
        _ => { print(\"other\"); }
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
        -1 => { return \"minus-one\"; }
        1 | 2 | 3 => { return \"small\"; }
        _ => { return \"other\"; }
    }
}

fn sparse(n: int) -> str {
    match n {
        1 => { return \"one\"; }
        100 => { return \"hundred\"; }
        10000 => { return \"ten-thousand\"; }
        _ => { return \"other\"; }
    }
}

fn main() {
    print(dense(2), sparse(100));
}
");
    assert_contains(&wat, &["i64.lt_u", "br_table", "i64.const 10000", "i64.eq"]);
    insta::assert_snapshot!(wat);
}

#[test]
fn the_density_of_an_int_switch_decides_its_table_at_both_bounds() {
    // Whether a `match` on `values` dispatches through a `br_table`: when
    // they span at most 256, and at most twice as many as there are.
    let table = |values: &[i64]| {
        let arms: String = values
            .iter()
            .map(|v| format!("        {v} => {{ return 1; }}\n"))
            .collect();
        wat(&format!(
            "fn f(n: int) -> int {{\n    match n {{\n{arms}        _ => {{ return 0; }}\n    }}\n}}\n\nfn main() {{\n    print(f(1));\n}}\n"
        ))
        .contains("br_table")
    };
    let evens: Vec<i64> = (0..=128).map(|i| 2 * i).collect();
    assert!(table(&evens), "129 values spanning 256");
    assert!(
        !table(&[evens.as_slice(), &[257]].concat()),
        "130 spanning 257"
    );
    let nine: Vec<i64> = (0..9).map(|i| 2 * i).collect();
    assert!(table(&[nine.as_slice(), &[20]].concat()), "10 spanning 20");
    assert!(!table(&[nine.as_slice(), &[21]].concat()), "10 spanning 21");
}
