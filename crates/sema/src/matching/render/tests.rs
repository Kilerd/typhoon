use typhoon_diag::{Diagnostic, Diagnostics, FileId, Span};
use typhoon_std_sources::StdSources;

use super::*;
use crate::check::Checker;
use crate::hir;
use crate::matching::analysis::diagnostic_words;
use crate::matching::patterns::Pat;
use crate::matching::usefulness::{Checked, MAX_WORK, text_words};
use crate::types::{FieldInfo, StructPath, VariantInfo};

const SPAN: Span = Span {
    file: FileId::DUMMY,
    start: 0,
    end: 0,
};

fn build(ctor: Ctor, fields: Vec<Pat>) -> Pat {
    Pat::ctor(ctor, fields, SPAN)
}

fn flag(value: bool) -> Pat {
    build(Ctor::Bool(value), Vec::new())
}

fn any() -> Pat {
    Pat::wild(SPAN)
}

/// Declares an enum `base` of `module` with a variant `V0`, `V1`, ... of
/// each of `shapes`.
fn declare(types: &mut TypeTable, module: &str, base: &str, shapes: Vec<VariantShape>) -> TypeId {
    let (id, ty) = types.declare_enum(StructPath {
        module: module.to_string(),
        base: base.to_string(),
        args: Vec::new(),
    });
    let variants = shapes
        .into_iter()
        .enumerate()
        .map(|(i, shape)| VariantInfo {
            name: format!("V{i}"),
            shape,
        })
        .collect();
    types.set_variants(id, variants);
    ty
}

/// The first missing values of `ty`, at most `limit`, past `arms`.
fn missing(
    usefulness: &mut Usefulness,
    types: &TypeTable,
    ty: TypeId,
    arms: &[Pat],
    limit: usize,
) -> Checked<Vec<Witness>> {
    for arm in arms {
        let id = usefulness.intern(arm)?;
        usefulness.add_arm(id)?;
    }
    let mut found = usefulness.witnesses(types, ty, limit)?;
    let mut out: Vec<Witness> = std::iter::from_fn(|| found.pop()).collect();
    out.reverse();
    Ok(out)
}

/// Checks that `witnesses` read as `text`, and that [`measure`] counts what
/// [`render`] makes, stopping once it is past the bytes there are.
#[track_caller]
fn reads(
    types: &TypeTable,
    usefulness: &Usefulness,
    witnesses: &[Witness],
    ty: TypeId,
    text: &str,
) {
    let size = text.len();
    assert_eq!(render(types, usefulness, witnesses, ty, size), text);
    for most in [size, size + 1, usize::MAX] {
        assert_eq!(measure(types, usefulness, witnesses, ty, most), size);
    }
    for most in 0..size {
        let measured = measure(types, usefulness, witnesses, ty, most);
        assert!(
            measured > most && measured <= size,
            "{text}: {measured} bytes with room for {most}"
        );
    }
}

#[test]
fn missing_values_of_a_union_read_as_patterns() -> Checked<()> {
    let mut types = TypeTable::new();
    let field = |name: &str| FieldInfo {
        name: name.to_string(),
        ty: TypeId::BOOL,
    };
    let shapes = vec![
        VariantShape::Unit,
        VariantShape::Tuple(vec![TypeId::BOOL, TypeId::BOOL]),
        VariantShape::Named(vec![field("a"), field("b")]),
    ];
    let ty = declare(&mut types, "", "U", shapes);
    let unit = || build(Ctor::Variant(0), Vec::new());
    let pair = |tag, a, b| build(Ctor::Variant(tag), vec![a, b]);
    let all = |tag| pair(tag, any(), any());
    for (arms, text) in [
        (vec![], "`_`"),
        (vec![all(1)], "`U.V0`, `U.V2(..)`"),
        (vec![all(2)], "`U.V0`, `U.V1(_, _)`"),
        (
            vec![unit(), all(2), pair(1, any(), flag(true))],
            "`U.V1(_, False)`",
        ),
        (
            vec![unit(), all(1), pair(2, flag(true), any())],
            "`U.V2(a=False, ..)`",
        ),
        (
            vec![unit(), all(1), pair(2, any(), flag(true))],
            "`U.V2(b=False, ..)`",
        ),
        (
            vec![
                unit(),
                all(1),
                pair(2, flag(true), any()),
                pair(2, any(), flag(true)),
            ],
            "`U.V2(a=False, b=False)`",
        ),
    ] {
        let mut usefulness = Usefulness::new()?;
        let found = missing(&mut usefulness, &types, ty, &arms, 4)?;
        reads(&types, &usefulness, &found, ty, text);
    }
    Ok(())
}

