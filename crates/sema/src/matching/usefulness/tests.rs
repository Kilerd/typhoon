use typhoon_diag::{FileId, Span};

use super::*;
use crate::types::{FieldInfo, StructPath, VariantInfo, VariantShape};

mod bounds;
mod heap;
mod oracle;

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

fn int(value: i64) -> Pat {
    Pat::ctor(Ctor::Int(value), Vec::new(), span())
}

fn wild() -> Pat {
    Pat::wild(span())
}

fn or(alternatives: Vec<Pat>) -> Pat {
    Pat {
        kind: PatKind::Or(alternatives),
        span: span(),
    }
}

/// `False | True`, which covers every `bool`.
fn either() -> Pat {
    or(vec![lit(false), lit(true)])
}

/// `(False | True, ...)` over [`COLUMNS`] columns.
fn every_column_either() -> Pat {
    Pat::ctor(Ctor::Tuple, vec![either(); COLUMNS], span())
}

/// `(_, ..., value, ..., _)` over [`COLUMNS`] columns, `value` in column
/// `at`.
fn in_one_column(value: bool, at: usize) -> Pat {
    let fields = (0..COLUMNS)
        .map(|i| if i == at { lit(value) } else { wild() })
        .collect();
    Pat::ctor(Ctor::Tuple, fields, span())
}

/// A witness as a test reads it: its constructors themselves.
#[derive(Debug, PartialEq)]
enum Plain {
    Wild,
    Ctor(Ctor, Vec<Plain>),
}

fn plain(usefulness: &Usefulness, witness: &Witness) -> Plain {
    match witness {
        Witness::Wild => Plain::Wild,
        Witness::Ctor(id, fields) => Plain::Ctor(
            usefulness.ctor_of(*id).cloned().unwrap_or(Ctor::None),
            fields
                .iter()
                .map(|field| plain(usefulness, field))
                .collect(),
        ),
    }
}

/// Up to `limit` missing values of `ty`, as a test reads them.
fn found_plain(
    usefulness: &mut Usefulness,
    types: &TypeTable,
    ty: TypeId,
    limit: usize,
) -> Checked<Vec<Plain>> {
    let found = usefulness.witnesses(types, ty, limit)?;
    Ok(found.iter().map(|w| plain(usefulness, w)).collect())
}

/// Adds `arms` in turn, as a `match` does; whether each was reachable.
fn add_arms(
    usefulness: &mut Usefulness,
    types: &TypeTable,
    ty: TypeId,
    arms: &[Pat],
) -> Checked<Vec<bool>> {
    arms.iter()
        .map(|arm| {
            let id = usefulness.intern(arm)?;
            let reachable = usefulness.useful(types, id, ty, &mut [])?;
            usefulness.add_arm(id)?;
            Ok(reachable)
        })
        .collect()
}

/// Whether some value of `ty` matches no arm `usefulness` holds.
fn open(usefulness: &mut Usefulness, types: &TypeTable, ty: TypeId) -> Checked<bool> {
    let wild = usefulness.intern(&wild())?;
    usefulness.useful(types, wild, ty, &mut [])
}

/// Declares `enum E { A, B, C, P(on: bool) }`.
fn abc_p(types: &mut TypeTable) -> TypeId {
    let (id, ty) = types.declare_enum(StructPath {
        module: String::new(),
        base: "E".to_string(),
        args: Vec::new(),
    });
    let unit = |name: &str| VariantInfo {
        name: name.to_string(),
        shape: VariantShape::Unit,
    };
    let p = VariantInfo {
        name: "P".to_string(),
        shape: VariantShape::Named(vec![FieldInfo {
            name: "on".to_string(),
            ty: TypeId::BOOL,
        }]),
    };
    types.set_variants(id, vec![unit("A"), unit("B"), unit("C"), p]);
    ty
}

#[test]
fn a_bar_in_every_column_takes_a_step_per_column() -> Checked<()> {
    // Each column splits into `False` and `True`, which leave the same rest:
    // solved once, it is not searched again.
    let mut types = TypeTable::new();
    let ty = types.tuple_of(&[TypeId::BOOL; COLUMNS]);
    let mut usefulness = Usefulness::new()?;
    let arm = usefulness.intern(&every_column_either())?;
    usefulness.add_arm(arm)?;
    assert!(!open(&mut usefulness, &types, ty)?);
    assert!(usefulness.witnesses(&types, ty, 4)?.is_empty());
    let steps = usefulness.stats.steps;
    assert!(steps <= 4 * COLUMNS, "{steps} steps for {COLUMNS} columns");
    Ok(())
}

