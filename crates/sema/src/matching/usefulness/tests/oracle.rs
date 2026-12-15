//! Random `match`es over small types, checked against every value: each
//! arm is reachable exactly when some value reaches it, the `match` is
//! exhaustive exactly when every value is matched, and every missing
//! pattern stands for a value no arm matches. The values of an `int` are
//! the literals the patterns use and one more.

use super::super::*;
use super::{Plain, found_plain, int, lit, or, span, wild};
use crate::types::{FieldInfo, StructPath, VariantInfo, VariantShape};

/// How many `match`es are drawn, and the most arms one has.
const MATCHES: usize = 1_500;
const ARMS: u64 = 7;
/// The `int` literals patterns use; values also include [`OTHER`].
const LITERALS: i64 = 3;
const OTHER: i64 = 99;

/// A value of one of the types below.
#[derive(Debug, Clone, PartialEq)]
enum Value {
    Bool(bool),
    Int(i64),
    None,
    Present(Box<Value>),
    Tuple(Vec<Value>),
    Variant(u32, Vec<Value>),
    Result(bool, Box<Value>),
}

/// A small type, shaped as the checker sees it.
#[derive(Debug, Clone)]
enum Ty {
    Bool,
    Int,
    Optional(Box<Ty>),
    Tuple(Vec<Ty>),
    /// `enum E { A, B(bool), C(x: int, y: bool | None) }`.
    E,
    Result(Box<Ty>, Box<Ty>),
}

/// A xorshift generator: the cases are the same on every run.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n.max(1)
    }
}

fn e_fields(tag: u32) -> Vec<Ty> {
    match tag {
        1 => vec![Ty::Bool],
        2 => vec![Ty::Int, Ty::Optional(Box::new(Ty::Bool))],
        _ => Vec::new(),
    }
}

fn random_ty(rng: &mut Rng, depth: u32) -> Ty {
    let leaf = depth == 0 || rng.below(3) == 0;
    match if leaf { rng.below(2) } else { 2 + rng.below(4) } {
        0 => Ty::Bool,
        1 => Ty::Int,
        // `T | None | None` is `T | None`.
        2 => match random_ty(rng, depth - 1) {
            Ty::Optional(inner) => Ty::Optional(inner),
            inner => Ty::Optional(Box::new(inner)),
        },
        3 => {
            let width = 1 + rng.below(3);
            Ty::Tuple((0..width).map(|_| random_ty(rng, depth - 1)).collect())
        }
        4 => Ty::E,
        _ => Ty::Result(
            Box::new(random_ty(rng, depth - 1)),
            Box::new(random_ty(rng, depth - 1)),
        ),
    }
}

/// A random pattern for a value of `ty`, without `|` when `plain`.
fn random_pat(rng: &mut Rng, ty: &Ty, plain: bool) -> Pat {
    let roll = rng.below(10);
    if roll < 3 {
        return wild();
    }
    if roll == 3 && !plain {
        let alternatives = (0..2 + rng.below(2))
            .map(|_| random_pat(rng, ty, true))
            .collect();
        return or(alternatives);
    }
    match ty {
        Ty::Bool => lit(rng.below(2) == 0),
        Ty::Int => int(i64::try_from(rng.below(3)).unwrap_or_default()),
        Ty::Optional(inner) => {
            if rng.below(3) == 0 {
                Pat::ctor(Ctor::None, Vec::new(), span())
            } else {
                Pat::ctor(Ctor::Present, vec![random_pat(rng, inner, plain)], span())
            }
        }
        Ty::Tuple(members) => {
            let fields = members.iter().map(|m| random_pat(rng, m, plain)).collect();
            Pat::ctor(Ctor::Tuple, fields, span())
        }
        Ty::E => {
            let tag = u32::try_from(rng.below(3)).unwrap_or_default();
            let fields = e_fields(tag)
                .iter()
                .map(|f| random_pat(rng, f, plain))
                .collect();
            Pat::ctor(Ctor::Variant(tag), fields, span())
        }
        Ty::Result(ok, err) => {
            let is_ok = rng.below(2) == 0;
            let inner = if is_ok { ok } else { err };
            let variant = if is_ok {
                hir::Variant::Ok
            } else {
                hir::Variant::Err
            };
            Pat::ctor(
                Ctor::Result(variant),
                vec![random_pat(rng, inner, plain)],
                span(),
            )
        }
    }
}

