//! The LLVM lowering of `Result<T, E>` (RFC-0004 §4.7): its aggregate
//! layout, `?` through the ordinary return path with no unwinding machinery,
//! the `.parse` slot, the GC flag of a list of results and the entry glue of a
//! `main` returning `Result<None, E>`.

use typhoon_codegen::compile_to_llvm_ir;

/// Compiles `src`, panicking with the rendered diagnostics on failure.
#[track_caller]
fn ir(src: &str) -> String {
    compile_to_llvm_ir("main.ty", src).unwrap_or_else(|errors| panic!("{}", errors.join("\n")))
}

#[test]
fn a_result_is_a_tag_then_each_payload_that_is_not_unit() {
    let text = ir(concat!(
        "fn both(n: int) -> Result<int, str> {\n    return Ok(n);\n}\n\n",
        "fn no_ok(n: int) -> Result<None, str> {\n    return Ok(None);\n}\n\n",
        "fn no_err(n: int) -> Result<float, None> {\n    return Err(None);\n}\n\n",
        "fn bare(n: int) -> Result<None, None> {\n    return Ok(None);\n}\n\n",
        "fn main() {\n    print(both(1), no_ok(2), no_err(3), bare(4));\n}\n",
    ));
    for signature in [
        "define internal { i8, i64, ptr } @ty_user_both(i64 %n.arg) nounwind",
        "define internal { i8, ptr } @ty_user_no_ok(i64 %n.arg) nounwind",
        "define internal { i8, double } @ty_user_no_err(i64 %n.arg) nounwind",
        "define internal { i8 } @ty_user_bare(i64 %n.arg) nounwind",
    ] {
        assert!(text.contains(signature), "missing `{signature}`:\n{text}");
    }
    // `Ok` keeps the zero tag of the zero-filled aggregate; `Err` sets it.
    assert!(
        text.contains("insertvalue { i8, i64, ptr } zeroinitializer, i64 %"),
        "{text}"
    );
    assert!(
        text.contains("insertvalue { i8, double } zeroinitializer, i8 1, 0"),
        "{text}"
    );
}

#[test]
fn question_mark_returns_through_ret_and_nothing_unwinds() {
    let text = ir(concat!(
        "fn add(a: str, b: str) -> Result<int, str> {\n",
        "    return Ok(int.parse(a)? + int.parse(b)?);\n}\n\n",
        "fn first(xs: list<str | None>) -> int | None {\n    return len(xs[0]?);\n}\n\n",
        "fn main() {\n    print(add(\"1\", \"2\"), first([None]));\n",
        "    print(add(\"1\", \"x\").unwrap_or(0));\n}\n",
    ));
    assert!(text.contains("prop.err"), "{text}");
    assert!(text.contains("prop.ok"), "{text}");
    assert!(text.contains("ret { i8, i64, ptr } %"), "{text}");
    assert!(
        text.contains("ret ptr null") || text.contains("ret { i8, i64 } zeroinitializer"),
        "{text}"
    );
    for forbidden in ["invoke ", "landingpad", "personality", "resume "] {
        assert!(!text.contains(forbidden), "`{forbidden}` emitted:\n{text}");
    }
    for line in text.lines().filter(|l| l.starts_with("define ")) {
        assert!(line.ends_with("nounwind {"), "{line}");
        assert!(
            line.starts_with("define internal ") || line.starts_with("define i32 @main()"),
            "{line}"
        );
    }
}

#[test]
fn parse_writes_an_entry_block_slot_and_allocates_nothing() {
    let text = ir(concat!(
        "fn main() {\n",
        "    print(int.parse(\"12\"), float.parse(\"2.5\"));\n}\n",
    ));
    assert!(
        text.contains("declare ptr @ty_int_parse(ptr, ptr) nounwind"),
        "{text}"
    );
    assert!(
        text.contains("declare ptr @ty_float_parse(ptr, ptr) nounwind"),
        "{text}"
    );
    assert!(text.contains("call ptr @ty_int_parse(ptr "), "{text}");
    assert!(text.contains("= alloca i64, align 8"), "{text}");
    assert!(text.contains("= alloca double, align 8"), "{text}");
    // The `Result` is assembled from the returned pointer and the slot.
    assert!(text.contains("icmp ne ptr %"), "{text}");
}

#[test]
fn a_list_of_results_is_scanned_exactly_when_a_payload_holds_a_pointer() {
    let scanned =
        ir("fn main() {\n    let xs: list<Result<int, str>> = [Ok(1)];\n    print(xs);\n}\n");
    assert!(scanned.contains("@ty_list_new(i64 24, i8 0,"), "{scanned}");
    let atomic =
        ir("fn main() {\n    let xs: list<Result<int, float>> = [Ok(1)];\n    print(xs);\n}\n");
    assert!(atomic.contains("@ty_list_new(i64 24, i8 1,"), "{atomic}");
}

#[test]
fn a_main_returning_a_result_exits_through_ty_main_error() {
    let text = ir(concat!(
        "fn main() -> Result<None, str> {\n",
        "    let n = int.parse(\"1\")?;\n    print(n);\n    return Ok(None);\n}\n",
    ));
    assert!(
        text.contains("define internal { i8, ptr } @ty_user_main() nounwind"),
        "{text}"
    );
    assert!(
        text.contains("declare void @ty_main_error(ptr, i64) noreturn nounwind"),
        "{text}"
    );
    assert!(text.contains("call void @ty_rt_exit(i32 0)"), "{text}");
    assert!(text.contains("call void @ty_main_error(ptr "), "{text}");
}

#[test]
fn a_main_returning_nothing_keeps_its_entry_glue() {
    let text = ir("fn main() {\n    print(1);\n}\n");
    assert!(!text.contains("ty_main_error"), "{text}");
    assert!(!text.contains("ty_int_parse"), "{text}");
}
