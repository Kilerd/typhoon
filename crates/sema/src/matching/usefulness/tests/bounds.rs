//! What the checks of a `match` take from the heap, against what they paid
//! for, on the shapes that once took more than the limit counted: queries
//! that each share many positions with the arms, once; a long `|` of one
//! literal; a constructor with a wide payload that no arm names; the
//! missing values of a wide tuple; and a long `str` literal. Each is
//! decided in work in proportion to its size, and a search that runs out
//! of a small budget stops having taken no more than that budget allows.

use super::super::*;
use super::heap::{self, Heap};
use super::{Plain, int, lit, pairs_then_z, plain, span, units, wild};
use crate::types::{StructPath, VariantInfo, VariantShape};

/// The bytes a test's own bookkeeping may take while it is measured.
const SLACK: usize = 4096;

/// Asserts that what `usefulness` took from the heap, `heap`, is within
/// what it paid for: a list or a table that grows takes a new block of
/// twice its room, so all it took over time is at most twice what it
/// paid for, and while one block is copied to the next, both are live.
#[track_caller]
fn within_paid(usefulness: &Usefulness, heap: Heap) {
    let usage = usefulness.usage();
    let word = std::mem::size_of::<usize>();
    assert!(
        heap.allocated <= 2 * word * usage.allocated + SLACK,
        "{heap:?} taken for {usage:?} paid for"
    );
    assert!(
        heap.peak <= 2 * word * usage.peak_held + SLACK,
        "{heap:?} taken for {usage:?} paid for"
    );
    assert!(usage.allocated <= usefulness.spent(), "{usage:?}");
}

/// `(i, True, ..., True, None, ..., None)` for each `i` below `arms`, on
/// `tuple<int, bool, ..., int | None, ...>` of `width` `bool`s and
/// `width` optionals; then, for each optional, `(-1, True, ..., True, _,
/// ...)` with `None` there, as the bindings of `(-1, True, ..., True, v0,
/// ...)` are asked about. Each of those shares a different set of
/// positions with the arms, and is the only one to.
fn shared_positions(types: &mut TypeTable, arms: usize, width: usize) -> (TypeId, Vec<Pat>) {
    let optional = types.optional_of(TypeId::INT);
    let mut members = vec![TypeId::INT];
    members.extend(vec![TypeId::BOOL; width]);
    members.extend(vec![optional; width]);
    let ty = types.tuple_of(&members);
    let none = || Pat::ctor(Ctor::None, Vec::new(), span());
    let row = |first: i64, optional: &dyn Fn(usize) -> Pat| {
        let mut fields = vec![int(first)];
        fields.extend((0..width).map(|_| lit(true)));
        fields.extend((0..width).map(optional));
        Pat::ctor(Ctor::Tuple, fields, span())
    };
    let mut pats: Vec<Pat> = (0..arms)
        .map(|i| row(i64::try_from(i).unwrap_or_default(), &|_| none()))
        .collect();
    for at in 0..width {
        pats.push(row(-1, &|j| if j == at { none() } else { wild() }));
    }
    (ty, pats)
}

/// Asks of each of `arms` whether it is reachable and adds it, then asks
/// of each of `queries`; whether all of them were reachable.
fn ask(
    usefulness: &mut Usefulness,
    types: &TypeTable,
    ty: TypeId,
    (arms, queries): (&[Pat], &[Pat]),
) -> Checked<bool> {
    let mut all = true;
    for arm in arms {
        let id = usefulness.intern(arm)?;
        all &= usefulness.useful(types, id, ty, &mut [])?;
        usefulness.add_arm(id)?;
    }
    for query in queries {
        let id = usefulness.intern(query)?;
        all &= usefulness.useful(types, id, ty, &mut [])?;
    }
    Ok(all)
}