#[test]
fn the_witness_search_skips_what_is_covered() -> Checked<()> {
    // `Ok` comes first in the domain order, and every `Ok` is covered: the
    // search finds `Err(_)` without walking the ways `Ok` is covered.
    let mut types = TypeTable::new();
    let tuple = types.tuple_of(&[TypeId::BOOL; COLUMNS]);
    let ty = types.result_of(tuple, TypeId::INT);
    let mut usefulness = Usefulness::new()?;
    let ok = Pat::ctor(
        Ctor::Result(hir::Variant::Ok),
        vec![every_column_either()],
        span(),
    );
    let arm = usefulness.intern(&ok)?;
    usefulness.add_arm(arm)?;
    let found = found_plain(&mut usefulness, &types, ty, 4)?;
    let [Plain::Ctor(Ctor::Result(hir::Variant::Err), fields)] = found.as_slice() else {
        panic!("expected only `Err(_)`, found {found:?}");
    };
    assert!(matches!(fields.as_slice(), [Plain::Wild]), "{fields:?}");
    let steps = usefulness.stats.steps;
    assert!(
        steps <= 2 * COLUMNS + 4,
        "{steps} steps for {COLUMNS} columns"
    );
    Ok(())
}

#[test]
fn arms_past_a_covering_pair_take_a_few_steps_each() -> Checked<()> {
    // `(True, _, ...)` and `(False, _, ...)` cover every value: past them,
    // every arm meets a row of wildcards as soon as the tuple is opened,
    // and no column is searched.
    let mut types = TypeTable::new();
    let ty = types.tuple_of(&[TypeId::BOOL; COLUMNS]);
    let arms: Vec<Pat> = (0..COLUMNS)
        .flat_map(|at| [in_one_column(true, at), in_one_column(false, at)])
        .collect();
    let mut usefulness = Usefulness::new()?;
    let reachable = add_arms(&mut usefulness, &types, ty, &arms)?;
    assert_eq!(reachable.iter().filter(|&&r| r).count(), 2, "{reachable:?}");
    assert!(!open(&mut usefulness, &types, ty)?);
    let steps = usefulness.stats.steps;
    assert!(
        steps <= 5 * arms.len(),
        "{steps} steps for {} arms",
        arms.len()
    );
    Ok(())
}

#[test]
fn a_value_in_each_column_leaves_one_missing_value() -> Checked<()> {
    // `(True, _, ...)`, `(_, True, _, ...)`, ...: each arm is reachable,
    // and the one value they miss is all `False`. Each arm walks the
    // columns before its own; the witness search walks each column once,
    // as `True` past it is covered.
    let mut types = TypeTable::new();
    let ty = types.tuple_of(&[TypeId::BOOL; COLUMNS]);
    let arms: Vec<Pat> = (0..COLUMNS).map(|at| in_one_column(true, at)).collect();
    let mut usefulness = Usefulness::new()?;
    let reachable = add_arms(&mut usefulness, &types, ty, &arms)?;
    assert!(reachable.iter().all(|&r| r), "{reachable:?}");
    let found = found_plain(&mut usefulness, &types, ty, 4)?;
    let [Plain::Ctor(Ctor::Tuple, fields)] = found.as_slice() else {
        panic!("expected one tuple, found {found:?}");
    };
    assert_eq!(fields.len(), COLUMNS);
    assert!(
        fields
            .iter()
            .all(|f| matches!(f, Plain::Ctor(Ctor::Bool(false), _))),
        "{fields:?}"
    );
    let steps = usefulness.stats.steps;
    assert!(
        steps <= COLUMNS * COLUMNS,
        "{steps} steps for {COLUMNS} columns"
    );
    Ok(())
}

/// Declares an enum of `n` unit variants.
fn units(types: &mut TypeTable, n: usize) -> TypeId {
    let (id, ty) = types.declare_enum(StructPath {
        module: String::new(),
        base: "K".to_string(),
        args: Vec::new(),
    });
    let variants = (0..n)
        .map(|i| VariantInfo {
            name: format!("K{i}"),
            shape: VariantShape::Unit,
        })
        .collect();
    types.set_variants(id, variants);
    ty
}

