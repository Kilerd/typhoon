use typhoon_diag::{FileId, Span};

use super::*;

const COLUMNS: usize = 30;

fn span() -> Span {
    Span {
        file: FileId::DUMMY,
        start: 0,
        end: 0,
    }
}

fn lit(value: bool) -> Pat {
    Pat::ctor(Ctor::Bool(value), Vec::new(), span())
}

/// `False | True`, which covers every `bool`.
fn either() -> Pat {
    Pat {
        kind: PatKind::Or(vec![lit(false), lit(true)]),
        span: span(),
    }
}

/// `(_, ..., value, ..., _)` over [`COLUMNS`] columns, `value` in column
/// `at`.
fn in_one_column(value: bool, at: usize) -> Pat {
    let fields = (0..COLUMNS)
        .map(|i| {
            if i == at {
                lit(value)
            } else {
                Pat::wild(span())
            }
        })
        .collect();
    Pat::ctor(Ctor::Tuple, fields, span())
}

/// Adds `arms` in turn, as a `match` does; whether each was reachable.
fn add_arms(usefulness: &mut Usefulness, types: &TypeTable, ty: TypeId, arms: &[Pat]) -> Vec<bool> {
    arms.iter()
        .map(|arm| {
            let id = usefulness.intern(arm);
            let reachable = usefulness.useful(types, id, ty, &[]);
            usefulness.add_arm(id);
            reachable
        })
        .collect()
}

/// `(False | True, ...)` over [`COLUMNS`] columns.
fn every_column_either() -> Pat {
    Pat::ctor(Ctor::Tuple, vec![either(); COLUMNS], span())
}

#[test]
fn a_bar_in_every_column_takes_a_step_per_column() {
    // Each column splits into `False` and `True`, which leave the same rest:
    // solved once, it is not searched again.
    let mut types = TypeTable::new();
    let ty = types.tuple_of(&[TypeId::BOOL; COLUMNS]);
    let mut usefulness = Usefulness::new();
    let arm = usefulness.intern(&every_column_either());
    usefulness.add_arm(arm);
    let wild = usefulness.intern(&Pat::wild(span()));
    assert!(!usefulness.useful(&types, wild, ty, &[]));
    assert!(usefulness.witnesses(&types, ty, 4).is_empty());
    assert!(
        usefulness.steps <= 2 * COLUMNS,
        "{} steps for {COLUMNS} columns",
        usefulness.steps
    );
}

#[test]
fn the_witness_search_skips_what_is_covered() {
    // `Ok` comes first in the domain order, and every `Ok` is covered: the
    // search finds `Err(_)` without walking the ways `Ok` is covered.
    let mut types = TypeTable::new();
    let tuple = types.tuple_of(&[TypeId::BOOL; COLUMNS]);
    let ty = types.result_of(tuple, TypeId::INT);
    let mut usefulness = Usefulness::new();
    let ok = Pat::ctor(
        Ctor::Result(hir::Variant::Ok),
        vec![every_column_either()],
        span(),
    );
    let arm = usefulness.intern(&ok);
    usefulness.add_arm(arm);
    let found = usefulness.witnesses(&types, ty, 4);
    let [Witness::Ctor(Ctor::Result(hir::Variant::Err), fields)] = found.as_slice() else {
        panic!("expected only `Err(_)`, found {found:?}");
    };
    assert!(matches!(fields.as_slice(), [Witness::Wild]), "{fields:?}");
    assert!(
        usefulness.steps <= 2 * COLUMNS + 4,
        "{} steps for {COLUMNS} columns",
        usefulness.steps
    );
}

#[test]
fn arms_past_a_covering_pair_take_a_few_steps_each() {
    // `(True, _, ...)` and `(False, _, ...)` cover every value: past them,
    // every arm meets a row of wildcards as soon as the tuple is opened,
    // and no column is searched.
    let mut types = TypeTable::new();
    let ty = types.tuple_of(&[TypeId::BOOL; COLUMNS]);
    let arms: Vec<Pat> = (0..COLUMNS)
        .flat_map(|at| [in_one_column(true, at), in_one_column(false, at)])
        .collect();
    let mut usefulness = Usefulness::new();
    let reachable = add_arms(&mut usefulness, &types, ty, &arms);
    assert_eq!(reachable.iter().filter(|&&r| r).count(), 2, "{reachable:?}");
    let wild = usefulness.intern(&Pat::wild(span()));
    assert!(!usefulness.useful(&types, wild, ty, &[]));
    assert!(
        usefulness.steps <= 5 * arms.len(),
        "{} steps for {} arms",
        usefulness.steps,
        arms.len()
    );
}

#[test]
fn a_value_in_each_column_leaves_one_missing_value() {
    // `(True, _, ...)`, `(_, True, _, ...)`, ...: each arm is reachable,
    // and the one value they miss is all `False`. Each arm walks the
    // columns before its own; the witness search walks each column once,
    // as `True` past it is covered.
    let mut types = TypeTable::new();
    let ty = types.tuple_of(&[TypeId::BOOL; COLUMNS]);
    let arms: Vec<Pat> = (0..COLUMNS).map(|at| in_one_column(true, at)).collect();
    let mut usefulness = Usefulness::new();
    let reachable = add_arms(&mut usefulness, &types, ty, &arms);
    assert!(reachable.iter().all(|&r| r), "{reachable:?}");
    let found = usefulness.witnesses(&types, ty, 4);
    let [Witness::Ctor(Ctor::Tuple, fields)] = found.as_slice() else {
        panic!("expected one tuple, found {found:?}");
    };
    assert_eq!(fields.len(), COLUMNS);
    assert!(
        fields
            .iter()
            .all(|f| matches!(f, Witness::Ctor(Ctor::Bool(false), _))),
        "{fields:?}"
    );
    assert!(
        usefulness.steps <= COLUMNS * COLUMNS,
        "{} steps for {COLUMNS} columns",
        usefulness.steps
    );
}

#[test]
fn equal_patterns_share_one_id_whatever_they_bind() {
    let mut usefulness = Usefulness::new();
    let bind = Pat {
        kind: PatKind::Bind(0),
        span: span(),
    };
    let wild = usefulness.intern(&Pat::wild(span()));
    assert_eq!(usefulness.intern(&bind), wild);
    let a = usefulness.intern(&Pat::ctor(
        Ctor::Tuple,
        vec![either(), bind.clone()],
        span(),
    ));
    let b = usefulness.intern(&Pat::ctor(
        Ctor::Tuple,
        vec![either(), Pat::wild(span())],
        span(),
    ));
    assert_eq!(a, b);
}