#[test]
fn queries_that_share_many_positions_once_are_scanned() -> Checked<()> {
    // A view of the arms by the positions a query shares with them would
    // cost a word per arm and position, for each query: more than the
    // limit allows. Each arm differs from the queries in its first member,
    // so a scan that compares each arm until it differs costs a few words
    // per arm.
    const ARMS: usize = 300;
    const WIDTH: usize = 240;
    let mut types = TypeTable::new();
    let (ty, pats) = shared_positions(&mut types, ARMS, WIDTH);
    let mut usefulness = Usefulness::new()?;
    let (reachable, heap) = heap::measure(|| ask(&mut usefulness, &types, ty, pats.split_at(ARMS)));
    assert!(reachable?);
    within_paid(&usefulness, heap);
    let spent = usefulness.spent();
    assert!(
        spent <= 50 * ARMS * WIDTH,
        "{spent} work for {ARMS} arms of {WIDTH} columns"
    );
    Ok(())
}

#[test]
fn a_search_out_of_a_small_budget_takes_no_more_than_it() {
    // The rows of `pairs_then_z` over 24 columns take 2^24 sub-problems,
    // and the queries of `shared_positions` take views and scans: with
    // little to spend, each stops having taken from the heap no more than
    // a constant times its budget.
    const LIMIT: usize = 200_000;
    let word = std::mem::size_of::<usize>();
    let mut types = TypeTable::new();
    let k = units(&mut types, 48);
    let mut members = vec![TypeId::BOOL; 24];
    members.extend([k, TypeId::BOOL]);
    let pairs_ty = types.tuple_of(&members);
    let key = |k: usize| {
        let tag = u32::try_from(k).unwrap_or_default();
        Pat::ctor(Ctor::Variant(tag), Vec::new(), span())
    };
    let pairs = pairs_then_z(24, &key);
    let (shared_ty, shared) = shared_positions(&mut types, 300, 240);
    for (ty, pats) in [
        (pairs_ty, pairs.split_at(pairs.len())),
        (shared_ty, shared.split_at(300)),
    ] {
        let Ok(mut usefulness) = Usefulness::with_limit(LIMIT) else {
            panic!("no room for an empty matrix");
        };
        let (found, heap) = heap::measure(|| {
            ask(&mut usefulness, &types, ty, pats)?;
            let wild = usefulness.intern(&wild())?;
            usefulness.useful(&types, wild, ty, &mut [])
        });
        assert!(found.is_err(), "decided within {LIMIT}");
        within_paid(&usefulness, heap);
        assert!(usefulness.usage().allocated <= LIMIT);
        assert!(heap.allocated <= 2 * word * LIMIT + SLACK, "{heap:?}");
    }
}

#[test]
fn a_long_bar_of_one_literal_keeps_one_row() -> Checked<()> {
    // `0 | 0 | ... | 0`, as the walk over the alternatives asks: each is
    // asked against those before it, which are one row, kept once.
    const ALTERNATIVES: usize = 50_000;
    let types = TypeTable::new();
    let mut usefulness = Usefulness::new()?;
    let zero = usefulness.intern(&int(0))?;
    let mut levels = vec![usefulness.row_index()];
    let (reachable, heap) = heap::measure(|| -> Checked<usize> {
        let mut reachable = 0;
        for _ in 0..ALTERNATIVES {
            if usefulness.useful(&types, zero, TypeId::INT, &mut levels)? {
                reachable += 1;
            }
            if let Some(level) = levels.last_mut() {
                usefulness.index_row(level, zero)?;
            }
        }
        Ok(reachable)
    });
    assert_eq!(reachable?, 1);
    within_paid(&usefulness, heap);
    let kept = levels.iter().map(|level| level.all.len()).sum::<usize>();
    assert_eq!(kept, 1);
    let spent = usefulness.spent();
    assert!(
        spent <= 100 * ALTERNATIVES,
        "{spent} work for {ALTERNATIVES} alternatives"
    );
    Ok(())
}

