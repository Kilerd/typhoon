//! Tests for the enriched HIR dump: mangled symbols, declaring modules,
//! argument evaluation order, and struct/union/enum layout tier summaries.

use typhoon_diag::{Diagnostics, SourceMap};
use typhoon_loader::{MemoryProvider, load};
use typhoon_sema::{check_program, dump_program};

fn check_files(files: &[(&str, &'static str)], entry: &str) -> String {
    let provider = MemoryProvider::with(files.iter().copied());
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load(&provider, entry.as_ref(), &mut sources, &mut diags)
        .expect("in-memory load should succeed");
    assert!(!diags.has_errors(), "load errors: {:?}", diags.len());
    let program = check_program(&modules, &mut diags).expect("program should type-check");
    assert!(!diags.has_errors(), "sema errors: {:?}", diags.len());
    dump_program(&program)
}

#[test]
fn dump_includes_symbols_modules_and_instance_order() {
    let dump = check_files(
        &[
            (
                "geo.ty",
                concat!(
                    "pub struct Point {\n    x: int\n    y: int\n}\n\n",
                    "impl Point {\n    pub fn sum(self) -> int {\n        return self.x + self.y;\n    }\n}\n\n",
                    "pub fn make(x: int, y: int) -> Point {\n    return Point(x=x, y=y);\n}\n",
                ),
            ),
            (
                "main.ty",
                concat!(
                    "import geo;\n\n",
                    "fn id<T>(x: T) -> T {\n    return x;\n}\n\n",
                    "fn main() {\n    let p = geo.make(1, 2);\n    print(id(p.sum()), id(\"ok\"));\n}\n",
                ),
            ),
        ],
        "main.ty",
    );

    assert!(
        dump.contains(
            "struct #0 geo.Point [mod=geo, layout=Heap, pointers=false] { x: int, y: int }"
        ),
        "{dump}"
    );
    assert!(
        dump.contains(
            "fn geo.Point.sum(self: geo.Point) -> int [id=0, sym=ty_method_geo$Point.sum, mod=geo]"
        ),
        "{dump}"
    );
    assert!(
        dump.contains(
            "fn geo.make(x: int, y: int) -> geo.Point [id=1, sym=ty_user_geo$make, mod=geo]"
        ),
        "{dump}"
    );
    assert!(
        dump.contains("fn main() -> None [id=2, sym=ty_user_main, mod=<entry>]"),
        "{dump}"
    );
    assert!(
        dump.contains("fn id<int>(x: int) -> int [id=3, sym=ty_user_id.Lint.G, mod=<entry>]"),
        "{dump}"
    );
    assert!(
        dump.contains("fn id<str>(x: str) -> str [id=4, sym=ty_user_id.Lstr.G, mod=<entry>]"),
        "{dump}"
    );
}

#[test]
fn dump_includes_non_canonical_eval_orders() {
    let dump = check_files(
        &[(
            "main.ty",
            concat!(
                "struct Pair {\n    a: int\n    b: int = 10\n}\n\n",
                "union Node {\n    Two(x: int, y: int)\n}\n\n",
                "fn sub(a: int, b: int = 1) -> int {\n    return a - b;\n}\n\n",
                "fn main() {\n",
                "    let p = Pair(b=2, a=1);\n",
                "    let q = Pair(a=3);\n",
                "    let n = Node.Two(y=5, x=4);\n",
                "    print(sub(b=7, a=9), sub(8), p.a, q.b);\n",
                "    match n {\n        Node.Two(x=x, y=y) => { print(x, y); }\n    }\n",
                "}\n",
            ),
        )],
        "main.ty",
    );

    assert!(
        dump.contains("Pair(a=1:int, b=2:int):Pair [eval=1,0]"),
        "{dump}"
    );
    assert!(
        dump.contains("Pair(a=3:int, b=10:int):Pair [eval=0]"),
        "{dump}"
    );
    assert!(
        dump.contains("Node.Two(x=4:int, y=5:int):Node [eval=1,0]"),
        "{dump}"
    );
    assert!(dump.contains("sub(9:int, 7:int):int [eval=1,0]"), "{dump}");
    assert!(dump.contains("sub(8:int, 1:int):int [eval=0]"), "{dump}");
}

#[test]
fn dump_includes_struct_union_and_enum_layout_tiers() {
    let dump = check_files(
        &[(
            "main.ty",
            concat!(
                "struct Boxed {\n    label: str\n}\n\n",
                "enum Color {\n    Red\n    Blue\n}\n\n",
                "union Small {\n    Empty\n    Val(int, float)\n}\n\n",
                "union Tree {\n    Leaf\n    Branch(Tree)\n}\n\n",
                "union Wide {\n    Big(int, int, int, int, int)\n}\n\n",
                "fn main() {\n",
                "    let _b = Boxed(label=\"a\");\n",
                "    let _c = Color.Red;\n",
                "    let _s = Small.Val(1, 2.0);\n",
                "    let _t = Tree.Leaf;\n",
                "    let _w = Wide.Big(1, 2, 3, 4, 5);\n",
                "}\n",
            ),
        )],
        "main.ty",
    );

    assert!(
        dump.contains("struct #0 Boxed [mod=<entry>, layout=Heap, pointers=true] { label: str }"),
        "{dump}"
    );
    assert!(
        dump.contains("enum #0 Color [mod=<entry>, layout=Tier1(Unit)]"),
        "{dump}"
    );
    assert!(
        dump.contains("union #1 Small [mod=<entry>, layout=Tier2(Inline(i64,f64))]"),
        "{dump}"
    );
    assert!(
        dump.contains("union #2 Tree [mod=<entry>, layout=Tier3(Heap, recursive)]"),
        "{dump}"
    );
    assert!(
        dump.contains("union #3 Wide [mod=<entry>, layout=Tier3(Heap)]"),
        "{dump}"
    );
}

#[test]
fn dump_reports_declaring_module_for_cross_module_impls_and_defaults() {
    let dump = check_files(
        &[
            (
                "geo.ty",
                concat!(
                    "pub trait Shape {\n",
                    "    fn area(self) -> float;\n",
                    "    fn describe(self) -> str {\n",
                    "        return \"shape\";\n",
                    "    }\n",
                    "}\n\n",
                    "@derive(Repr)\n",
                    "pub struct Circle {\n    r: float\n}\n\n",
                    "impl Shape for Circle {\n",
                    "    fn area(self) -> float {\n",
                    "        return 3.14 * self.r * self.r;\n",
                    "    }\n",
                    "}\n",
                ),
            ),
            (
                "main.ty",
                concat!(
                    "import geo.Circle;\n",
                    "import geo.Shape;\n\n",
                    "trait Perimeter {\n    fn perimeter(self) -> float;\n}\n\n",
                    "impl Perimeter for Circle {\n",
                    "    fn perimeter(self) -> float {\n",
                    "        return 2.0 * 3.14 * self.r;\n",
                    "    }\n",
                    "}\n\n",
                    "struct Square {\n    side: float\n}\n\n",
                    "impl Shape for Square {\n",
                    "    fn area(self) -> float {\n",
                    "        return self.side * self.side;\n",
                    "    }\n",
                    "}\n\n",
                    "fn main() {\n",
                    "    let c = Circle(r=1.0);\n",
                    "    print(c, c.describe(), c.perimeter(), Square(side=2.0).describe());\n",
                    "}\n",
                ),
            ),
        ],
        "main.ty",
    );

    // Local trait implemented for a foreign struct: declared in `<entry>`.
    assert!(
        dump.contains("fn geo.Circle.perimeter(self: geo.Circle) -> float")
            && dump.contains("sym=ty_method_geo$Circle.perimeter, mod=<entry>]"),
        "{dump}"
    );
    // Foreign trait default method instantiated on a local struct: declared in `geo`.
    assert!(
        dump.contains("fn Square.describe(self: Square) -> str")
            && dump.contains("sym=ty_method_Square.describe, mod=geo]"),
        "{dump}"
    );
    // Compiler-synthesized `@derive(Repr)` helper is marked `<builtin>`.
    assert!(
        dump.contains("sym=ty_method_geo$Circle.__repr__, mod=<builtin>]"),
        "{dump}"
    );
}
