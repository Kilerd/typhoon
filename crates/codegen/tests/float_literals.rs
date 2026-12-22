//! Tests for deterministic LLVM IR float literal formatting:
//! short decimals, scientific notation, NaN/Inf/-0.0, and 16-17 digit ties.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::Command;

use typhoon_codegen::{compile_to_llvm_ir, format_float_literal};

fn clang_path() -> PathBuf {
    std::env::var_os("TYPHOON_CLANG")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("clang"))
}

#[test]
fn short_decimals_and_scientific_stay_readable() {
    assert_eq!(format_float_literal(0.0), "0.0");
    assert_eq!(format_float_literal(-0.0), "-0.0");
    assert_eq!(format_float_literal(1.5), "1.5");
    assert_eq!(format_float_literal(-2.25), "-2.25");
    assert_eq!(format_float_literal(1e300), "1.0e300");
    assert_eq!(format_float_literal(1e-300), "1.0e-300");
    assert_eq!(format_float_literal(1.5e20), "1.5e20");
    assert_eq!(format_float_literal(1e16), "1.0e16");
    // 15 counted mantissa digits stay in decimal form (including `1e13` -> "10000000000000.0").
    assert_eq!(format_float_literal(1e13), "10000000000000.0");
    assert_eq!(format_float_literal(1.23456789012345), "1.23456789012345");
}

#[test]
fn nan_values_are_normalized_to_canonical_quiet_nan() {
    for nan in [
        f64::NAN,
        -f64::NAN,
        f64::from_bits(0x7FF8_0000_0000_0001),
        f64::from_bits(0x7FF8_0000_0000_0042),
        f64::from_bits(0xFFF8_0000_0000_0001),
    ] {
        assert_eq!(
            format_float_literal(nan),
            "0x7FF8000000000000",
            "for bits {:#018x}",
            nan.to_bits()
        );
    }
}

const TIE_SAMPLE: &str = "-2227059643032627.25";

fn tie_value() -> f64 {
    TIE_SAMPLE.parse().expect("valid f64 tie literal")
}

#[test]
fn non_finite_and_long_significant_digits_use_hex() {
    for value in [
        f64::INFINITY,
        f64::NEG_INFINITY,
        1e14,                  // 16 counted digits due to trailing `.0` in "100000000000000.0"
        123_456_789_012_345.0, // 16 counted digits due to trailing `.0`
        std::f64::consts::PI,  // 16 significant digits
        0.1 + 0.2,             // 17 significant digits (0.30000000000000004)
        tie_value(),           // 17 significant digits, exact half-way tie
        1.234_567_890_123_456, // 16 significant digits
        1.000_000_000_000_000_2e20, // 17 significant digits in scientific form
    ] {
        let want = format!("0x{:016X}", value.to_bits());
        assert_eq!(format_float_literal(value), want, "for {value:?}");
    }
}

#[test]
fn codegen_emits_hex_for_long_literals_and_decimal_for_short() {
    let ir = compile_to_llvm_ir(
        "main.ty",
        concat!(
            "fn main() {\n",
            "    let short = 1.5;\n",
            "    let neg_zero = -0.0;\n",
            "    let sci = 1e300;\n",
            "    let pi = 3.141592653589793;\n",
            "    let tie = -2227059643032627.25;\n",
            "    print(short, neg_zero, sci, pi, tie);\n",
            "}\n",
        ),
    )
    .expect("program should compile to LLVM IR");

    assert!(ir.contains("double 1.5"), "{ir}");
    assert!(ir.contains("double -0.0"), "{ir}");
    assert!(ir.contains("double 1.0e300"), "{ir}");
    let pi_hex = format!("double 0x{:016X}", std::f64::consts::PI.to_bits());
    let tie_hex = format!("double 0x{:016X}", tie_value().to_bits());
    assert!(ir.contains(&pi_hex), "missing {pi_hex}:\n{ir}");
    assert!(ir.contains(&tie_hex), "missing {tie_hex}:\n{ir}");
}

#[test]
fn clang_roundtrips_every_formatted_float_bit_for_bit() {
    let samples: &[f64] = &[
        0.0,
        -0.0,
        1.5,
        -2.25,
        1e300,
        1e-300,
        1.5e20,
        1e13,
        1e14,
        123_456_789_012_345.0,
        1e16,
        1.234_567_890_123_45,
        f64::NAN,
        -f64::NAN,
        f64::from_bits(0x7FF8_0000_0000_0042),
        f64::from_bits(0xFFF8_0000_0000_0001),
        f64::INFINITY,
        f64::NEG_INFINITY,
        std::f64::consts::PI,
        0.1 + 0.2,
        tie_value(),
        1.000_000_000_000_000_2e20,
    ];

    let mut ir = String::from("define i32 @main() {\nentry:\n");
    for (idx, &val) in samples.iter().enumerate() {
        let lit = format_float_literal(val);
        let bits = if val.is_nan() {
            0x7FF8_0000_0000_0000u64 as i64
        } else {
            val.to_bits() as i64
        };
        let _ = writeln!(ir, "  %v{idx} = bitcast double {lit} to i64");
        let _ = writeln!(ir, "  %ok{idx} = icmp eq i64 %v{idx}, {bits}");
        let _ = writeln!(ir, "  br i1 %ok{idx}, label %next{idx}, label %fail");
        let _ = writeln!(ir, "next{idx}:");
    }
    ir.push_str("  ret i32 0\nfail:\n  ret i32 1\n}\n");

    let dir = std::env::temp_dir().join(format!("typhoon-float-lit-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let ll = dir.join("roundtrip.ll");
    let bin = dir.join("roundtrip");
    std::fs::write(&ll, &ir).unwrap();

    let build = Command::new(clang_path())
        .args(["-O0", "-Wno-override-module", "-x", "ir"])
        .arg(&ll)
        .arg("-o")
        .arg(&bin)
        .output()
        .expect("failed to invoke clang");
    assert!(
        build.status.success(),
        "clang failed:\n{}\nIR:\n{ir}",
        String::from_utf8_lossy(&build.stderr)
    );

    let run = Command::new(&bin)
        .output()
        .expect("failed to execute roundtrip binary");
    let _ = std::fs::remove_dir_all(&dir);
    assert!(
        run.status.success(),
        "bit-for-bit float roundtrip failed with {:?}",
        run.status.code()
    );
}