#[test]
fn missing_values_of_builtin_types_read_as_patterns() -> Checked<()> {
    let mut types = TypeTable::new();
    let bool_ = TypeId::BOOL;
    let one = types.tuple_of(&[bool_]);
    let two = types.tuple_of(&[bool_, bool_]);
    let optional = types.optional_of(bool_);
    let result = types.result_of(bool_, bool_);
    let numbered = types.tuple_of(&[TypeId::INT, bool_]);
    let tuple = |fields| build(Ctor::Tuple, fields);
    let held = |variant, inner| build(Ctor::Result(variant), vec![inner]);
    let number = build(Ctor::Int(-7), Vec::new());
    for (ty, arms, text) in [
        (bool_, vec![flag(false)], "`True`"),
        (one, vec![tuple(vec![flag(true)])], "`(False,)`"),
        (two, vec![tuple(vec![any(), flag(true)])], "`(_, False)`"),
        (
            optional,
            vec![build(Ctor::Present, vec![flag(true)])],
            "`None`, `False`",
        ),
        (
            result,
            vec![
                held(hir::Variant::Ok, flag(true)),
                held(hir::Variant::Err, flag(false)),
            ],
            "`Ok(False)`, `Err(True)`",
        ),
        (
            numbered,
            vec![tuple(vec![number, flag(true)])],
            "`(-7, False)`, `(_, _)`",
        ),
    ] {
        let mut usefulness = Usefulness::new()?;
        let found = missing(&mut usefulness, &types, ty, &arms, 4)?;
        reads(&types, &usefulness, &found, ty, text);
    }
    Ok(())
}

/// The missing value `(text, text, True)`, and its type.
fn literal_twice(
    usefulness: &mut Usefulness,
    types: &mut TypeTable,
    text: &str,
) -> Checked<(Vec<Witness>, TypeId)> {
    let ty = types.tuple_of(&[TypeId::STR, TypeId::STR, TypeId::BOOL]);
    let literal = || build(Ctor::Str(text.to_string()), Vec::new());
    let arm = build(Ctor::Tuple, vec![literal(), literal(), flag(false)]);
    Ok((missing(usefulness, types, ty, &[arm], 1)?, ty))
}

#[test]
fn a_literal_reads_as_written_in_source() -> Checked<()> {
    let mut types = TypeTable::new();
    let mut usefulness = Usefulness::new()?;
    let kinds = "\"\\\n\t\r\0\u{1}\u{f}\u{10}\u{1f} ~\u{7f}\u{80}\u{9f}\u{a0}é漢🚀";
    let escaped = r#"\"\\\n\t\r\0\u{1}\u{f}\u{10}\u{1f} ~\u{7f}\u{80}\u{9f}"#;
    let quoted = format!("\"{escaped}\u{a0}é漢🚀\"");
    let (found, ty) = literal_twice(&mut usefulness, &mut types, kinds)?;
    let text = format!("`({quoted}, {quoted}, True)`");
    reads(&types, &usefulness, &found, ty, &text);
    Ok(())
}

#[test]
fn a_literal_is_counted_a_character_at_a_time_and_once() -> Checked<()> {
    let mut types = TypeTable::new();
    for (unit, each) in [("\u{1f}", 6), ("\n", 2), ("x", 1), ("🚀", 4)] {
        let mut usefulness = Usefulness::new()?;
        let (found, ty) = literal_twice(&mut usefulness, &mut types, &unit.repeat(1000))?;
        // The first one stops at the character that goes past the bytes
        // there are.
        let literal = 1000 * each + 2;
        for most in [4, 100, 3 * each, literal / 2, literal] {
            let measured = measure(&types, &usefulness, &found, ty, most);
            assert!(
                measured > most && measured <= most + each,
                "{measured} bytes with room for {most}"
            );
        }
        // The second one is not read again: it counts at once.
        let before = "`(".len() + literal + ", ".len();
        let measured = measure(&types, &usefulness, &found, ty, before);
        assert_eq!(measured, before + literal);
    }
    Ok(())
}

#[test]
fn a_name_of_another_module_is_counted_in_its_two_parts() -> Checked<()> {
    let mut types = TypeTable::new();
    let shapes = vec![VariantShape::Unit, VariantShape::Unit];
    let ty = declare(&mut types, "shapes.flat", "Figure", shapes);
    let id = types.enum_of(ty).expect("an enum");
    let mut usefulness = Usefulness::new()?;
    let arm = build(Ctor::Variant(0), Vec::new());
    let found = missing(&mut usefulness, &types, ty, &[arm], 1)?;
    for (display, name) in [
        ("shapes", "shapes.flat.Figure"),
        ("shapes.flat", "Figure"),
        ("", "shapes.flat.Figure"),
    ] {
        types.set_display_module(display);
        assert_eq!(types.enum_pattern_name(id), name);
        reads(&types, &usefulness, &found, ty, &format!("`{name}.V1`"));
    }
    // What is counted ends with the piece that goes past `most`.
    let sizes =
        [0, 1, 11, 12, 13, 18, 19].map(|most| measure(&types, &usefulness, &found, ty, most));
    assert_eq!(sizes, [1, 12, 12, 13, 19, 19, 20]);
    Ok(())
}

