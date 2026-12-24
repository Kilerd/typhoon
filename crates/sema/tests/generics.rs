//! User-defined generics (DESIGN 3.9, 4.4, 4.5): what monomorphization
//! produces, how type arguments are inferred, and the diagnostics of generic
//! code, including the instantiation stack.

#[path = "common/check.rs"]
mod common;

use common::check;
use typhoon_sema::dump_program;

/// Type-checks `src`, which must succeed, and dumps its IR.
#[track_caller]
fn ok(src: &str) -> String {
    match check(src) {
        Ok(program) => dump_program(&program),
        Err(err) => panic!("expected the program to check:\n{err}"),
    }
}

/// Type-checks `src`, which must fail with diagnostics mentioning every
/// `wanted` substring; returns the rendered diagnostics.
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

/// The number of `error:` headlines.
fn errors(rendered: &str) -> usize {
    rendered.matches("error: ").count()
}

const MAX: &str =
    "fn max<T>(a: T, b: T) -> T {\n    if a > b {\n        return a;\n    }\n    return b;\n}\n\n";

const STACK: &str = "struct Stack<T> {
    items: list<T>
}

impl<T> Stack<T> {
    fn push(self, value: T) {
        self.items.append(value);
    }

    fn pop(self) -> T {
        return self.items.pop();
    }

    fn size(self) -> int {
        return len(self.items);
    }
}

";

fn with_max(main_body: &str) -> String {
    format!("{MAX}fn main() {{\n{}}}\n", indent(main_body))
}

fn with_stack(main_body: &str) -> String {
    format!("{STACK}fn main() {{\n{}}}\n", indent(main_body))
}

fn indent(body: &str) -> String {
    body.lines().map(|l| format!("    {l}\n")).collect()
}

// ---------------------------------------------------------------------------
// Monomorphization
// ---------------------------------------------------------------------------

#[test]
fn every_instance_is_an_ordinary_function() {
    let dump = ok(&with_max("print(max(1, 3));\nprint(max<float>(2.5, 1.5));"));
    assert!(
        dump.contains("fn max<int>(a: int, b: int) -> int"),
        "{dump}"
    );
    assert!(
        dump.contains("fn max<float>(a: float, b: float) -> float"),
        "{dump}"
    );
    // Calls name the instance, and each body is lowered with the concrete
    // operator of its instance.
    assert!(dump.contains("max<int>(1:int, 3:int):int"), "{dump}");
    assert!(dump.contains("(a:float > b:float):bool"), "{dump}");
}

#[test]
fn instances_are_memoized() {
    let dump = ok(&with_max(
        "print(max(1, 3));\nprint(max(4, 2));\nprint(max<int>(5, 6));",
    ));
    assert_eq!(dump.matches("fn max<int>(").count(), 1, "{dump}");
}

#[test]
fn instance_symbols_are_plain_identifiers_that_cannot_collide() {
    let src = "fn id<T>(x: T) -> T {
    return x;
}

