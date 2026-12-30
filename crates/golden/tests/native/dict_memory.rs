//! What was taken out of a `dict` is not kept alive by the place where it was.
//!
//! An entry that is removed stays in the array of the entries until the table is
//! built anew, which happens only when an insertion finds that array full. The
//! collector scans all of it, so the program clears the place of a value when it
//! takes the value out. A program that only reads the values and forgets them
//! shows nothing wrong, so this asks the collector.

use std::fmt::Write as _;

use crate::compiler::Compiler;
use crate::heap::output_of;
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        popped_values_of_every_layout_are_freed,
        popped_values_are_freed_for_every_kind_of_key,
    ]
}

/// How many entries each table has.
const COUNT: usize = 100;

/// How many bytes the large values have at least.
const LARGE: usize = 20_000;

const DECLARATIONS: &str = r#"
@link("probe.o")
extern gc { fn probe_live_bytes() -> int; }

@derive(Eq)
struct Named {
    text: str
    number: int
}

# Stored in the entry itself.
@derive(Eq)
union Word {
    Nothing
    Text(str)
}

# On the heap, since it has itself in it.
@derive(Eq)
union Tree {
    Leaf
    Node(left: Tree, text: str, right: Tree)
}

@derive(Eq, Hash)
struct Place {
    x: int
    y: int
}

fn text(i: int) -> str {
    return "".join(["0123456789" for _ in range(LARGE // 10)]) + f"{i}";
}

fn numbers(i: int) -> list<int> {
    return [i for _ in range(LARGE // 8)];
}
"#;

/// A type of the values, a small value and a large one, which may use `i`.
type Layout = (&'static str, &'static str, &'static str);

const LAYOUTS: [Layout; 12] = [
    ("str", r#""""#, "text(i)"),
    ("list<int>", "[]", "numbers(i)"),
    ("bytes", "bytes()", "text(i).encode()"),
    (
        "Named",
        r#"Named(text="", number=0)"#,
        "Named(text=text(i), number=i)",
    ),
    ("str | None", "None", "text(i)"),
    ("list<int> | None", "None", "numbers(i)"),
    ("tuple<int, str>", r#"(0, "")"#, "(i, text(i))"),
    ("tuple<bool, str> | None", "None", "(True, text(i))"),
    ("Word", "Word.Nothing", "Word.Text(text(i))"),
    (
        "Tree",
        "Tree.Leaf",
        "Tree.Node(left=Tree.Leaf, text=text(i), right=Tree.Leaf)",
    ),
    ("Result<str, int>", "Err(0)", "Ok(text(i))"),
    ("list<str>", "[]", "[text(i), text(-i)]"),
];

/// A type of the keys, and the key of the entry `i`. `ascii` and `wide` have
/// four characters for each entry.
const KEYS: [(&str, &str); 7] = [
    ("int", "i * 7919"),
    ("str", r#"f"key {i}""#),
    ("str", "ascii[4 * i:4 * i + 4]"),
    ("str", "wide[4 * i:4 * i + 4]"),
    ("tuple<int, str>", r#"(i, f"key {i}")"#),
    ("Place", "Place(x=i, y=-i)"),
    ("tuple<bool, int>", "(i % 2 == 0, i)"),
];

/// The two forms, with a default and without one.
const FORMS: [&str; 2] = ["d.pop(KEY)", "d.pop(KEY, SMALL)"];

/// The functions of the case `number`, which fill a table, take everything out
/// of it, and print what was in use in between.
///
/// The table has all its entries, with small values, before the first look at the
/// heap, and has room for some more. So it is not built anew from then on. The
/// last line uses it once more: it was there when the heap was looked at last.
fn case(number: usize, (key, at): (&str, &str), layout: Layout, form: &str) -> String {
    let (value, small, large) = layout;
    let pop = form.replace("KEY", at).replace("SMALL", small);
    format!(
        r#"
fn fill_{number}(d: dict<{key}, {value}>, ascii: str, wide: str) {{
    for i in range(COUNT) {{ d[{at}] = {large}; }}
}}

# How many of the values were the right ones.
fn drain_{number}(d: dict<{key}, {value}>, ascii: str, wide: str) -> int {{
    let mut right = 0;
    for i in range(COUNT) {{
        let expected: {value} = {large};
        if {pop} == expected {{ right += 1; }}
    }}
    return right;
}}

fn case_{number}(ascii: str, wide: str) {{
    let d: dict<{key}, {value}> = {{}};
    for i in range(COUNT) {{ d[{at}] = {small}; }}
    let empty = gc.probe_live_bytes();
    fill_{number}(d, ascii, wide);
    let full = gc.probe_live_bytes() - empty;
    let right = drain_{number}(d, ascii, wide);
    let left = gc.probe_live_bytes() - empty;
    let count = len(d);
    for i in range(1) {{ d[{at}] = {small}; }}
    print(full, left, right, count, len(d));
}}
"#
    )
}

/// Runs both forms for all `cases` in one program and checks what they print.
fn check(compiler: &Compiler, cases: &[((&str, &str), Layout)]) {
    let mut program =
        format!("const COUNT: int = {COUNT};\nconst LARGE: int = {LARGE};\n{DECLARATIONS}");
    let mut names = Vec::new();
    let mut calls = String::new();
    for &(key, layout) in cases {
        for form in FORMS {
            let number = names.len();
            program.push_str(&case(number, key, layout, form));
            writeln!(calls, "    case_{number}(ascii, wide);").expect("a line");
            names.push(format!(
                "`{form}` with the key `{}` and `{}`",
                key.1, layout.0
            ));
        }
    }
    write!(
        program,
        r#"
fn main() {{
    let ascii = "".join([f"{{1000 + i}}" for i in range(COUNT)]);
    let wide = "".join([f"é{{100 + i}}" for i in range(COUNT)]);
{calls}}}
"#
    )
    .expect("the last function");

    let printed = output_of(compiler, &program, &[]);
    let lines: Vec<&str> = printed.lines().collect();
    assert_eq!(lines.len(), names.len(), "{printed}");
    let mut wrong = Vec::new();
    for (name, line) in names.iter().zip(lines) {
        let numbers: Vec<i64> = line
            .split_whitespace()
            .map(|word| word.parse().expect("a number"))
            .collect();
        let [full, left, right, count, after] = numbers[..] else {
            panic!("{name}: not five numbers: {line}");
        };
        assert_eq!(
            (right, count, after),
            (COUNT as i64, 0, 1),
            "{name}: right values, entries at the end, and after one more"
        );
        // The collector may take some number for an address, and the last value may
        // still be in a register, so a few of them can be there. A few less can be
        // new, since those of the case before may be gone only now.
        let all = (COUNT * LARGE) as i64;
        if left > all / 4 {
            wrong.push(format!("{name}: {left} bytes of {full} are still there"));
        } else if full < all / 4 * 3 {
            wrong.push(format!("{name}: only {full} bytes for the large values"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn popped_values_of_every_layout_are_freed(compiler: &Compiler) {
    let cases: Vec<_> = LAYOUTS.iter().map(|&layout| (KEYS[0], layout)).collect();
    check(compiler, &cases);
}

fn popped_values_are_freed_for_every_kind_of_key(compiler: &Compiler) {
    let cases: Vec<_> = KEYS.iter().map(|&key| (key, LAYOUTS[0])).collect();
    check(compiler, &cases);
}