/// The error of a `match` on `ty` with the one arm `arm`, unless its checks
/// take more than `limit`, and the work counted.
fn judge(
    checker: &Checker<'_>,
    ty: TypeId,
    arm: &Pat,
    limit: usize,
) -> Checked<(Option<Diagnostic>, usize)> {
    let mut usefulness = Usefulness::with_limit(limit)?;
    let id = usefulness.intern(arm)?;
    usefulness.add_arm(id)?;
    let found = checker.non_exhaustive(&mut usefulness, ty, SPAN);
    let diag = found.ok().map(|diag| diag.expect("a value is missing"));
    Ok((diag, usefulness.spent()))
}

/// A tuple of `width` enums called `name`, and the arm of their first
/// variants.
fn wide(checker: &mut Checker<'_>, name: &str, width: usize) -> (TypeId, Pat) {
    let shapes = vec![VariantShape::Unit, VariantShape::Unit];
    let member = declare(&mut checker.types, "", name, shapes);
    let ty = checker.types.tuple_of(&vec![member; width]);
    let first = build(Ctor::Variant(0), Vec::new());
    (ty, build(Ctor::Tuple, vec![first; width]))
}

#[test]
fn a_diagnostic_within_the_budget_is_paid_for_once_by_its_size() -> Checked<()> {
    let mut diags = Diagnostics::new();
    let mut checker = Checker::new(&mut diags, StdSources::production());
    let (ty, arm) = wide(&mut checker, "Enum", 8);

    // The work of the search alone.
    let mut search = Usefulness::new()?;
    let id = search.intern(&arm)?;
    search.add_arm(id)?;
    let wild = search.intern(&any())?;
    assert!(search.useful(&checker.types, wild, ty, &mut [])?);
    assert_eq!(search.witnesses(&checker.types, ty, 4)?.len(), 4);

    let (diag, spent) = judge(&checker, ty, &arm, MAX_WORK)?;
    let diag = diag.expect("within the budget");
    assert_eq!(spent, search.spent() + diagnostic_words(&diag));
    let row = |at: usize| {
        let mut items = vec!["Enum.V0"; at];
        items.push("Enum.V1");
        items.resize(8, "_");
        format!("`({})`", items.join(", "))
    };
    let label = format!(
        "missing patterns: {}, {}, {}, and more",
        row(7),
        row(6),
        row(5)
    );
    assert_eq!(diag.labels[0].message, label);

    // That much is enough, and one word less is not.
    let (enough, _) = judge(&checker, ty, &arm, spent)?;
    assert_eq!(
        enough.map(|diag| diag.labels[0].message.clone()),
        Some(label)
    );
    assert!(judge(&checker, ty, &arm, spent - 1)?.0.is_none());
    Ok(())
}

#[test]
fn a_text_past_the_budget_is_given_up_at_the_name_that_goes_past_it() -> Checked<()> {
    // More than a gigabyte of text: a name of 4 MiB in each of 100 columns.
    let name = "Enum".repeat(1 << 20);
    let mut diags = Diagnostics::new();
    let mut checker = Checker::new(&mut diags, StdSources::production());
    let (ty, arm) = wide(&mut checker, &name, 100);
    let (diag, spent) = judge(&checker, ty, &arm, MAX_WORK)?;
    assert!(diag.is_none());
    let most = MAX_WORK + text_words(name.len()) + 1;
    assert!(spent > MAX_WORK && spent <= most, "{spent} words of work");
    Ok(())
}

#[test]
fn a_literal_past_the_budget_is_given_up_at_one_of_its_characters() -> Checked<()> {
    let mut diags = Diagnostics::new();
    let mut checker = Checker::new(&mut diags, StdSources::production());
    let ty = checker.types.tuple_of(&[TypeId::STR, TypeId::BOOL]);
    // It reads as 36,002 bytes, which take 4,501 words.
    let literal = build(Ctor::Str("\u{1f}".repeat(6000)), Vec::new());
    let arm = build(Ctor::Tuple, vec![literal, flag(true)]);
    let (diag, spent) = judge(&checker, ty, &arm, MAX_WORK)?;
    assert!(diag.is_some_and(|diag| diag.labels[0].message.len() > 36_000));
    let limit = spent - 3000;
    let (diag, spent) = judge(&checker, ty, &arm, limit)?;
    assert!(diag.is_none());
    assert_eq!(spent, limit + 1);
    Ok(())
}
