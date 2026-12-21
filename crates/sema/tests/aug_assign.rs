//! Compound assignment (RFC-0011): HIR lowering shapes, single target
//! evaluation via hidden locals, narrowing retention, checked vs template
//! generics, Option A3 list deferral, and reserved `__i<op>__` method names.

use typhoon_diag::{Diagnostics, SourceMap, render_all};
use typhoon_sema::{check_module, dump_program};

fn check(src: &str) -> Result<String, String> {
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    assert!(
        !diags.has_errors(),
        "the test program must parse:\n{}",
        render_all(&diags, &sources, false)
    );
    match check_module(&module, file, &mut diags) {
        Some(program) => Ok(dump_program(&program)),
        None => Err(render_all(&diags, &sources, false)),
    }
}

#[track_caller]
fn ok(src: &str) -> String {
    check(src).unwrap_or_else(|err| panic!("expected the program to check:\n{err}"))
}

#[track_caller]
fn rejects(src: &str, count: usize, wanted: &[&str]) -> String {
    let rendered = check(src).expect_err("expected the program to be rejected");
    let errors = rendered.matches("error:").count();
    assert_eq!(errors, count, "expected {count} error(s):\n{rendered}");
    for want in wanted {
        assert!(
            rendered.contains(want),
            "diagnostics do not mention {want:?}:\n{rendered}"
        );
    }
    rendered
}