/// How many values `ty` has, up to a bound.
fn count(ty: &Ty) -> u64 {
    match ty {
        Ty::Bool => 2,
        Ty::Int => 4,
        Ty::Optional(inner) => 1 + count(inner),
        Ty::Tuple(members) => members.iter().fold(1, |n, m| n.saturating_mul(count(m))),
        Ty::E => 15,
        Ty::Result(ok, err) => count(ok).saturating_add(count(err)),
    }
}

/// Every value of `ty`.
fn values(ty: &Ty) -> Vec<Value> {
    match ty {
        Ty::Bool => vec![Value::Bool(false), Value::Bool(true)],
        Ty::Int => (0..LITERALS).chain([OTHER]).map(Value::Int).collect(),
        Ty::Optional(inner) => std::iter::once(Value::None)
            .chain(
                values(inner)
                    .into_iter()
                    .map(|v| Value::Present(Box::new(v))),
            )
            .collect(),
        Ty::Tuple(members) => product(members).into_iter().map(Value::Tuple).collect(),
        Ty::E => (0..3)
            .flat_map(|tag| {
                product(&e_fields(tag))
                    .into_iter()
                    .map(move |fields| Value::Variant(tag, fields))
            })
            .collect(),
        Ty::Result(ok, err) => values(ok)
            .into_iter()
            .map(|v| Value::Result(true, Box::new(v)))
            .chain(
                values(err)
                    .into_iter()
                    .map(|v| Value::Result(false, Box::new(v))),
            )
            .collect(),
    }
}

/// Every list of a value of each of `members`.
fn product(members: &[Ty]) -> Vec<Vec<Value>> {
    members.iter().fold(vec![Vec::new()], |lists, member| {
        let choices = values(member);
        lists
            .iter()
            .flat_map(|list| {
                choices.iter().map(move |value| {
                    let mut longer = list.clone();
                    longer.push(value.clone());
                    longer
                })
            })
            .collect()
    })
}

fn matches(pat: &Pat, value: &Value) -> bool {
    let fields = match &pat.kind {
        PatKind::Wild | PatKind::Bind(_) => return true,
        PatKind::Or(alternatives) => return alternatives.iter().any(|a| matches(a, value)),
        PatKind::Ctor(_, fields) => fields,
    };
    let all = |items: &[Value]| fields.iter().zip(items).all(|(f, v)| matches(f, v));
    match (&pat.kind, value) {
        (PatKind::Ctor(Ctor::Bool(b), _), Value::Bool(v)) => b == v,
        (PatKind::Ctor(Ctor::Int(i), _), Value::Int(v)) => i == v,
        (PatKind::Ctor(Ctor::None, _), Value::None) => true,
        (PatKind::Ctor(Ctor::Present, _), Value::Present(inner)) => {
            all(std::slice::from_ref(inner.as_ref()))
        }
        (PatKind::Ctor(Ctor::Tuple, _), Value::Tuple(items)) => all(items),
        (PatKind::Ctor(Ctor::Variant(t), _), Value::Variant(v, items)) => t == v && all(items),
        (PatKind::Ctor(Ctor::Result(variant), _), Value::Result(is_ok, inner)) => {
            (*variant == hir::Variant::Ok) == *is_ok && all(std::slice::from_ref(inner.as_ref()))
        }
        // A constructor of another type, or another constructor of this one.
        (PatKind::Ctor(..), _) | (PatKind::Wild | PatKind::Bind(_) | PatKind::Or(_), _) => false,
    }
}

/// A witness as a pattern: `_` stands for any value.
fn witness_pat(witness: &Plain) -> Pat {
    match witness {
        Plain::Wild => wild(),
        Plain::Ctor(ctor, fields) => Pat::ctor(
            ctor.clone(),
            fields.iter().map(witness_pat).collect(),
            span(),
        ),
    }
}