fn main() {
    print(id(1));
    print(id([1]));
    print(id((1, \"a\")));
}
";
    let program = check(src).unwrap();
    let symbol = |name: &str| {
        program
            .functions
            .iter()
            .find(|f| f.name == name)
            .unwrap_or_else(|| panic!("no function {name}"))
            .symbol
            .clone()
    };
    assert_eq!(symbol("id<int>"), "ty_user_id.Lint.G");
    assert_eq!(symbol("id<list<int>>"), "ty_user_id.Llist.Lint.G.G");
    assert_eq!(
        symbol("id<tuple<int, str>>"),
        "ty_user_id.Ltuple.Lint.Cstr.G.G"
    );
    assert_eq!(symbol("main"), "ty_user_main");
}

#[test]
fn unused_templates_and_methods_produce_nothing() {
    let dump = ok(&format!(
        "{MAX}{STACK}fn main() {{\n    let s: Stack<int> = Stack(items=[]);\n    s.push(1);\n}}\n"
    ));
    assert!(
        dump.contains("fn Stack<int>.push(self: Stack<int>, value: int)"),
        "{dump}"
    );
    assert!(!dump.contains("pop"), "{dump}");
    assert!(!dump.contains("size"), "{dump}");
    assert!(!dump.contains("fn max"), "{dump}");
}

#[test]
fn a_generic_function_calls_a_generic_function() {
    let src = format!(
        "{MAX}fn max3<T>(a: T, b: T, c: T) -> T {{\n    return max(max(a, b), c);\n}}\n\n\
         fn main() {{\n    print(max3(1, 2, 3));\n    print(max3(\"a\", \"b\", \"c\"));\n}}\n"
    );
    let dump = ok(&src);
    for name in ["max3<int>", "max<int>", "max3<str>", "max<str>"] {
        assert!(dump.contains(&format!("fn {name}(")), "{name}:\n{dump}");
    }
}

#[test]
fn class_instances_are_distinct_classes() {
    let dump = ok(&with_stack(
        "let a: Stack<int> = Stack(items=[]);\nlet b: Stack<str> = Stack(items=[]);\na.push(1);\nb.push(\"x\");",
    ));
    assert!(dump.contains("local a: Stack<int>"), "{dump}");
    assert!(dump.contains("local b: Stack<str>"), "{dump}");
    assert!(
        dump.contains("fn Stack<str>.push(self: Stack<str>, value: str)"),
        "{dump}"
    );

    rejects(
        &with_stack("let a: Stack<int> = Stack(items=[]);\nlet b: Stack<str> = a;"),
        &["mismatched types: expected `Stack<str>`, found `Stack<int>`"],
    );
}

#[test]
fn nested_type_arguments_split_the_shift_token() {
    let dump = ok(&with_stack(
        "let s: Stack<list<int>>= Stack(items=[]);\ns.push([1]);\nlet t: Stack<tuple<str, list<int>>> = Stack(items=[]);",
    ));
    assert!(dump.contains("local s: Stack<list<int>>"), "{dump}");
    assert!(
        dump.contains("local t: Stack<tuple<str, list<int>>>"),
        "{dump}"
    );
}

#[test]
fn a_self_referential_generic_class() {
    let src = "struct Node<T> {
    value: T
    next: Node<T> | None = None
}

fn main() {
    let n = Node(value=1, next=Node(value=2));
    print(n.value);
}
";
    let dump = ok(src);
    assert!(dump.contains("local n: Node<int>"), "{dump}");
}

// ---------------------------------------------------------------------------
// Inference (DESIGN 4.4)
// ---------------------------------------------------------------------------

#[test]
fn type_arguments_come_from_the_arguments() {
    let src = "fn first<A, B>(pair: tuple<A, B>) -> A {
    return pair[0];
}

fn main() {
    let x = first((1, \"a\"));
    let y = first((\"b\", 2.5));
}
";
    let dump = ok(src);
    assert!(dump.contains("local x: int"), "{dump}");
    assert!(dump.contains("local y: str"), "{dump}");
    assert!(dump.contains("fn first<int, str>("), "{dump}");
}

#[test]
fn type_arguments_come_from_the_expected_type() {
    let src = "fn empty<T>() -> list<T> {
    let xs: list<T> = [];
    return xs;
}

fn main() {
    let xs: list<str> = empty();
    print(xs);
}
";
    let dump = ok(src);
    assert!(dump.contains("fn empty<str>() -> list<str>"), "{dump}");

    // `[]` is checked last, once the annotation has fixed `T`.
    let dump = ok(&with_stack("let s: Stack<float> = Stack(items=[]);"));
    assert!(dump.contains("local s: Stack<float>"), "{dump}");
}

#[test]
fn constructor_type_arguments_come_from_the_fields() {
    let dump = ok(&with_stack(
        "let s = Stack(items=[1.5]);\nlet t = Stack<str>(items=[]);",
    ));
    assert!(dump.contains("local s: Stack<float>"), "{dump}");
    assert!(dump.contains("local t: Stack<str>"), "{dump}");
}

#[test]
fn an_optional_parameter_binds_the_class() {
    let src = "struct Node {
    v: int
}

fn or_else<T>(x: T | None, fallback: T) -> T {
    if x is None {
        return fallback;
    }
    return x;
}

fn main() {
    let n: Node | None = None;
    print(or_else(n, Node(v=1)).v);
}
";
    let dump = ok(src);
    assert!(
        dump.contains("fn or_else<Node>(x: Node | None, fallback: Node) -> Node"),
        "{dump}"
    );
}

#[test]
fn an_optional_parameter_binds_any_type() {
    // DESIGN 3.10: every `T` may be optional, so `T` is inferred through
    // `T | None` from an `int | None`, a `str` or a `list<float | None>`.
    let src = "fn or_else<T>(x: T | None, fallback: T) -> T {
    if x is None {
        return fallback;
    }
    return x;
}

fn present<T>(xs: list<T | None>) -> list<T> {
    return [x for x in xs if x is not None];
}

fn main() {
    let n: int | None = None;
    let fs: list<float | None> = [1.5, None];
    print(or_else(n, 1), or_else(\"s\", \"t\"), present(fs));
}
";
    let dump = ok(src);
    for signature in [
        "fn or_else<int>(x: int | None, fallback: int) -> int",
        "fn or_else<str>(x: str | None, fallback: str) -> str",
        "fn present<float>(xs: list<float | None>) -> list<float>",
    ] {
        assert!(dump.contains(signature), "{signature} missing:\n{dump}");
    }
    // An explicit instantiation may name an optional type argument ...
    let dump = ok("fn keep<T>(x: T) -> T {
    return x;
}

fn main() {
    print(keep<int | None>(None) is None);
}
");
    assert!(
        dump.contains("fn keep<int | None>(x: int | None) -> int | None"),
        "{dump}"
    );
    // ... and the instance is checked like any other: no ordering of `None`.
    rejects(
        &format!("{MAX}fn main() {{\n    print(max<int | None>(None, 1));\n}}\n"),
        &[
            "`int | None` may be `None` here",
            "in instantiation of `max<int | None>`",
        ],
    );
}

#[test]
fn defaults_of_generic_functions_are_filled_in() {
    let src = "fn repeat<T>(value: T, times: int = 2) -> list<T> {
    let out: list<T> = [];
    for i in range(times) {
        out.append(value);
    }
    return out;
}

fn main() {
    print(repeat(\"a\"));
    print(repeat(1, times=3));
}
";
    let dump = ok(src);
    assert!(dump.contains("repeat<str>(\"a\":str, 2:int)"), "{dump}");
    assert!(dump.contains("repeat<int>(1:int, 3:int)"), "{dump}");
}

#[test]
fn an_uninferrable_type_argument_asks_for_an_explicit_one() {
    let src = "fn empty<T>() -> list<T> {
    let xs: list<T> = [];
    return xs;
}

fn main() {
    print(len(empty()));
}
";
    let rendered = rejects(
        src,
        &[
            "cannot infer the type argument `T` of `empty`",
            "write the type arguments explicitly, e.g. `empty<int>(...)`",
        ],
    );
    assert_eq!(errors(&rendered), 1, "{rendered}");
}

#[test]
fn a_conflicting_argument_points_at_where_the_type_was_inferred() {
    let rendered = rejects(
        &with_max("print(max(1, 2.5));"),
        &[
            "mismatched types: expected `int`, found `float`",
            "`T` is inferred as `int` from this argument",
        ],
    );
    assert_eq!(errors(&rendered), 1, "{rendered}");
}

// ---------------------------------------------------------------------------
// Errors after instantiation (DESIGN 3.9: no constraints in M3)
// ---------------------------------------------------------------------------

#[test]
fn an_operator_is_checked_per_instance_with_the_instantiation_stack() {
    let src = format!(
        "struct Point {{\n    x: float\n}}\n\n{MAX}fn main() {{\n    print(max(1, 2));\n    let p = Point(x=1.0);\n    print(max(p, p).x);\n}}\n"
    );
    let rendered = rejects(
        &src,
        &[
            "`Point` values cannot be compared with `>`",
            "in instantiation of `max<Point>`",
            "`max<Point>` instantiated here",
        ],
    );
    // `max<int>` is fine; only the `Point` instance is wrong.
    assert_eq!(errors(&rendered), 1, "{rendered}");
}

#[test]
fn the_stack_lists_every_enclosing_instantiation() {
    let src = "fn add<T>(a: T, b: T) -> T {
    return a + b;
}

fn twice<T>(x: T) -> T {
    return add(x, x);
}

fn main() {
    print(twice(True));
}
";
    let rendered = rejects(
        src,
        &[
            "`+` cannot be applied to `bool` and `bool`",
            "in instantiation of `add<bool>`",
            "in instantiation of `twice<bool>`",
        ],
    );
    let inner = rendered.find("in instantiation of `add<bool>`").unwrap();
    let outer = rendered.find("in instantiation of `twice<bool>`").unwrap();
    assert!(inner < outer, "innermost first:\n{rendered}");
}

#[test]
fn a_mistake_in_a_template_is_reported_once() {
    // The same mistake in two instances is one diagnostic, not two.
    let src = "fn f<T>(x: T) -> T {
    print(nope);
    return x;
}

fn main() {
    print(f(1));
    print(f(\"a\"));
}
";
    let rendered = rejects(src, &["cannot find value `nope` in this scope"]);
    assert_eq!(errors(&rendered), 1, "{rendered}");
}

#[test]
fn a_bad_signature_poisons_the_template() {
    let src = "fn f<T>(x: Nope) -> T {
    return x;
}

fn main() {
    print(f(1));
    print(f<int>(2));
}
";
    let rendered = rejects(src, &["cannot find type `Nope` in this scope"]);
    assert_eq!(errors(&rendered), 1, "{rendered}");

    let src = "struct Box<T> {
    item: T
    item: int
}

fn main() {
    let b = Box(item=1);
    let c: Box<str> = Box(item=\"a\");
}
";
    let rendered = rejects(src, &["the field `item` is declared twice"]);
    assert_eq!(errors(&rendered), 1, "{rendered}");
}

#[test]
fn polymorphic_recursion_hits_the_depth_limit() {
    let src = "fn nest<T>(x: T, n: int) -> int {
    if n == 0 {
        return 0;
    }
    return nest([x], n - 1);
}

fn main() {
    print(nest(1, 3));
}
";
    let rendered = rejects(
        src,
        &[
            "exceeds the depth limit of 64 nested instantiations",
            "polymorphic recursion",
            "in instantiation of `nest<int>`",
            "more instantiations",
        ],
    );
    assert_eq!(errors(&rendered), 1, "{rendered}");
}

#[test]
fn a_type_parameter_named_like_a_struct_leaves_its_instances_alone() {
    // The definitions of `wrap` and `held` are checked with a type `T` that is
    // not the struct, so their `Box<T>` is not that of `first` and `main`.
    let ir = ok("struct T { n: int }

struct Box<U> { x: U, flag: bool = True }

fn first() -> Box<T> {
    return Box<T>(x=T(n=1));
}

fn wrap<T>(x: T) -> Box<T> {
    return Box<T>(x=x);
}

fn held<T: Eq>(x: T) -> bool {
    return Box(x=x).flag;
}

fn main() {
    let a = Box<T>(x=T(n=2));
    let b = Box(x=T(n=3));
    print(first().flag, wrap(4).flag, held(5), a.flag, b.flag);
}
");
    // Each of the five takes the default.
    assert_eq!(ir.matches("flag=True:bool").count(), 5, "{ir}");
}

#[test]
fn compile_error_is_never_taken_for_a_dropped_result() {
    let never = "fn never<T>(x: T) { @compile_error(\"unused `Result` value\"); }\n";
    ok(&format!("{never}\nfn main() {{}}\n"));
    let rendered = rejects(
        &format!("{never}\nfn main() {{\n    never(1);\n    never(\"s\");\n}}\n"),
        &["in instantiation of `never<int>`"],
    );
    assert_eq!(errors(&rendered), 1, "{rendered}");
    // The definition still reports a real one, which the instance does not
    // repeat, and leaves the other to the instance.
    let rendered = rejects(
        "fn fails() -> Result<int, str> { return Ok(1); }

fn both<T>(x: T) { fails(); @compile_error(\"unused `Result` value\"); }

fn main() { both(1); }
",
        &["this `Result<int, str>` may hold an error"],
    );
    assert_eq!(errors(&rendered), 2, "{rendered}");
    assert_eq!(
        rendered.matches("in instantiation of `both<int>`").count(),
        1,
        "{rendered}"
    );
}

#[test]
fn an_instance_reports_a_derivation_that_failed_at_the_definition() {
    let src = "struct S { n: int }

@derive(Eq)
struct Box<T> { x: T }

fn known(b: Box<S>) {}

fn same<T>(x: T) -> bool {
    let b = Box(x=S(n=1));
    return b == b;
}

fn main() { print(same(1), same(\"s\")); }
";
    let rendered = rejects(
        src,
        &[
            "cannot derive `Eq` for `Box<S>`",
            "in instantiation of `same<int>`",
        ],
    );
    assert_eq!(errors(&rendered), 1, "{rendered}");
}

#[test]
fn recursion_with_the_same_type_arguments_is_fine() {
    let src = "fn count<T>(xs: list<T>, i: int) -> int {
    if i == len(xs) {
        return 0;
    }
    return 1 + count(xs, i + 1);
}

fn main() {
    print(count([1, 2, 3], 0));
}
";
    let dump = ok(src);
    assert_eq!(dump.matches("fn count<int>(").count(), 1, "{dump}");
}

#[test]
fn a_template_body_is_only_checked_through_its_instances() {
    // Like a C++ template: an instance nobody asks for is never checked.
    let src = "fn unused<T>(x: T) -> T {\n    return x + nope;\n}\n\nfn main() {}\n";
    ok(src);
}

// ---------------------------------------------------------------------------
// Declarations and uses
// ---------------------------------------------------------------------------

#[test]
fn explicit_type_arguments_are_counted() {
    rejects(
        &with_max("print(max<int, str>(1, 2));"),
        &[
            "`max` takes 1 type argument but 2 were supplied",
            "write `max<T>(...)`",
        ],
    );
    rejects(
        &with_stack("let s: Stack<int, str> = Stack(items=[]);"),
        &["`Stack` takes 1 type argument but 2 were supplied"],
    );
    rejects(
        &with_stack("let s: Stack = Stack(items=[1]);"),
        &[
            "`Stack` takes 1 type argument but 0 were supplied",
            "write `Stack<T>`",
        ],
    );
}

#[test]
fn type_arguments_on_something_that_is_not_generic() {
    let src = "fn identity(a: int) -> int {
    return a;
}

struct P {
    x: int
}

fn main() {
    print(identity<int>(1));
    let p: P<int> = P(x=1);
    print(len<int>([1]));
}
";
    rejects(
        src,
        &[
            "`identity` is not generic",
            "`P` takes no type arguments; it is not generic",
            "`len` is not generic",
        ],
    );
    rejects(
        "fn main() {\n    let x: int<str> = 1;\n}\n",
        &["`int` takes no type arguments"],
    );
    rejects(
        &with_stack("let s: Stack<int> = Stack(items=[]);\ns.push<int>(1);"),
        &["the method `push` takes no type arguments"],
    );
}

#[test]
fn none_is_not_a_type_argument() {
    rejects(
        &with_stack("let s: Stack<None> = Stack(items=[]);"),
        &["`None` cannot be a type argument, in `Stack<None>`"],
    );
    rejects(
        &with_max("print(max(print(1), print(2)));"),
        &["`None` cannot be a type argument, in `max<None>`"],
    );
}

#[test]
fn type_parameters_are_checked_at_the_declaration() {
    rejects(
        "fn f<int>(x: int) -> int {\n    return x;\n}\n\nfn main() {}\n",
        &["the type parameter `int` would hide the builtin type `int`"],
    );
    rejects(
        "fn f<T, T>(x: T) -> T {\n    return x;\n}\n\nfn main() {}\n",
        &["the type parameter `T` is declared twice"],
    );
    rejects(
        "fn f<T>(x: T<int>) -> int {\n    return 1;\n}\n\nfn main() {}\n",
        &["the type parameter `T` takes no type arguments"],
    );
    rejects("fn main<T>() {}\n", &["`main` cannot be generic"]);
}

#[test]
fn methods_take_the_type_parameters_of_their_class() {
    rejects(
        "struct Box<T> {\n    item: T\n}\n\nimpl<T> Box<T> {\n    fn map<U>(self, u: U) -> U {\n        return u;\n    }\n}\n\nfn main() {}\n",
        &["the method `map` cannot have type parameters of its own"],
    );
    rejects(
        "struct Box {\n    item: int\n}\n\nimpl Box {\n    fn map<U>(self, u: U) -> U {\n        return u;\n    }\n}\n\nfn main() {}\n",
        &["the method `map` cannot have type parameters of its own"],
    );
    rejects(
        "struct Box<T> {\n    item: T\n}\n\nimpl<T> Box<T> {\n    fn get(x: int, self) -> int {\n        return x;\n    }\n}\n\nfn main() {}\n",
        &["`self` must be the first parameter of `get`"],
    );
}

#[test]
fn generic_names_share_the_namespace() {
    rejects(
        "fn f<T>(x: T) -> T {\n    return x;\n}\n\nfn f(x: int) -> int {\n    return x;\n}\n\nfn main() {}\n",
        &["the name `f` is defined multiple times"],
    );
    rejects(
        "struct f<T> {\n    x: T\n}\n\nfn f(x: int) -> int {\n    return x;\n}\n\nfn main() {}\n",
        &["the name `f` is defined multiple times"],
    );
    rejects(
        &with_max("let m = max;"),
        &["`max` is a function, not a value"],
    );
    // A generic `max` shadows the builtin of the same name.
    let dump = ok(&with_max("print(max(\"a\", \"b\"));"));
    assert!(dump.contains("fn max<str>("), "{dump}");
}

#[test]
fn members_of_an_instance() {
    rejects(
        &with_stack("let s: Stack<int> = Stack(items=[]);\ns.nope();"),
        &["`Stack<int>` has no method `nope`"],
    );
    rejects(
        &with_stack("let s: Stack<int> = Stack(items=[]);\nprint(s.size);"),
        &[
            "`Stack<int>` has no field `size`",
            "`size` is a method; call it",
        ],
    );
    rejects(
        &with_stack("let s: Stack<int> = Stack(items=[]);\ns.push(\"a\");"),
        &["mismatched types: expected `int`, found `str`"],
    );
}

#[test]
fn constructor_mistakes() {
    rejects(
        &with_stack("let s = Stack([1]);"),
        &["the constructor of `Stack` only takes keyword arguments"],
    );
    rejects(
        &with_stack("let s = Stack(items=[1], extra=2);"),
        &["`Stack` has no field `extra`"],
    );
    rejects(
        &with_stack("let s: Stack<int> = Stack();"),
        &["missing field `items` in the constructor of `Stack<int>`"],
    );
    rejects(
        &with_stack("let s: Stack<float> = Stack(items=[1]);"),
        &["mismatched types: expected `float`, found `int`"],
    );
}
