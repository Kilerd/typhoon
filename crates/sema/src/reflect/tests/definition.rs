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
/// Another call has its `work(..)` in a comment behind it. There must be no other error.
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
fn a_descriptor_that_hides_a_local_of_the_same_body_is_reported_at_the_definition() {
    let template = r#"
struct S { a: int }

fn never<T: Eq>(x: T, r: Result<int, str>) {
    const match T {
        list<K> => {
            const for K in @fields(S) {}  # a type
            let K = const build S for K { 1 };  # still the type
            const for K in @fields(S) {}  # the local
            if True { let K = 1; const for K in @fields(S) {} }  # the inner local
            const for K in @fields(S) {}  # the outer one
            const for y in @fields(S) {}
            for y in [1] { const for y in @fields(S) {} }  # the variable
            const for y in @fields(S) {}
            match r {
                Ok(y) => { const for y in @fields(S) {} }  # the binding
                _ => { const for y in @fields(S) {} }
            }
            const for f in @fields(S) {
                let f = 0;  # hides the descriptor
                const for f in @fields(S) {}  # so does this one
            }
        }
        _ => { const for K in @fields(S) {} }
    }
}

fn main() {}
"#;
    // The line of each mistake among those that its report shows, and what it hides.
    let mistakes = |src: &'static str| -> Vec<(Vec<usize>, &str)> {
        let labels = [
            "names a type in scope",
            "shadows an in-scope variable or parameter",
            "is an active compile-time descriptor",
            "shadows an outer compile-time descriptor",
        ];
        let read = |report: &str| {
            let lines = report.lines().filter_map(|line| line.split_once(" | "));
            let shown = lines.filter_map(|(number, _)| number.trim().parse().ok());
            let label = labels.into_iter().find(|label| report.contains(label));
            (shown.collect(), label.unwrap_or("another mistake"))
        };
        rejected(src).split("error: ").skip(1).map(read).collect()
    };
    let (a_type, a_local) = (
        "names a type in scope",
        "shadows an in-scope variable or parameter",
    );
    let expected = [
        (vec![7], a_type),
        (vec![8], a_type),
        (vec![8, 9], a_local),
        (vec![10], a_local),
        (vec![8, 11], a_local),
        (vec![13], a_local),
        (vec![16], a_local),
        (vec![19, 20], "is an active compile-time descriptor"),
        (vec![19, 20, 21], "shadows an outer compile-time descriptor"),
    ];
    assert_eq!(mistakes(template), expected);
    // A function that takes the arm says the same.
    let plain = template
        .replace("<T: Eq>(x: T, ", "(")
        .replace("const match T", "const match list<int>");
    assert_eq!(mistakes(plain.leak()), expected);
}

#[test]
fn a_descriptor_outside_a_put_off_body_comes_before_a_local_in_it() {
    let err = rejected(
        r#"
struct S { a: int }

fn never<T: Eq>(x: T) {
    const for f in @fields(S) {
        const if T == int {
            let f = 0;
            const for f in @fields(S) {}
        }
    }
}

fn main() {}
"#,
    );
    assert!(
        err.contains("`f` is an active compile-time descriptor"),
        "{err}"
    );
    assert!(
        err.contains("shadows an outer compile-time descriptor"),
        "{err}"
    );
    assert_eq!(err.matches("error: ").count(), 2, "{err}");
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
        tuple<T, str, T> => { work(5); }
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
    const match nope {
        T => { const for x in @fields(S) {} }
        _ => {}
    }
}

fn main() {}
"#,
    );
    let mistake = "cannot find type `nope` in this scope";
    assert_eq!(err.matches(mistake).count(), 3, "{err}");
    assert_eq!(err.matches("error: ").count(), 3, "{err}");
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

#[test]
fn an_arm_that_no_type_argument_can_take_is_ruled_out_at_the_definition() {
    // None of these is called.
    let found = dropped(
        r#"
trait Named { fn name(self) -> str; }
struct Pair<A, B> { a: A, b: B }
@derive(Eq)
struct Box<A> { a: A }
struct Tag { a: int }
impl Named for Tag { fn name(self) -> str { "tag" } }

fn work(n: int) -> Result<int, str> { Ok(n) }

fn free<T, U>(x: T, y: U) {
    # Two places want two types, on their own or behind other parts of the pattern.
    const match tuple<int, str> {
        tuple<T, T> => { work(1); }
        _ => { work(2); }
    }
    const match dict<str, Pair<int, list<str>>> {
        dict<K, Pair<T, list<T>>> => { work(3); }
        _ => { work(4); }
    }
    const match Result<tuple<int, bool>, tuple<str, bool>> {
        Result<tuple<T, U>, tuple<T, U>> => { work(5); }
        _ => { work(6); }
    }
    const match tuple<int | None, str | None> {
        tuple<T | None, T | None> => { work(7); }
        _ => { work(8); }
    }
    # `None` is no type argument.
    const match tuple<Result<None, str>, int> {
        tuple<Result<T, str>, int> => { work(9); }
        _ => { work(10); }
    }
    # What `T` is in one arm says nothing about another.
    const match tuple<int, str> {
        tuple<T, int> => { work(11); }
        tuple<U, U> => { work(12); }
        tuple<T, str> => { work(13); }
        _ => { work(14); }
    }
}

fn hashed<T: Hash>(x: T) {
    const match float {
        T => { work(15); }
        _ => { work(16); }
    }
    const match tuple<list<int> | None, int> {
        tuple<T | None, int> => { work(17); }
        _ => { work(18); }
    }
}

fn compared<T: Eq>(x: T) {
    # `Box<set<int>>` derives `Eq`, but its field has none.
    const match Box<set<int>> {
        T => { work(19); }
        _ => { work(20); }
    }
}

fn named<T: Named>(x: T) {
    const match int {
        T => { work(21); }
        _ => { work(22); }
    }
}

fn main() {}
"#,
    );
    assert_eq!(found, ["16", "18", "20", "22", "2", "4", "6", "8", "10"]);
}

