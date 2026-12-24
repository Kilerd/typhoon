//! What a definition says about a `const` construct whose outcome depends on a type
//! parameter, and what it leaves to the instances (RFC-0016 §4.11).

use typhoon_std_sources::StdSources;

use super::check_with_std;

/// The rendered diagnostics of a program, a `main.ty`, that must be rejected.
#[track_caller]
fn rejected(src: &'static str) -> String {
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    res.expect_err("expected the program to be rejected")
}

#[test]
fn a_descriptor_named_like_a_type_around_it_is_reported_at_the_definition() {
    // `never` has no instance, and `called` has two: one report for each descriptor.
    let err = rejected(
        r#"
struct S { a: int }
union U { A, B(int) }

fn never<T: Eq>(x: T) {
    const match list<T> {
        list<K> => { const for K in @fields(S) {} }
    }
}

fn called<T: Eq>(x: T, u: U) {
    const match Result<T, list<T>> {
        Result<Good, Bad> => {
            const for Good in @fields(S) {}
            const match u as Bad(payload) {}
            const match u as v(Good) {}
            let s = const build S for Bad { 1 };
        }
    }
}

fn main() {
    called(1, U.A);
    called("a", U.A);
}
"#,
    );
    for (name, count) in [("K", 1), ("Good", 2), ("Bad", 2)] {
        let headline =
            format!("compile-time descriptor `{name}` shadows an existing `{name}` in scope");
        assert_eq!(err.matches(&headline).count(), count, "{err}");
        assert_eq!(
            err.matches(&format!("`{name}` names a type in scope"))
                .count(),
            count,
            "{err}"
        );
    }
    assert_eq!(err.matches("error: ").count(), 5, "{err}");
    assert!(!err.contains("in instantiation of"), "{err}");
}

#[test]
fn a_descriptor_that_hides_two_things_is_reported_once() {
    // `f` is a descriptor, `x` a parameter and `S` a type when an arm binds a type like it.
    let err = rejected(
        r#"
struct S { a: int }

fn never<T: Eq>(x: T) {
    const for f in @fields(S) {
        const match list<T> {
            list<f> => { const for f in @fields(S) {} }
        }
    }
    const match list<T> {
        list<x> => { const for x in @fields(S) {} }
    }
    const match list<T> {
        list<S> => { const for S in @fields(S) {} }
    }
}

fn main() {}
"#,
    );
    assert!(
        err.contains("shadows an outer compile-time descriptor"),
        "{err}"
    );
    assert!(
        err.contains("shadows an in-scope variable or parameter"),
        "{err}"
    );
    // An arm may not bind `S` itself, which is one more.
    assert!(err.contains("type pattern binding `S` shadows"), "{err}");
    assert!(err.contains("`S` names a type in scope"), "{err}");
    assert_eq!(err.matches("error: ").count(), 4, "{err}");
}

#[test]
fn a_descriptor_may_take_the_name_of_a_type_of_another_arm() {
    let src = r#"
struct S { a: int }

fn never<T: Eq>(x: T) {
    const match T {
        list<K> => {}
        set<E> => { const for K in @fields(S) {} }
        _ => { const for E in @fields(S) {} }
    }
    const for K in @fields(S) {}
}

fn main() {}
"#;
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    res.expect("no descriptor hides a type");
}
