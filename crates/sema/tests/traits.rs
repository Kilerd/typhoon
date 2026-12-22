//! Nominal traits, bounds and operator overloading (DESIGN 3.11): what the
//! checker lowers them to, and what the definition-time check of a bounded
//! item leaves behind (nothing).

#[path = "common/check.rs"]
mod common;

use common::check;
use typhoon_sema::dump_program;
use typhoon_sema::hir::{ExprKind, Program, Stmt};
use typhoon_sema::types::{StructId, Type};

#[track_caller]
fn ok(src: &str) -> Program {
    match check(src) {
        Ok(program) => program,
        Err(err) => panic!("expected the program to check:\n{err}"),
    }
}

#[track_caller]
fn rejects(src: &str, wanted: &[&str]) -> String {
    let rendered = match check(src) {
        Ok(_) => panic!("expected the program to be rejected"),
        Err(rendered) => rendered,
    };
    for want in wanted {
        assert!(
            rendered.contains(want),
            "diagnostics do not mention {want:?}:\n{rendered}"
        );
    }
    rendered
}

fn errors(rendered: &str) -> usize {
    rendered.matches("error: ").count()
}

const POINT: &str = "@derive(Eq, Ord, Hash, Repr)
struct Point {
    x: int
    y: int
}

";

#[test]
fn derived_methods_are_ordinary_functions() {
    let program = ok(&format!(
        "{POINT}fn main() {{\n    let p = Point(x=1, y=2);\n    print(p == p, p < p, hash(p));\n}}\n"
    ));
    let names: Vec<&str> = program.functions.iter().map(|f| f.name.as_str()).collect();
    for method in ["__eq__", "__lt__", "__hash__", "__repr__"] {
        let name = format!("Point.{method}");
        assert!(names.contains(&name.as_str()), "{names:?}");
    }
    // `p == p` is a direct call of the derived `__eq__`.
    let dump = dump_program(&program);
    assert!(dump.contains("Point.__eq__"), "{dump}");
}

#[test]
fn the_definition_check_leaves_nothing_behind() {
    let program = ok("trait Shape {
    fn area(self) -> float;
    fn twice(self) -> float {
        return 2.0 * self.area();
    }
}

struct Box<T: Shape> {
    item: T
}

impl<T: Shape> Box<T> {
    fn area(self) -> float {
        return self.item.area();
    }
}

fn total<T: Shape, U>(xs: list<T>, extra: U) -> float {
    let mut s = 0.0;
    for x in xs {
        s = s + x.twice();
    }
    return s;
}

fn main() {
    print(1);
}
");
    // No pseudo-class for `T`, `U` or `Self`, no `Box<T>` instance and no
    // function of the check survives into the program.
    for class in program.types.classes() {
        assert!(
            !["T", "U", "Self"].contains(&class.name.as_str()) && !class.name.contains('<'),
            "{}",
            class.name
        );
    }
    assert_eq!(program.functions.len(), 1, "only `main` is used");
    assert!(program.protocols.eq.is_empty() && program.protocols.repr.is_empty());
}

#[test]
fn containers_of_classes_register_their_protocols() {
    let program = ok(&format!(
        "{POINT}fn main() {{\n    let xs = [Point(x=1, y=2)];\n    print(xs, xs == xs, Point(x=0, y=0) in xs);\n}}\n"
    ));
    let point = program
        .types
        .classes()
        .iter()
        .position(|c| c.name == "Point")
        .expect("Point is declared");
    let point = StructId(point as u32);
    let eq = program
        .protocols
        .eq_of(point)
        .expect("`==` on a list<Point> needs Point.__eq__");
    assert_eq!(program.function(eq).name, "Point.__eq__");
    assert!(program.protocols.repr_of(point).is_some());
}

#[test]
fn reversed_comparisons_keep_left_to_right_evaluation() {
    let program = ok(&format!(
        "{POINT}fn main() {{\n    let a = Point(x=1, y=2);\n    let b = Point(x=2, y=0);\n    print(a > b);\n}}\n"
    ));
    let main = program.function(program.main);
    let Some(Stmt::Expr(print)) = main.body.stmts.last() else {
        panic!("main ends with the print");
    };
    let ExprKind::Print { args, .. } = &print.kind else {
        panic!("a print");
    };
    // `a > b` is `b.__lt__(a)`: the receiver is `b`, `a` is evaluated first.
    let ExprKind::Call {
        args, eval_order, ..
    } = &args[0].kind
    else {
        panic!("a call of __lt__: {:?}", args[0].kind);
    };
    assert_eq!(args.len(), 2);
    assert_eq!(eval_order, &[1, 0]);
}

