use super::*;

fn assigned(definite: &[bool], maybe: &[bool]) -> Assigned {
    Assigned {
        definite: definite.to_vec(),
        maybe: maybe.to_vec(),
    }
}

#[test]
fn join_intersects_definite_and_unions_maybe() {
    let a = assigned(&[true, true, false], &[true, true, false]);
    let b = assigned(&[true, false], &[true, false]);
    let joined = Assigned::join(Flow::Falls, &a, Flow::Falls, &b);
    assert_eq!(joined.definite, [true, false, false]);
    assert_eq!(joined.maybe, [true, true, false]);
}

#[test]
fn join_ignores_a_diverging_branch() {
    let a = assigned(&[true], &[true]);
    let b = assigned(&[false], &[false]);
    let joined = Assigned::join(Flow::Diverges, &a, Flow::Falls, &b);
    assert_eq!(joined.definite, [false]);
    assert_eq!(joined.maybe, [false]);
    let joined = Assigned::join(Flow::Diverges, &a, Flow::Diverges, &a);
    assert_eq!(joined.maybe, [false]);
}

#[test]
fn scopes_restore_shadowed_names() {
    let mut scopes = Scopes::default();
    scopes.bind("x", hir::LocalId(0));
    let mark = scopes.undo.len();
    scopes.bind("x", hir::LocalId(1));
    scopes.bind("y", hir::LocalId(2));
    assert_eq!(scopes.get("x"), Some(hir::LocalId(1)));
    scopes.restore(mark);
    assert_eq!(scopes.get("x"), Some(hir::LocalId(0)));
    assert!(!scopes.contains("y"));
}