#[test]
fn variable_field_and_index_lowering_shapes() {
    let hir = ok("\
struct Counter {
    hits: int
}

fn main() {
    let mut n = 1;
    n += 2;
    let c = Counter(hits=0);
    c.hits += 3;
    let xs = [10, 20];
    xs[0] += 4;
    let d = {\"a\": 5};
    d[\"a\"] += 6;
    print(n, c.hits, xs, d);
}
");
    // Field and index compound assignments cache base/index/old in hidden locals.
    assert!(hir.contains("n = (n:int + 2:int):int"), "{hir}");
    assert!(hir.contains("aug.2 = c:Counter"), "{hir}");
    assert!(hir.contains("aug.3 = aug.2:Counter.hits:int"), "{hir}");
    assert!(
        hir.contains("aug.2:Counter.hits = (aug.3:int + 3:int):int"),
        "{hir}"
    );
    assert!(hir.contains("aug.5 = xs:list<int>"), "{hir}");
    assert!(hir.contains("aug.6 = 0:int"), "{hir}");
    assert!(
        hir.contains("aug.7 = aug.5:list<int>[aug.6:int]:int"),
        "{hir}"
    );
    assert!(
        hir.contains("aug.5:list<int>[aug.6:int] = (aug.7:int + 4:int):int"),
        "{hir}"
    );
    assert!(hir.contains("aug.9 = d:dict<str, int>"), "{hir}");
    assert!(hir.contains("aug.10 = \"a\":str"), "{hir}");
    assert!(
        hir.contains("aug.11 = aug.9:dict<str, int>[aug.10:str]:int"),
        "{hir}"
    );
    assert!(
        hir.contains("aug.9:dict<str, int>[aug.10:str] = (aug.11:int + 6:int):int"),
        "{hir}"
    );
}

#[test]
fn narrowed_optional_retains_not_none_straight_line_and_in_loops() {
    ok("\
fn main() {
    let mut x: int | None = 1;
    if x is not None {
        x += 2;
        x += 3;
        for i in range(4) {
            x += i;
        }
        let mut k = 0;
        while k < 2 {
            x += k;
            k += 1;
        }
        print(x + 1);
    }
}
");
}

#[test]
fn all_twelve_reserved_dunder_names_are_rejected_in_impl_and_trait() {
    let with_plain = [
        ("__iadd__", "__add__"),
        ("__isub__", "__sub__"),
        ("__imul__", "__mul__"),
        ("__itruediv__", "__truediv__"),
        ("__ifloordiv__", "__floordiv__"),
        ("__imod__", "__mod__"),
    ];
    for (reserved, plain) in with_plain {
        let src = format!(
            "struct S {{ x: int }}\nimpl S {{\n    fn {reserved}(self, o: S) -> S {{ return self; }}\n}}\nfn main() {{}}\n"
        );
        rejects(
            &src,
            1,
            &[
                &format!(
                    "method name `{reserved}` is reserved for future in-place compound assignment"
                ),
                "reserved dunder name",
                &format!(
                    "implement `{plain}` instead (compound assignment dispatches to `{plain}`), or pick another method name"
                ),
            ],
        );
    }
    let without_plain = [
        "__ipow__",
        "__iand__",
        "__ior__",
        "__ixor__",
        "__ilshift__",
        "__irshift__",
    ];
    for reserved in without_plain {
        let src =
            format!("trait T {{\n    fn {reserved}(self, o: Self) -> Self;\n}}\nfn main() {{}}\n");
        rejects(
            &src,
            1,
            &[
                &format!(
                    "method name `{reserved}` is reserved for future in-place compound assignment"
                ),
                "reserved dunder name",
                "pick another method name",
            ],
        );
    }

    // Trait impls must also report the reserved-name error before trait-method matching.
    rejects(
        "\
struct B {
    x: int
}

impl Add for B {
    fn __add__(self, o: B) -> B {
        return B(x=self.x + o.x);
    }

    fn __iadd__(self, o: B) -> B {
        return B(x=self.x + o.x);
    }
}

fn main() {}
",
        1,
        &[
            "method name `__iadd__` is reserved for future in-place compound assignment",
            "reserved dunder name",
            "implement `__add__` instead (compound assignment dispatches to `__add__`), or pick another method name",
        ],
    );
}

#[test]
fn checked_generic_list_vs_definition_time_list_rejection() {
    // Valid: checked generic instantiated with list<int>.
    ok("\
fn sum_all<T: Add>(mut acc: T, xs: list<T>) -> T {
    for x in xs {
        acc += x;
    }
    return acc;
}

fn main() {
    let out = sum_all([1], [[2], [3]]);
    print(out);
}
");

    // Invalid: concrete list<T> inside a checked generic body is rejected at
    // definition time even when never called.
    rejects(
        "\
fn bad<T: Add>(x: T) {
    let mut xs: list<T> = [x];
    xs += [x];
}

fn main() {}
",
        1,
        &[
            "`+=` is not defined for `list<T>`",
            "`list<T>` has no `+=` operator",
        ],
    );

    // Valid: checked generic instantiated with `bytes`.
    ok("\
fn sum_all<T: Add>(mut acc: T, xs: list<T>) -> T {
    for x in xs {
        acc += x;
    }
    return acc;
}

fn main() {
    let out = sum_all(b\"a\", [b\"b\", b\"c\"]);
    print(out);
}
");

    // Invalid: concrete `bytes` target is rejected by Option A3.
    rejects(
        "\
fn main() {
    let b = b\"a\";
    b += b\"b\";
}
",
        1,
        &[
            "`+=` is not defined for `bytes`",
            "`bytes` has no `+=` operator",
            "use `b.extend(...)` to append in place, or `b = b + c` to concatenate into a new `bytes` value",
        ],
    );
}

#[test]
fn uninitialized_mut_compound_assign_does_not_cascade_and_immutable_stays_uninitialized() {
    // Mutable local: `u += 1` reports one uninitialized-use error and suppresses
    // the cascading error at `print(u)`.
    rejects(
        "\
fn main() {
    let mut u: int;
    u += 1;
    print(u);
}
",
        1,
        &["use of possibly-uninitialized variable `u`"],
    );

    // Immutable `let`: compound assignment never counts as an initializing write
    // (RFC-0011 §4.2 #2), so a subsequent `v = 1` does not report a second write.
    rejects(
        "\
fn main() {
    let v: int;
    v += 1;
    v = 1;
    print(v);
}
",
        1,
        &["use of possibly-uninitialized variable `v`"],
    );
}