/// `(.., x_i = False, .., k = key(2i), _)` and `(.., x_i = True, .., k =
/// key(2i + 1), _)` for each `i` below `bools`, then `(.., z = False)` and
/// `(.., z = True)`, on `tuple<bool, ..., K, bool>` for the `K` of `key`.
fn pairs_then_z(bools: usize, key: &dyn Fn(usize) -> Pat) -> Vec<Pat> {
    let row = |at: usize, value: Pat| {
        let mut fields = vec![wild(); bools + 2];
        fields[at] = value;
        fields
    };
    let mut arms = Vec::new();
    for i in 0..bools {
        for (value, k) in [(false, 2 * i), (true, 2 * i + 1)] {
            let mut fields = row(i, lit(value));
            fields[bools] = key(k);
            arms.push(Pat::ctor(Ctor::Tuple, fields, span()));
        }
    }
    arms.push(Pat::ctor(Ctor::Tuple, row(bools + 1, lit(false)), span()));
    arms.push(Pat::ctor(Ctor::Tuple, row(bools + 1, lit(true)), span()));
    arms
}

#[test]
fn literals_the_query_leaves_open_are_not_asked_about() -> Checked<()> {
    // With an `int` key, `_` and the `z` arms allow any key, which every
    // pair names a literal for: a key no arm names escapes all the pairs,
    // so they are not asked about, and the pairs themselves differ in
    // their keys. Nothing is split column by column.
    const BOOLS: usize = 24;
    let key = |k: usize| int(i64::try_from(k).unwrap_or_default());
    let arms = pairs_then_z(BOOLS, &key);
    let mut types = TypeTable::new();
    let mut members = vec![TypeId::BOOL; BOOLS];
    members.extend([TypeId::INT, TypeId::BOOL]);
    let ty = types.tuple_of(&members);
    let mut usefulness = Usefulness::new()?;
    let reachable = add_arms(&mut usefulness, &types, ty, &arms)?;
    assert!(reachable.iter().all(|&r| r), "{reachable:?}");
    assert!(!open(&mut usefulness, &types, ty)?);
    let steps = usefulness.stats.steps;
    assert!(
        steps <= 2 * arms.len(),
        "{steps} steps for {} arms",
        arms.len()
    );
    Ok(())
}

#[test]
fn rests_that_differ_in_every_column_run_out_of_work() {
    // Every arm of `pairs_then_z` is reachable and together they are
    // exhaustive, but past each column the rows of the `x`s before it are
    // left in a different combination, and `K` has no value the arms do
    // not name to cut that short: with 24 columns, deciding it takes 2^24
    // sub-problems. The search gives up at the limit instead.
    for (bools, decided) in [(6, true), (24, false)] {
        let mut types = TypeTable::new();
        let k = units(&mut types, 2 * bools);
        let mut members = vec![TypeId::BOOL; bools];
        members.extend([k, TypeId::BOOL]);
        let ty = types.tuple_of(&members);
        let key = |k: usize| {
            let tag = u32::try_from(k).unwrap_or_default();
            Pat::ctor(Ctor::Variant(tag), Vec::new(), span())
        };
        let Ok(mut usefulness) = Usefulness::new() else {
            panic!("no room for an empty matrix");
        };
        let checked = add_arms(&mut usefulness, &types, ty, &pairs_then_z(bools, &key))
            .and_then(|reachable| Ok((reachable, open(&mut usefulness, &types, ty)?)));
        match checked {
            Ok((reachable, open)) => {
                assert!(decided, "decided with {bools} columns");
                assert!(reachable.iter().all(|&r| r), "{reachable:?}");
                assert!(!open);
            }
            Err(TooComplex) => {
                assert!(!decided, "gave up with {bools} columns");
                assert!(usefulness.spent() > MAX_WORK);
                assert!(usefulness.usage().allocated <= MAX_WORK);
            }
        }
    }
}

#[test]
fn equal_rests_are_searched_once_per_column() -> Checked<()> {
    // `(False | _, ..., False | _, True)`: specializing a column by `False`
    // keeps both alternatives, which leave the same rest. The search for
    // missing values keeps one of them, so no column holds more than one
    // row.
    let mut types = TypeTable::new();
    let ty = types.tuple_of(&[TypeId::BOOL; COLUMNS + 1]);
    let mut fields = vec![or(vec![lit(false), wild()]); COLUMNS];
    fields.push(lit(true));
    let mut usefulness = Usefulness::new()?;
    let arm = usefulness.intern(&Pat::ctor(Ctor::Tuple, fields, span()))?;
    usefulness.add_arm(arm)?;
    let found = found_plain(&mut usefulness, &types, ty, 4)?;
    assert_eq!(found.len(), 4, "{found:?}");
    assert_eq!(usefulness.stats.widest, 1);
    Ok(())
}

