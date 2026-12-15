//! The small enums that say which operation one [`ExprKind`] performs.

// Only for the doc links.
#[cfg(doc)]
use super::ExprKind;

/// What a [`ExprKind::Propagate`] unwraps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PropagateKind {
    /// A `Result<T, E>` in a function returning `Result<U, E>`.
    Result,
    /// A `T | None` in a function returning `U | None`.
    Optional,
}

/// The number type of an [`ExprKind::ParseNumber`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberKind {
    /// `int.parse`.
    Int,
    /// `float.parse`.
    Float,
}

/// The `str` methods of DESIGN §4.6. `str` is immutable, so each one returns a
/// fresh value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StrMethod {
    /// `s.upper()`, ASCII-only case mapping.
    Upper,
    /// `s.lower()`, ASCII-only case mapping.
    Lower,
    /// `s.strip()`, ASCII whitespace on both ends.
    Strip,
    /// `s.split(sep)` into a `list<str>`; an empty separator panics.
    Split,
    /// `sep.join(parts)`.
    Join,
    /// `s.startswith(prefix)`.
    StartsWith,
    /// `s.endswith(suffix)`.
    EndsWith,
    /// `s.find(sub)`, a code-point index or `-1`.
    Find,
    /// `s.replace(old, new)`.
    Replace,
    /// `s.encode() -> bytes` (RFC-0009 §4.5 #1).
    Encode,
    /// `s.byte_len() -> int` (RFC-0009 §4.5 #4).
    ByteLen,
}

impl StrMethod {
    /// The name as written in source.
    pub fn as_str(self) -> &'static str {
        match self {
            StrMethod::Upper => "upper",
            StrMethod::Lower => "lower",
            StrMethod::Strip => "strip",
            StrMethod::Split => "split",
            StrMethod::Join => "join",
            StrMethod::StartsWith => "startswith",
            StrMethod::EndsWith => "endswith",
            StrMethod::Find => "find",
            StrMethod::Replace => "replace",
            StrMethod::Encode => "encode",
            StrMethod::ByteLen => "byte_len",
        }
    }
}
