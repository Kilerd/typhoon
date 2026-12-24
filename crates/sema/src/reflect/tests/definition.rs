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

/// The number in every `work(..)` of `src` whose unused result is reported, in the order of
/// the diagnostics: `3` for one that the definition reports, `3 in f<int>` for an instance.
/// There must be no other error.
#[track_caller]
fn dropped(src: &'static str) -> Vec<String> {
    dropped_in(&[("main.ty", src)])
}

/// [`dropped`] for a program of several files.
#[track_caller]
fn dropped_in(files: &[(&str, &'static str)]) -> Vec<String> {
    let (res, _) = check_with_std(files, StdSources::production());
    let Err(err) = res else { return Vec::new() };
    let mut out = Vec::new();
    for report in err.split("error: ").skip(1) {
        assert!(report.starts_with("unused `Result` value\n"), "{err}");
        let (_, call) = report.split_once("work(").expect("the call is shown");
        let (number, _) = call.split_once(')').expect("the call has an argument");
        out.push(match report.split_once("note: in instantiation of `") {
            Some((_, rest)) => format!("{number} in {}", rest.split('`').next().unwrap_or(rest)),
            None => number.to_string(),
        });
    }
    out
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

#[test]
fn an_arm_that_a_parameter_chooses_is_checked_in_each_instance() {
    let found = dropped(
        r#"
fn work(n: int) -> Result<int, str> { Ok(n) }

fn f<T>(x: T) {
    const match int {
        T => { work(1); }
        _ => { work(2); }
    }
}

fn checked<T: Eq>(x: T) {
    const match int {
        T => { work(3); }
        _ => { work(4); }
    }
}

fn main() {
    f(1);
    f("s");
    checked(1);
    checked("s");
}
"#,
    );
    assert_eq!(
        found,
        [
            "1 in f<int>",
            "2 in f<str>",
            "3 in checked<int>",
            "4 in checked<str>"
        ]
    );
}

#[test]
fn an_arm_that_no_instance_takes_reports_nothing() {
    // Only the arm of the other type drops a result.
    let found = dropped(
        r#"
fn work(n: int) -> Result<int, str> { Ok(n) }

fn by_int<T>(x: T) {
    const match int {
        T => { work(1); }
        _ => {}
    }
}

fn by_others<T: Eq>(x: T) {
    const match int {
        T => {}
        _ => { work(2); }
    }
}

fn main() {
    by_int("s");
    by_others(1);
}
"#,
    );
    assert_eq!(found, [""; 0]);
}

#[test]
fn a_parameter_inside_a_pattern_chooses_the_arm() {
    let found = dropped(
        r#"
struct Pair<A, B> { a: A, b: B }
union Maybe<A> { Some(A), Nothing }
struct Set<A: Hash> { a: A }

fn work(n: int) -> Result<int, str> { Ok(n) }

fn f<T>(x: T) {
    const match tuple<int, str> {
        tuple<int, T> => { work(1); }
        tuple<T, str> => { work(2); }
        _ => { work(3); }
    }
    const match list<dict<str, tuple<int, bool>>> {
        list<dict<str, tuple<T, bool>>> => { work(4); }
        _ => { work(5); }
    }
    const match Pair<Maybe<int>, int | None> {
        Pair<Maybe<T>, T | None> => { work(6); }
        _ => { work(7); }
    }
    # Without a bound on `T`, `Set<T>` is no type until `T` is known.
    const match Set<int> {
        Set<T> => { work(8); }
        _ => { work(9); }
    }
    const match dict<str, Set<int>> {
        dict<_, Set<T>> => { work(10); }
        _ => { work(11); }
    }
    const match tuple<list<int>, Result<int, str>> {
        tuple<list<T>, Result<T, str>> => { work(12); }
        _ => { work(13); }
    }
}

fn hashed<T: Hash>(x: T) {
    const match tuple<int, set<int>> {
        tuple<int, set<T>> => { work(14); }
        _ => { work(15); }
    }
}

fn main() {
    f(1);
    f("s");
    hashed(1);
    hashed("s");
}
"#,
    );
    assert_eq!(
        found,
        [
            "2 in f<int>",
            "4 in f<int>",
            "6 in f<int>",
            "8 in f<int>",
            "10 in f<int>",
            "12 in f<int>",
            "1 in f<str>",
            "5 in f<str>",
            "7 in f<str>",
            "9 in f<str>",
            "11 in f<str>",
            "13 in f<str>",
            "14 in hashed<int>",
            "15 in hashed<str>",
        ]
    );
}

#[test]
fn an_arm_that_no_parameter_can_change_is_checked_at_the_definition() {
    // The first arm of each that can match does so for every `T`. `f` is never called.
    let found = dropped(
        r#"
struct Pair<A, B> { a: A, b: B }
struct Twin<A, B> { a: A, b: B }

fn work(n: int) -> Result<int, str> { Ok(n) }

fn f<T>(x: T) {
    const match int {
        int => { work(1); }
        T => { work(2); }
        _ => { work(3); }
    }
    const match tuple<int, str> {
        tuple<T, int> => { work(4); }
        tuple<T, T, T> => { work(5); }
        list<tuple<int, T>> => { work(6); }
        Pair<T, str> => { work(7); }
        _ => { work(8); }
    }
    const match Pair<int, str> {
        Pair<T, int> => { work(9); }
        Twin<T, str> => { work(13); }
        struct => { work(10); }
        Pair<int, T> => { work(11); }
        _ => { work(12); }
    }
}

fn main() {}
"#,
    );
    assert_eq!(found, ["1", "8", "10"]);
}

#[test]
fn a_struct_of_another_module_is_another_type() {
    let main = r#"
import m;

struct Pair<A, B> { a: A, b: B }

fn work(n: int) -> Result<int, str> { Ok(n) }

fn f<T>(x: T) {
    const match Pair<int, str> {
        m.Pair<T, str> => { work(1); }
        _ => { work(2); }
    }
    const match m.Pair<int, str> {
        m.Pair<T, str> => { work(3); }
        _ => { work(4); }
    }
}

fn main() {
    f(1);
}
"#;
    let other = "pub struct Pair<A, B> { a: A, b: B }\n";
    let found = dropped_in(&[("main.ty", main), ("m.ty", other)]);
    assert_eq!(found, ["2", "3 in f<int>"]);
}

#[test]
fn a_mistake_that_no_instance_repairs_is_not_put_off() {
    // With a bound on `T`, the definition reports every mistake in its types, so the
    // mistake is all there is to say: what is in the body is not looked at.
    let err = rejected(
        r#"
struct S { a: int }

fn never<T: Eq>(x: T) {
    const for f in @fields(nope) {
        const for f in @fields(S) {}
    }
    const match nope {
        _ => { const for x in @fields(S) {} }
    }
}

fn main() {}
"#,
    );
    let mistake = "cannot find type `nope` in this scope";
    assert_eq!(err.matches(mistake).count(), 2, "{err}");
    assert_eq!(err.matches("error: ").count(), 2, "{err}");
}

#[test]
fn a_target_without_a_type_yet_is_checked_in_each_instance() {
    // Without a bound on `T`, `Set<T>` is no type until `T` is known.
    let found = dropped(
        r#"
struct Set<A: Hash> { a: A }
union Slot<A: Hash> { Full(A), Empty }

fn work(n: int) -> Result<int, str> { Ok(n) }

fn f<T>(x: T) {
    const for f in @fields(Set<T>) { work(1); }
    const for m in @tuple_fields(tuple<int, Set<T>>) {
        const if m.index == 0 { work(2); }
    }
    const for v in @variants(Slot<T>) {
        const if v.is_unit { work(3); }
    }
    let set = const build Set<T> for f { work(4); x };
}

fn never<T>(x: T) {
    const for f in @fields(Set<T>) { work(5); }
    let set = const build Set<T> for f { work(6); x };
}

fn main() {
    f(1);
}
"#,
    );
    assert_eq!(
        found,
        ["1 in f<int>", "2 in f<int>", "3 in f<int>", "4 in f<int>"]
    );
}