#[test]
fn a_long_bar_on_an_optional_keeps_little() -> Checked<()> {
    // `Present(-1 | -2)`, then `0 | 1 | ... | 9999` on an `int | None`,
    // then `_`, as the walk over the alternatives asks: every alternative
    // is `Present(i)`, and only the rows that agree with it inside
    // `Present` are asked about it: the first arm, whose `|` it splits on,
    // and no earlier alternative. What a query solves is dropped after it,
    // so the rows held do not add up over the walk.
    const ALTERNATIVES: usize = 10_000;
    let mut types = TypeTable::new();
    let ty = types.optional_of(TypeId::INT);
    let present = |inner: Pat| Pat::ctor(Ctor::Present, vec![inner], span());
    let mut usefulness = Usefulness::new()?;
    let first = usefulness.intern(&present(or(vec![int(-1), int(-2)])))?;
    usefulness.add_arm(first)?;
    let mut levels = vec![usefulness.row_index()];
    let mut alternatives = Vec::new();
    for i in 0..ALTERNATIVES {
        let alternative = present(int(i64::try_from(i).unwrap_or_default()));
        let id = usefulness.intern(&alternative)?;
        assert!(usefulness.useful(&types, id, ty, &mut levels)?);
        if let Some(level) = levels.last_mut() {
            usefulness.index_row(level, id)?;
        }
        alternatives.push(alternative);
    }
    let kept = usefulness.stats.peak_remembered;
    assert!(kept <= 4, "{kept} rows remembered");
    let arm = usefulness.intern(&or(alternatives))?;
    usefulness.add_arm(arm)?;
    assert!(open(&mut usefulness, &types, ty)?);
    let fallback = usefulness.intern(&wild())?;
    usefulness.add_arm(fallback)?;
    assert!(!open(&mut usefulness, &types, ty)?);
    // The `_` queries meet every alternative once. The work counts the few
    // hundred words each query allocates.
    let kept = usefulness.stats.peak_remembered;
    assert!(kept <= 2 * (ALTERNATIVES + 2), "{kept} rows remembered");
    let work = usefulness.spent();
    assert!(
        work <= 400 * ALTERNATIVES,
        "{work} work for {ALTERNATIVES} alternatives"
    );
    Ok(())
}

#[test]
fn the_search_for_missing_values_stops_at_the_fourth() -> Checked<()> {
    // `(_, E.P(on=True))` and `(False, E.P(on=False))` on `tuple<bool, E>`:
    // `False` misses `A`, `B` and `C`; `True` matches only the first arm
    // and misses `A` first. With four found, `P` under `True` is not
    // searched.
    let mut types = TypeTable::new();
    let e = abc_p(&mut types);
    let ty = types.tuple_of(&[TypeId::BOOL, e]);
    let p = |on: bool| Pat::ctor(Ctor::Variant(3), vec![lit(on)], span());
    let arms = [
        Pat::ctor(Ctor::Tuple, vec![wild(), p(true)], span()),
        Pat::ctor(Ctor::Tuple, vec![lit(false), p(false)], span()),
    ];
    let mut usefulness = Usefulness::new()?;
    add_arms(&mut usefulness, &types, ty, &arms)?;
    let found = found_plain(&mut usefulness, &types, ty, 4)?;
    let heads: Vec<(bool, u32)> = found
        .iter()
        .filter_map(|w| match w {
            Plain::Ctor(Ctor::Tuple, fields) => match fields.as_slice() {
                [
                    Plain::Ctor(Ctor::Bool(b), _),
                    Plain::Ctor(Ctor::Variant(t), _),
                ] => Some((*b, *t)),
                _ => None,
            },
            Plain::Wild | Plain::Ctor(..) => None,
        })
        .collect();
    assert_eq!(heads, [(false, 0), (false, 1), (false, 2), (true, 0)]);
    // The subject, the tuple, `E` under `False`, and `E` under `True`.
    assert_eq!(usefulness.stats.frames, 4);
    Ok(())
}

#[test]
fn equal_patterns_share_one_id_whatever_they_bind() -> Checked<()> {
    let mut usefulness = Usefulness::new()?;
    let bind = Pat {
        kind: PatKind::Bind(0),
        span: span(),
    };
    let wild = usefulness.intern(&wild())?;
    assert_eq!(usefulness.intern(&bind)?, wild);
    let a = usefulness.intern(&Pat::ctor(
        Ctor::Tuple,
        vec![either(), bind.clone()],
        span(),
    ))?;
    let b = usefulness.intern(&Pat::ctor(
        Ctor::Tuple,
        vec![either(), Pat::wild(span())],
        span(),
    ))?;
    assert_eq!(a, b);
    Ok(())
}
