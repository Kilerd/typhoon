//! The generic surface the M3 type checker relies on (DESIGN 3.9): generic
//! declarations, explicit instantiation of functions and constructors, and the
//! `>>` / `>=` splitting where a type-argument list ends next to `=`, `(` or
//! another `>`.

mod common;

use common::{expr, module, stype};
use typhoon_ast::{Item, StmtKind};

#[test]
fn explicit_constructor_instantiation() {
    assert_eq!(
        expr("Stack<int>(items=[])"),
        "(call Stack<int> items=(list))"
    );
    assert_eq!(
        expr("Pair<str, list<int>>(key=\"a\", value=[1])"),
        "(call Pair<str,list<int>> key=\"a\" value=(list 1))"
    );
}

#[test]
fn an_explicit_instantiation_is_a_postfix_operand() {
    assert_eq!(
        expr("make<int>().size()"),
        "(call (. (call make<int>) size))"
    );
    assert_eq!(expr("first<int>(xs)[0]"), "(index (call first<int> xs) 0)");
    assert_eq!(expr("-f<int>(1)"), "(- (call f<int> 1))");
    assert_eq!(expr("f<int>(g<str>(x))"), "(call f<int> (call g<str> x))");
}

#[test]
fn the_csharp_rule_inside_an_argument_list() {
    // DESIGN 3.9 point 3: `a < b, c > (d)` reads as a generic call with two
    // type arguments, exactly as in C#; parenthesise to compare.
    assert_eq!(expr("f(a < b, c > (d))"), "(call f (call a<b,c> d))");
    assert_eq!(
        expr("f((a < b), c > (d))"),
        "(call f (cmp a < b) (cmp c > d))"
    );
}

#[test]
fn associated_call_on_an_explicit_instance() {
    // RFC-0001 §4.2: `Name<T>.f(...)` is a primary.
    assert_eq!(expr("Stack<int>.empty()"), "(assoc Stack<int>.empty)");
    assert_eq!(
        expr("Map<str, list<int>>.with(1, cap=4)"),
        "(assoc Map<str,list<int>>.with 1 cap=4)"
    );
    // Postfix operations chain after it.
    assert_eq!(
        expr("Stack<int>.empty().size()"),
        "(call (. (assoc Stack<int>.empty) size))"
    );
    // `>>` closing nested arguments is split as usual.
    assert_eq!(
        expr("Box<list<int>>.empty()"),
        "(assoc Box<list<int>>.empty)"
    );
}

#[test]
fn associated_calls_without_type_arguments_stay_method_calls() {
    assert_eq!(expr("Point.origin()"), "(call (. Point origin))");
    assert_eq!(expr("Self.origin()"), "(call (. Self origin))");
    assert_eq!(expr("Self(x=1)"), "(call Self x=1)");
}

#[test]
fn comparisons_are_not_mistaken_for_associated_calls() {
    // Not followed by `.name`: a comparison chain.
    assert_eq!(expr("a < b > c"), "(cmp a < b > c)");
    assert_eq!(expr("a < b > c.d"), "(cmp a < b > (. c d))");
    assert_eq!(expr("a < b > c.d()"), "(cmp a < b > (call (. c d)))");
    assert_eq!(expr("a < b > 0.5"), "(cmp a < b > 0.5)");
    // Only a bare name takes `<...>.f()`.
    assert_eq!(expr("(a) < b > (c)"), "(cmp a < b > c)");
}

#[test]
fn explicit_generic_unit_variants_and_postfix_chaining() {
    // RFC-0008 §4.1 #2: `Opt<int>.Empty` and `m.Opt<int>.Empty` without `(`.
    assert_eq!(expr("Opt<int>.Empty"), "(assoc-val Opt<int>.Empty)");
    assert_eq!(expr("m.Opt<int>.Empty"), "(assoc-val m.Opt<int>.Empty)");
    assert_eq!(
        expr("Opt<list<int>>.Empty"),
        "(assoc-val Opt<list<int>>.Empty)"
    );
    assert_eq!(
        expr("Either<int, str>.Left(1)"),
        "(assoc Either<int,str>.Left 1)"
    );
    assert_eq!(
        expr("m.Either<int, str>.Left(1)"),
        "(assoc m.Either<int,str>.Left 1)"
    );
    assert_eq!(
        expr("Opt<int>.Empty.is_empty()"),
        "(call (. (assoc-val Opt<int>.Empty) is_empty))"
    );
    // A `(` on the next line starts a new operand, not call arguments.
    let m = module("fn main() {\n    let a = Opt<int>.Empty;\n    (1 + 2);\n}\n");
    let Item::Fn(main) = &m.items[0] else {
        panic!("expected `fn main`");
    };
    assert_eq!(main.body.stmts.len(), 2);
}

#[test]
fn generic_declarations_keep_their_parameters_in_order() {
    let module = module(
        "struct Pair<K, V> {\n    key: K\n    value: V\n}\n\n\
         impl<K, V> Pair<K, V> {\n    fn flip(self) -> Pair<V, K> {\n        return Pair(key=self.value, value=self.key);\n    }\n}\n\n\
         fn zip<A, B>(xs: list<A>, ys: list<B>) -> list<tuple<A, B>> {\n    return [];\n}\n",
    );
    let Item::Struct(decl) = &module.items[0] else {
        panic!("expected a struct")
    };
    let names: Vec<&str> = decl.generics.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["K", "V"]);
    let Item::Impl(block) = &module.items[1] else {
        panic!("expected an impl block")
    };
    let names: Vec<&str> = block.generics.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["K", "V"]);
    assert_eq!(
        stype(block.methods[0].ret.as_ref().expect("a return type")),
        "Pair<V,K>"
    );
    let Item::Fn(func) = &module.items[2] else {
        panic!("expected a function")
    };
    let names: Vec<&str> = func.generics.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["A", "B"]);
    assert_eq!(
        stype(func.ret.as_ref().expect("a return type")),
        "list<tuple<A,B>>"
    );
}

#[test]
fn nested_instances_close_next_to_equals() {
    // `>>=` lexes as `>>` then `=`; both `>` close a list, `=` stays.
    let module = module(
        "fn main() {\n    let s: Stack<list<int>>= Stack(items=[]);\n    let t: Box<Stack<list<int>>>= make();\n}\n",
    );
    let Item::Fn(main) = &module.items[0] else {
        panic!("expected a function")
    };
    let types: Vec<String> = main
        .body
        .stmts
        .iter()
        .map(|s| match &s.kind {
            StmtKind::Let {
                ty: Some(ty),
                value,
                ..
            } => {
                assert!(value.is_some(), "the initializer survives the split");
                stype(ty)
            }
            other => panic!("expected an annotated `let`, got {other:?}"),
        })
        .collect();
    assert_eq!(types, ["Stack<list<int>>", "Box<Stack<list<int>>>"]);
}