/// The checker's type for `ty`; `e` is the enum.
fn type_id(types: &mut TypeTable, ty: &Ty, e: TypeId) -> TypeId {
    match ty {
        Ty::Bool => TypeId::BOOL,
        Ty::Int => TypeId::INT,
        Ty::Optional(inner) => {
            let inner = type_id(types, inner, e);
            types.optional_of(inner)
        }
        Ty::Tuple(members) => {
            let members: Vec<TypeId> = members.iter().map(|m| type_id(types, m, e)).collect();
            types.tuple_of(&members)
        }
        Ty::E => e,
        Ty::Result(ok, err) => {
            let (ok, err) = (type_id(types, ok, e), type_id(types, err, e));
            types.result_of(ok, err)
        }
    }
}

fn declare_e(types: &mut TypeTable) -> TypeId {
    let (id, ty) = types.declare_enum(StructPath {
        module: String::new(),
        base: "E".to_string(),
        args: Vec::new(),
    });
    let optional = types.optional_of(TypeId::BOOL);
    let variants = vec![
        VariantInfo {
            name: "A".to_string(),
            shape: VariantShape::Unit,
        },
        VariantInfo {
            name: "B".to_string(),
            shape: VariantShape::Tuple(vec![TypeId::BOOL]),
        },
        VariantInfo {
            name: "C".to_string(),
            shape: VariantShape::Named(vec![
                FieldInfo {
                    name: "x".to_string(),
                    ty: TypeId::INT,
                },
                FieldInfo {
                    name: "y".to_string(),
                    ty: optional,
                },
            ]),
        },
    ];
    types.set_variants(id, variants);
    ty
}

/// Checks one random `match` against its values; the work it took.
fn check_one(rng: &mut Rng, types: &mut TypeTable, e: TypeId) -> Checked<usize> {
    let mut ty = random_ty(rng, 3);
    while count(&ty) > 2_000 {
        ty = random_ty(rng, 3);
    }
    let id = type_id(types, &ty, e);
    let all = values(&ty);
    let arms: Vec<Pat> = (0..1 + rng.below(ARMS))
        .map(|_| random_pat(rng, &ty, false))
        .collect();
    let mut usefulness = Usefulness::new()?;
    for (i, arm) in arms.iter().enumerate() {
        let query = usefulness.intern(arm)?;
        let reachable = usefulness.useful(types, query, id, &mut [])?;
        let reached = all
            .iter()
            .any(|v| matches(arm, v) && !arms[..i].iter().any(|a| matches(a, v)));
        assert_eq!(reachable, reached, "arm {i} of {arms:#?} on {ty:?}");
        usefulness.add_arm(query)?;
    }
    let wild = usefulness.intern(&wild())?;
    let open = usefulness.useful(types, wild, id, &mut [])?;
    let missed: Vec<&Value> = all
        .iter()
        .filter(|v| !arms.iter().any(|a| matches(a, v)))
        .collect();
    assert_eq!(open, !missed.is_empty(), "{arms:#?} on {ty:?}");
    let found = found_plain(&mut usefulness, types, id, 4)?;
    assert_eq!(
        found.is_empty(),
        missed.is_empty(),
        "{found:?} for {arms:#?}"
    );
    for witness in &found {
        let pat = witness_pat(witness);
        assert!(
            missed.iter().any(|v| matches(&pat, v)),
            "{witness:?} stands for no missed value of {arms:#?} on {ty:?}"
        );
    }
    Ok(usefulness.spent())
}

#[test]
fn random_matches_agree_with_their_values() -> Checked<()> {
    let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
    let mut types = TypeTable::new();
    let e = declare_e(&mut types);
    let mut most = 0;
    for _ in 0..MATCHES {
        most = most.max(check_one(&mut rng, &mut types, e)?);
    }
    assert!(most < MAX_WORK / 100, "{most} work for one match");
    Ok(())
}
