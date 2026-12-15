//! The `bytes` expressions of RFC-0009, one [`ExprKind::Bytes`] node.

use super::{BytesMethod, CmpOp, Expr};
// Only for the doc links.
#[cfg(doc)]
use super::ExprKind;

/// Expressions introduced by RFC-0009 (`bytes`, `ord`/`chr`, and `float` bit
/// conversion), grouped under [`ExprKind::Bytes`] so dispatchers stay flat and
/// backends match every variant exhaustively.
#[derive(Debug, Clone)]
pub enum BytesExpr {
    /// A `bytes` literal (or `bytes()` when empty, RFC-0009 §4.1–§4.2).
    Literal(Vec<u8>),
    /// `b[i]` on `bytes`, yielding an `int` in `0..=255`.
    Get {
        /// The `bytes` value.
        bytes: Box<Expr>,
        /// The byte index; negative counts from the end.
        index: Box<Expr>,
    },
    /// `len(b)` on `bytes`, read from the header.
    Len(Box<Expr>),
    /// `b[start:stop]` on `bytes`, returning a fresh copy.
    Slice {
        /// The `bytes` value.
        bytes: Box<Expr>,
        /// First byte offset.
        start: Box<Expr>,
        /// Exclusive end byte offset.
        stop: Box<Expr>,
    },
    /// `a + c` on `bytes`, returning a fresh copy.
    Concat {
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// `==` / `!=` on `bytes`, via `ty_bytes_eq`.
    Eq {
        /// `Eq` or `Ne`.
        op: CmpOp,
        /// Left operand.
        lhs: Box<Expr>,
        /// Right operand.
        rhs: Box<Expr>,
    },
    /// One of the `bytes` methods of RFC-0009 §4.4 #1.
    Method {
        /// Which method.
        op: BytesMethod,
        /// The `bytes` receiver.
        recv: Box<Expr>,
        /// Checked positional arguments.
        args: Vec<Expr>,
    },
    /// `ord(s)` for a non-literal `str` argument (RFC-0009 §4.6 #1).
    Ord(Box<Expr>),
    /// `chr(n)` (RFC-0009 §4.6 #2).
    Chr(Box<Expr>),
    /// `x.to_bits()` on `float`, normalizing NaN to `0x7FF8000000000000` (RFC-0009 §4.7 #1).
    FloatToBits(Box<Expr>),
    /// `float.from_bits(n)` (RFC-0009 §4.7 #2).
    FloatFromBits(Box<Expr>),
}
