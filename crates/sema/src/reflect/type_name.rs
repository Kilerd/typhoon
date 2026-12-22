//! Canonical bare display names for `@type_name(T)` (RFC-0016 §4.9 #1).
//!
//! Uses bare canonical display spellings (`Box<int>`, `Either<int, str>`,
//! `OpaqueKind::name`) — never module-qualified and never `$`-mangled — so
//! native LLVM and WebAssembly produce byte-identical strings.

use crate::check::Checker;
use crate::types::{Nominal, Type, TypeId};

impl Checker<'_> {
    /// Returns the canonical bare type name of `ty` for `@type_name(T)`.
    pub(crate) fn bare_type_name(&self, ty: TypeId) -> String {
        match self.types.get(ty) {
            Type::Error => "{unknown}".to_string(),
            Type::Unit => "None".to_string(),
            Type::Int => "int".to_string(),
            Type::Float => "float".to_string(),
            Type::Bool => "bool".to_string(),
            Type::Str => "str".to_string(),
            Type::Bytes => "bytes".to_string(),
            Type::CPtr => "c_ptr".to_string(),
            Type::List(elem) => format!("list<{}>", self.bare_type_name(elem)),
            Type::Set(elem) => format!("set<{}>", self.bare_type_name(elem)),
            Type::Dict(key, value) => {
                format!(
                    "dict<{}, {}>",
                    self.bare_type_name(key),
                    self.bare_type_name(value)
                )
            }
            Type::Tuple(members) => {
                let inner: Vec<String> = self
                    .types
                    .tuple_members(members)
                    .iter()
                    .map(|&m| self.bare_type_name(m))
                    .collect();
                format!("tuple<{}>", inner.join(", "))
            }
            Type::Optional(inner) => format!("{} | None", self.bare_type_name(inner)),
            Type::Result(ok, err) => {
                format!(
                    "Result<{}, {}>",
                    self.bare_type_name(ok),
                    self.bare_type_name(err)
                )
            }
            Type::Struct(id) => self.types.class(id).name.clone(),
            Type::Enum(id) => self.types.bare_nominal_text(Nominal::Enum(id)),
            Type::Opaque(kind) => kind.name().to_string(),
        }
    }
}
