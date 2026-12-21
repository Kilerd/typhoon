//! WAT snapshots pinning RFC-0009 `bytes` and `float` bit-conversion
//! lowering (§4.10, §4.11, §4.15 #1):
//!
//! * inline element read (`i32.load8_u` + `i64.extend_i32_u`);
//! * inline element write and range check (`i64.ge_u`, `i32.store8`);
//! * bytes literal passive data segment + `ty_bytes_from`;
//! * NaN normalization of `to_bits` (`f64.ne` + `select`).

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
fn bytes_and_float_bits_wat() {
    let wasm = typhoon_codegen_wasm::compile_to_wasm("bytes.ty", PROGRAM)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let wat = wasmprinter::print_bytes(&wasm).expect("valid wasm prints");
    for needle in [
        "i32.load8_u",
        "i64.extend_i32_u",
        "i64.ge_u",
        "i32.store8",
        "ty_bytes_from",
        "f64.ne",
        "select",
        "i64.reinterpret_f64",
        "f64.reinterpret_i64",
    ] {
        assert!(wat.contains(needle), "missing `{needle}` in:\n{wat}");
    }
    insta::assert_snapshot!(wat);
}
