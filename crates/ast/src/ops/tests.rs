use super::*;

#[test]
fn unary_op_strings() {
    assert_eq!(UnaryOp::Neg.to_string(), "-");
    assert_eq!(UnaryOp::Pos.as_str(), "+");
    assert_eq!(UnaryOp::Not.as_str(), "not");
    assert_eq!(UnaryOp::BitNot.as_str(), "~");
}

#[test]
fn bin_op_strings() {
    let all = [
        (BinOp::Add, "+"),
        (BinOp::Sub, "-"),
        (BinOp::Mul, "*"),
        (BinOp::Div, "/"),
        (BinOp::FloorDiv, "//"),
        (BinOp::Mod, "%"),
        (BinOp::Pow, "**"),
        (BinOp::BitAnd, "&"),
        (BinOp::BitOr, "|"),
        (BinOp::BitXor, "^"),
        (BinOp::Shl, "<<"),
        (BinOp::Shr, ">>"),
    ];
    for (op, s) in all {
        assert_eq!(op.as_str(), s);
        assert_eq!(op.to_string(), s);
    }
}

#[test]
fn bool_op_strings() {
    assert_eq!(BoolOp::And.as_str(), "and");
    assert_eq!(BoolOp::Or.to_string(), "or");
}

#[test]
fn cmp_op_strings() {
    let all = [
        (CmpOp::Eq, "=="),
        (CmpOp::Ne, "!="),
        (CmpOp::Lt, "<"),
        (CmpOp::Le, "<="),
        (CmpOp::Gt, ">"),
        (CmpOp::Ge, ">="),
        (CmpOp::Is, "is"),
        (CmpOp::IsNot, "is not"),
        (CmpOp::In, "in"),
        (CmpOp::NotIn, "not in"),
    ];
    for (op, s) in all {
        assert_eq!(op.as_str(), s);
        assert_eq!(op.to_string(), s);
    }
}

#[test]
fn variant_strings() {
    assert_eq!(Variant::Ok.as_str(), "Ok");
    assert_eq!(Variant::Err.to_string(), "Err");
}
