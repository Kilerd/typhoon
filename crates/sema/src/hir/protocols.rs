//! The tables of protocol methods codegen calls on its own.

use std::collections::HashMap;

use super::FuncId;
use crate::types::Nominal;

// Only for the doc links.
#[cfg(doc)]
use super::ExprKind;

/// The protocol methods codegen calls on its own (DESIGN §3.11).
///
/// A class instance compared or printed directly is lowered to an ordinary
/// [`ExprKind::Call`] of its dunder method. Inside a `list`, a tuple or a
/// `T | None`, though, codegen walks the structure itself — the element loop
/// of `xs == ys`, `v in xs`, `print(xs)` — and reaches the class there; these
/// tables tell it which function to call for one element. Every method listed
/// has the canonical signature: `__eq__(self, other: C) -> bool`,
/// `__repr__(self) -> str` and `__hash__(self) -> int`.
///
/// Every probed key type (`struct`, Tier 3 `KEY_CLASS` union, and Tier 2 /
/// hand-written Tier 1 `KEY_VALUE` union) has an entry in both
/// [`Protocols::hash`] and [`Protocols::key_probe`]: every table operation on
/// such a key calls `__hash__`, then the probe function, then one
/// `ty_dict_probe_*` runtime call (see `crates/runtime/src/dict.rs`). Derived
/// Tier 1 unit keys (`KEY_I32`) hash and compare in the runtime with zero
/// callbacks and only register [`Protocols::repr`] when available.
#[derive(Debug, Clone, Default)]
pub struct Protocols {
    /// `__eq__` per class.
    pub eq: HashMap<Nominal, FuncId>,
    /// `__repr__` per class.
    pub repr: HashMap<Nominal, FuncId>,
    /// `__hash__` per class used as a dict key or a set element.
    pub hash: HashMap<Nominal, FuncId>,
    /// The probe function per key class, a synthesized
    /// `(table: set<C>, key: C, hash: int) -> int` that walks the candidates
    /// of [`ExprKind::TableProbe`] and confirms them with `__eq__`. It returns
    /// the index position of the entry holding a key equal to `key`, or -1.
    /// `table` may be any `dict<C, V>` as well: both are the same table.
    pub key_probe: HashMap<Nominal, FuncId>,
}

impl Protocols {
    /// The `__eq__` of `class`, if it has one.
    pub fn eq_of(&self, class: impl Into<Nominal>) -> Option<FuncId> {
        self.eq.get(&class.into()).copied()
    }

    /// The `__repr__` of `class`, if it has one.
    pub fn repr_of(&self, class: impl Into<Nominal>) -> Option<FuncId> {
        self.repr.get(&class.into()).copied()
    }

    /// The `__hash__` of the key class `class`.
    pub fn hash_of(&self, class: impl Into<Nominal>) -> Option<FuncId> {
        self.hash.get(&class.into()).copied()
    }

    /// The probe function of the key class `class`.
    pub fn probe_of(&self, class: impl Into<Nominal>) -> Option<FuncId> {
        self.key_probe.get(&class.into()).copied()
    }
}