#[test]
fn bounds_hold_for_builtin_types_per_the_table() {
    let ok_src = "fn h<T: Hash>(x: T) -> int {
    return hash(x);
}

fn o<T: Ord>(a: T, b: T) -> bool {
    return a < b;
}

fn r<T: Repr>(x: T) -> str {
    return repr(x);
}

fn ad<T: Add>(a: T, b: T) -> T {
    return a + b;
}

fn main() {
    let o_int: int | None = 1;
    print(h(1), h(True), h(\"s\"), h((1, \"a\")));
    print(o(1, 2), o(1.5, 2.5), o(\"a\", \"b\"), o(False, True), o((1, 2), (1, 3)));
    print(r([1]), r((1, \"a\")), r(o_int), r({\"k\": 1}));
    print(ad(1, 2), ad(1.5, 2.5), ad(\"a\", \"b\"), ad([1], [2]));
}
";
    let program = ok(ok_src);
    assert!(
        program.types.classes().iter().all(|c| c.name != "T"),
        "no opaque type survives"
    );
    for (call, ty) in [
        ("h(1.5)", "float"),
        ("h([1])", "list<int>"),
        ("o([1], [2])", "list<int>"),
        ("ad(1 == 1, True)", "bool"),
        // Deferred with `T | None` keys (DESIGN §3.11).
        ("h(o_int)", "int | None"),
        ("h((1, [2]))", "tuple<int, list<int>>"),
    ] {
        let src = ok_src.replace(
            "    print(o(1, 2)",
            &format!("    print({call});\n    print(o(1, 2)"),
        );
        rejects(
            &src,
            &[&format!("the type `{ty}` does not implement the trait")],
        );
    }
}

#[test]
fn a_bounded_template_with_an_error_reports_it_once() {
    let rendered = rejects(
        "fn f<T: Eq>(a: T) -> T {
    return a + a;
}

fn main() {
    print(f(1), f(2), f(\"x\"));
}
",
        &["`+` cannot be applied to `T`", "add the bound `T: Add`"],
    );
    assert_eq!(errors(&rendered), 1, "{rendered}");
}

#[test]
fn self_names_the_class() {
    let program = ok("struct Counter {
    n: int
}

impl Counter {
    fn same(self, other: Self) -> bool {
        return self.n == other.n;
    }
}

fn main() {
    print(Counter(n=1).same(Counter(n=1)));
}
");
    let same = program
        .functions
        .iter()
        .find(|f| f.name == "Counter.same")
        .expect("the method");
    let other = same.locals[same.params[1].index()].ty;
    assert!(matches!(program.types.get(other), Type::Struct(_)));
}

#[test]
fn class_keys_register_their_hash_and_probe() {
    let program = ok(&format!(
        "{POINT}fn main() {{\n    let s = {{Point(x=1, y=2)}};\n    print(Point(x=1, y=2) in s);\n}}\n"
    ));
    let point = program
        .types
        .classes()
        .iter()
        .position(|c| c.name == "Point")
        .expect("Point is declared");
    let point = StructId(point as u32);
    let hash = program
        .protocols
        .hash_of(point)
        .expect("a key class has its `__hash__`");
    assert_eq!(program.function(hash).name, "Point.__hash__");
    let probe = program
        .protocols
        .probe_of(point)
        .expect("and its probe function");
    let probe = program.function(probe);
    assert_eq!(probe.name, "probe<Point>");
    assert_eq!(probe.params.len(), 3);
    // The probe confirms each candidate by identity, then with the class's
    // `__eq__`, the stored key being the receiver.
    let dump = dump_program(&program);
    assert!(dump.contains("probe(table:set<Point>"), "{dump}");
    assert!(dump.contains("stored = key_at("), "{dump}");
    assert!(
        dump.contains("(stored:Point is key:Point):bool or Point.__eq__(stored:Point, key:Point)"),
        "{dump}"
    );
}

#[test]
fn sorted_over_an_ord_class_is_a_synthesized_merge_sort() {
    let program = ok(&format!(
        "{POINT}fn main() {{\n    print(sorted([Point(x=2, y=0), Point(x=1, y=0)]));\n}}\n"
    ));
    let sort = program
        .functions
        .iter()
        .find(|f| f.name == "sorted<Point>")
        .expect("a merge sort for Point");
    assert_eq!(program.types.name(sort.ret), "list<Point>");
    let dump = dump_program(&program);
    assert!(dump.contains("Point.__lt__("), "{dump}");
    // The runtime sort only sees scalars and flat tuples of them.
    assert!(!dump.contains("sorted(["), "{dump}");
}

#[test]
fn enum_keys_select_three_tiers_and_keep_scalar_predicates_false() {
    use typhoon_sema::types::{EnumId, TargetLayout, Type, TypeId};

    let program = ok(r#"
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
        return True;
    }
}

impl Hash for HandUnit {
    fn __hash__(self) -> int {
        return 0;
    }
}

@derive(Eq, Hash, Repr)
union PtrVal {
    Empty
    Text(str)
}

@derive(Eq, Hash, Repr)
union Tree {
    Leaf
    Node(Tree)
}

fn main() {
    let _d1 = {Color.Red: 1};
    let _d1h = {HandUnit.A: 1};
    let _d2 = {PtrVal.Text("x"): 1};
    let _d3 = {Tree.Leaf: 1};
}
"#);

    let find = |name: &str| -> (EnumId, TypeId) {
        let idx = program
            .types
            .enums()
            .iter()
            .position(|e| e.name == name)
            .unwrap_or_else(|| panic!("missing enum {name}"));
        let id = EnumId(idx as u32);
        let ty = (0..program.types.len() as u32)
            .map(TypeId)
            .find(|&t| program.types.get(t) == Type::Enum(id))
            .expect("interned enum type");
        (id, ty)
    };

    let (color_id, color_ty) = find("Color");
    let (hand_id, hand_ty) = find("HandUnit");
    let (ptr_id, ptr_ty) = find("PtrVal");
    let (tree_id, tree_ty) = find("Tree");

    // Scalar predicates stay None / false for every enum tier (RFC-0008 §4.2 #3).
    for ty in [color_ty, hand_ty, ptr_ty, tree_ty] {
        assert_eq!(program.types.key_desc(ty), None);
        assert!(!program.types.is_hashable(ty));
        assert!(!program.types.is_sortable(ty));
    }

    // Tier 1 derived -> KEY_I32 = 6; zero probe/hash callbacks, __repr__ still registered.
    assert_eq!(
        program.types.table_key_desc(color_ty, TargetLayout::PTR64),
        Some(6)
    );
    assert_eq!(
        program.types.table_key_desc(color_ty, TargetLayout::WASM32),
        Some(6)
    );
    assert!(program.protocols.hash_of(color_id).is_none());
    assert!(program.protocols.probe_of(color_id).is_none());
    assert!(program.protocols.repr_of(color_id).is_some());

    // Tier 1 hand-written -> KEY_VALUE (4 B, align 4, no ptrs) on both targets.
    let want_hand = 7u64 | (4 << 4) | (4 << 12);
    assert_eq!(
        program.types.table_key_desc(hand_ty, TargetLayout::PTR64),
        Some(want_hand)
    );
    assert_eq!(
        program.types.table_key_desc(hand_ty, TargetLayout::WASM32),
        Some(want_hand)
    );
    assert!(program.protocols.hash_of(hand_id).is_some());
    assert!(program.protocols.probe_of(hand_id).is_some());

    // Tier 2 `{ i32, ptr }`: 16 B align 8 on 64-bit, 8 B align 4 on wasm32, has_pointers = 1.
    let want_ptr64 = 7u64 | (16 << 4) | (8 << 12) | (1 << 16);
    let want_wasm32 = 7u64 | (8 << 4) | (4 << 12) | (1 << 16);
    assert_eq!(
        program.types.table_key_desc(ptr_ty, TargetLayout::PTR64),
        Some(want_ptr64)
    );
    assert_eq!(
        program.types.table_key_desc(ptr_ty, TargetLayout::WASM32),
        Some(want_wasm32)
    );
    assert!(program.protocols.hash_of(ptr_id).is_some());
    assert!(program.protocols.probe_of(ptr_id).is_some());

    // Tier 3 -> KEY_CLASS = 5.
    assert_eq!(
        program.types.table_key_desc(tree_ty, TargetLayout::PTR64),
        Some(5)
    );
    assert_eq!(
        program.types.table_key_desc(tree_ty, TargetLayout::WASM32),
        Some(5)
    );
    assert!(program.protocols.hash_of(tree_id).is_some());
    assert!(program.protocols.probe_of(tree_id).is_some());

    // Probe function of KEY_VALUE (PtrVal) uses `__eq__` directly without `is`;
    // probe function of KEY_CLASS (Tree) keeps the `stored is key` short-circuit.
    let dump = dump_program(&program);
    assert!(!dump.contains("stored:PtrVal is key:PtrVal"), "{dump}");
    assert!(
        dump.contains("PtrVal.__eq__(stored:PtrVal, key:PtrVal)"),
        "{dump}"
    );
    assert!(
        dump.contains("(stored:Tree is key:Tree):bool or Tree.__eq__(stored:Tree, key:Tree)"),
        "{dump}"
    );
}