/// Declares `enum W { A, B(int, ..., int) }` of `fields` fields in `B`.
fn wide_payload(types: &mut TypeTable, fields: usize) -> TypeId {
    let (id, ty) = types.declare_enum(StructPath {
        module: String::new(),
        base: "W".to_string(),
        args: Vec::new(),
    });
    let variants = vec![
        VariantInfo {
            name: "A".to_string(),
            shape: VariantShape::Unit,
        },
        VariantInfo {
            name: "B".to_string(),
            shape: VariantShape::Tuple(vec![TypeId::INT; fields]),
        },
    ];
    types.set_variants(id, variants);
    ty
}

#[test]
fn a_payload_no_arm_names_is_built_only_when_listed() -> Checked<()> {
    // Only `(W.A, ..., W.A)` is matched. Down the path of `A`s, every
    // column misses `B`, whose fields are built only for the rows that
    // list it, the four found near the end of the path.
    const MEMBERS: usize = 2_000;
    const FIELDS: usize = 2_000;
    let mut types = TypeTable::new();
    let w = wide_payload(&mut types, FIELDS);
    let ty = types.tuple_of(&vec![w; MEMBERS]);
    let a = Pat::ctor(Ctor::Variant(0), Vec::new(), span());
    let mut usefulness = Usefulness::new()?;
    let arm = usefulness.intern(&Pat::ctor(Ctor::Tuple, vec![a; MEMBERS], span()))?;
    usefulness.add_arm(arm)?;
    let (found, heap) = heap::measure(|| usefulness.witnesses(&types, ty, 4));
    let found = found?;
    within_paid(&usefulness, heap);
    let found: Vec<Plain> = found.iter().map(|w| plain(&usefulness, w)).collect();
    assert_eq!(found.len(), 4);
    let Some(Plain::Ctor(Ctor::Tuple, members)) = found.first() else {
        panic!("expected a tuple first");
    };
    let Some(Plain::Ctor(Ctor::Variant(1), fields)) = members.last() else {
        panic!("expected `W.B(..)` last");
    };
    assert_eq!(fields.len(), FIELDS);
    let spent = usefulness.spent();
    assert!(
        spent <= 200 * (MEMBERS + FIELDS),
        "{spent} work for {MEMBERS} members of {FIELDS} fields"
    );
    Ok(())
}

#[test]
fn the_rows_below_a_missing_value_move_up() -> Checked<()> {
    // Only `(True, ..., True)` is matched: each missing value is `False`
    // then wildcards, found down a path through every column, its row
    // moved up the path rather than copied at each column.
    const WIDTH: usize = 3_000;
    let mut types = TypeTable::new();
    let ty = types.tuple_of(&vec![TypeId::BOOL; WIDTH]);
    let mut usefulness = Usefulness::new()?;
    let arm = usefulness.intern(&Pat::ctor(Ctor::Tuple, vec![lit(true); WIDTH], span()))?;
    usefulness.add_arm(arm)?;
    let (found, heap) = heap::measure(|| usefulness.witnesses(&types, ty, 4));
    let found = found?;
    within_paid(&usefulness, heap);
    assert_eq!(found.len(), 4);
    let spent = usefulness.spent();
    assert!(spent <= 200 * WIDTH, "{spent} work for {WIDTH} columns");
    Ok(())
}

#[test]
fn a_long_str_literal_is_paid_for_before_it_is_copied() {
    // A `str` literal is copied into the two tables of constructors the
    // first time it is met. A 1 MiB literal does not fit in a budget of
    // 1,000, which runs out before either copy is made.
    const LIMIT: usize = 1_000;
    let Ok(mut usefulness) = Usefulness::with_limit(LIMIT) else {
        panic!("no room for an empty matrix");
    };
    let text = "x".repeat(1 << 20);
    let literal = Pat::ctor(Ctor::Str(text), Vec::new(), span());
    let (found, heap) = heap::measure(|| usefulness.intern(&literal));
    assert!(found.is_err(), "a 1 MiB literal interned within {LIMIT}");
    within_paid(&usefulness, heap);
}