#[test]
fn an_arm_that_some_type_argument_takes_is_left_to_the_instances() {
    let found = dropped(
        r#"
trait Named { fn name(self) -> str; }
@derive(Eq)
struct Box<A> { a: A }
struct Tag { a: int }
impl Named for Tag { fn name(self) -> str { "tag" } }

fn work(n: int) -> Result<int, str> { Ok(n) }

fn free<T, U>(x: T, y: U) {
    const match tuple<int, list<int>> {
        tuple<T, list<T>> => { work(1); }
        _ => { work(2); }
    }
    # `T | None` is `T` for a `T` that has a `None` already.
    const match tuple<int | None, int | None> {
        tuple<T | None, T> => { work(3); }
        _ => { work(4); }
    }
    const match tuple<int, str> {
        tuple<T, U> => { work(5); }
        _ => { work(6); }
    }
}

fn hashed<T: Hash>(x: T) {
    const match tuple<int | None, bool> {
        tuple<T | None, bool> => { work(7); }
        _ => { work(8); }
    }
}

fn compared<T: Eq>(x: T) {
    const match Box<list<int>> {
        T => { work(9); }
        _ => { work(10); }
    }
}

fn named<T: Named>(x: T) {
    const match Tag {
        T => { work(11); }
        _ => { work(12); }
    }
}

fn main() {
    let maybe: int | None = 1;
    free(1, "s");
    free(maybe, 1);
    hashed(1);
    hashed("s");
    compared(Box(a=[1]));
    compared(1);
    named(Tag(a=1));
}
"#,
    );
    assert_eq!(
        found,
        [
            "1 in free<int, str>",
            "4 in free<int, str>",
            "5 in free<int, str>",
            "2 in free<int | None, int>",
            "3 in free<int | None, int>",
            "6 in free<int | None, int>",
            "7 in hashed<int>",
            "8 in hashed<str>",
            "9 in compared<Box<list<int>>>",
            "10 in compared<int>",
            "11 in named<Tag>",
        ]
    );
}

#[test]
fn a_part_of_a_value_that_was_put_off_is_judged_in_each_instance() {
    let found = dropped(
        r#"
fn bounded<T: Eq>(x: T, xs: list<Result<int, str>>, c: bool) {
    let ys = const match int {
        T => { xs }
        _ => { xs }
    };
    ys.pop();  # work(1)
    let _ = ys.pop();
    if c { ys.pop(); } else { print(1); }  # work(2)
    if c { ys.pop() }  # work(3)
    let zs = ys;
    while c { zs.pop(); }  # work(4)
}

fn free<T>(x: T, xs: list<Result<int, str>>, c: bool) {
    let ys = const match int {
        T => { xs }
        _ => { xs }
    };
    ys.pop();  # work(5)
    let _ = ys.pop();
    if c { ys.pop() }  # work(6)
}

fn annotated<T: Eq>(x: T, xs: list<Result<int, str>>) {
    let ys: list<Result<int, str>> = const match int {
        T => { xs }
        _ => { xs }
    };
    ys.pop();  # work(7)
    let _ = ys.pop();
}

fn by_instance<T: Eq>(x: T, xs: list<Result<int, str>>) {
    let ys = const if T == int { xs } else { [1] };
    ys.pop();  # work(8)
}

fn never<T: Eq>(x: T, xs: list<Result<int, str>>) {
    let ys = const if T == int { xs } else { xs };
    ys.pop();  # work(9)
}

fn main() {
    let xs: list<Result<int, str>> = [];
    bounded(1, xs, True);
    bounded("s", xs, True);
    free(1, xs, True);
    free("s", xs, True);
    annotated(1, xs);
    by_instance("s", xs);
    by_instance(1, xs);
}
"#,
    );
    assert_eq!(
        found,
        [
            "7",
            "1 in bounded<int>",
            "2 in bounded<int>",
            "3 in bounded<int>",
            "4 in bounded<int>",
            "5 in free<int>",
            "6 in free<int>",
            "8 in by_instance<int>",
        ]
    );
}

#[test]
fn a_call_that_a_definition_cannot_type_is_judged_in_each_instance() {
    // Nothing is known of `x`, and nothing is put off.
    let found = dropped(
        r#"
struct Loud { a: int }
struct Quiet { a: int }

impl Loud {
    fn go(self) -> Result<int, str> { Ok(1) }
}
impl Quiet {
    fn go(self) -> int { 1 }
}

fn f<T>(x: T) {
    x.go();  # work(1)
}

fn main() {
    f(Quiet(a=1));
    f(Loud(a=1));
}
"#,
    );
    assert_eq!(found, ["1 in f<Loud>"]);
}

#[test]
fn an_item_whose_type_is_the_parameter_is_never_a_result() {
    // The function puts something off, but knows the type of the item: `T`.
    let found = dropped(
        r#"
fn f<T: Eq>(xs: list<T>) {
    let n = const match int {
        T => { 1 }
        _ => { 2 }
    };
    xs.pop();
    print(n);
}

fn main() {
    let xs: list<Result<int, str>> = [];
    f(xs);
}
"#,
    );
    assert_eq!(found, [""; 0]);
}
