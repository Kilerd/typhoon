//! LLVM IR snapshots pinning RFC-0009 `bytes` and `float` bit-conversion
//! lowering (§4.10, §4.11, §4.15 #1):
//!
//! * inline element read (`load i8` + `zext i8 ... to i64`);
//! * inline element write and range check (`icmp uge i64 ..., 256`, `trunc`, `store i8`);
//! * bytes literal constant (`private unnamed_addr constant [n x i8]` + `@ty_bytes_from`);
//! * NaN normalization of `to_bits` (`fcmp uno` + `select`).

const PROGRAM: &str = "\
fn read_byte(b: bytes, i: int) -> int {
    return b[i];
}

fn write_byte(b: bytes, i: int, v: int) {
    b[i] = v;
}

fn make_literal() -> bytes {
    return b\"AB\\x00\\xff\";
}

fn bits_of(x: float) -> int {
    return x.to_bits();
}

fn from_bits(n: int) -> float {
    return float.from_bits(n);
}

fn main() {
    let b = make_literal();
    write_byte(b, 1, 67);
    print(read_byte(b, 0), bits_of(from_bits(0)));
}
";

#[test]
fn bytes_and_float_bits_ir() {
    let ir = typhoon_codegen::compile_to_llvm_ir("bytes.ty", PROGRAM)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    for needle in [
        "load i8,",
        "zext i8",
        "icmp uge i64",
        "trunc i64",
        "store i8",
        "private unnamed_addr constant [4 x i8]",
        "@ty_bytes_from",
        "fcmp uno double",
        "select i1",
        "bitcast double",
        "bitcast i64",
    ] {
        assert!(ir.contains(needle), "missing `{needle}` in:\n{ir}");
    }
    insta::assert_snapshot!(ir);
}
