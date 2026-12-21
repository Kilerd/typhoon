//! The wasm lowering of `Result<T, E>` (RFC-0004 §4.7): flattened values,
//! `?` through `return`, no exception-handling instructions, the `.parse`
//! scratch cell `_start` allocates only for a program that parses, and the
//! `_start` tail of a `main` returning `Result<None, E>`.

use typhoon_codegen_wasm::compile_to_wasm;

/// Compiles `src` to WAT, panicking with the rendered diagnostics on failure.
#[track_caller]
fn wat(src: &str) -> String {
    let module =
        compile_to_wasm("main.ty", src).unwrap_or_else(|errors| panic!("{}", errors.join("\n")));
    wasmprinter::print_bytes(&module).expect("the module prints")
}

/// The body of the function named `name` in `text`.
fn func<'t>(text: &'t str, name: &str) -> &'t str {
    let start = text
        .find(&format!("(func ${name} "))
        .unwrap_or_else(|| panic!("no function {name}:\n{text}"));
    let body = &text[start..];
    let end = body[1..].find("\n  (func ").map_or(body.len(), |at| at + 1);
    &body[..end]
}

#[test]
fn a_result_is_a_tag_then_the_flattened_payloads() {
    let text = wat(concat!(
        "fn both(n: int) -> Result<int, str> {\n    return Ok(n);\n}\n\n",
        "fn no_ok(n: int) -> Result<None, float> {\n    return Err(1.5);\n}\n\n",
        "fn main() {\n    print(both(1), no_ok(2));\n}\n",
    ));
    assert!(
        func(&text, "ty_user_both").contains("(result i32 i64 i32)"),
        "{text}"
    );
    assert!(
        func(&text, "ty_user_no_ok").contains("(result i32 f64)"),
        "{text}"
    );
}

#[test]
fn question_mark_returns_and_nothing_throws() {
    let text = wat(concat!(
        "fn add(a: str, b: str) -> Result<int, str> {\n",
        "    return Ok(int.parse(a)? + int.parse(b)?);\n}\n\n",
        "fn lengths(words: list<str | None>) -> list<int> | None {\n",
        "    return [len(w?) for w in words];\n}\n\n",
        "fn main() {\n    print(add(\"1\", \"2\"), lengths([None]));\n}\n",
    ));
    let add = func(&text, "ty_user_add");
    assert_eq!(add.matches("return").count(), 3, "{add}");
    assert!(func(&text, "ty_user_lengths").contains("return"), "{text}");
    for forbidden in ["try", "catch", "throw", "rethrow", "delegate"] {
        assert!(
            !text.split_whitespace().any(|word| word == forbidden),
            "`{forbidden}` emitted:\n{text}"
        );
    }
}

#[test]
fn the_parse_cell_exists_only_when_the_program_parses() {
    // One global per literal, each with its data segment; the cell is the
    // one global without a segment, after every literal's.
    let count = |text: &str, item: &str| {
        text.lines()
            .filter(|l| l.trim_start().starts_with(item))
            .count()
    };
    let plain = wat("fn main() {\n    print(\"a\", \"1\");\n}\n");
    assert_eq!(
        count(&plain, "(global "),
        count(&plain, "(data "),
        "{plain}"
    );
    assert!(!plain.contains("ty_int_parse"), "{plain}");

    let parsing = wat("fn main() {\n    print(int.parse(\"1\"), float.parse(\"2\"));\n}\n");
    let globals = count(&parsing, "(global ");
    assert_eq!(globals, count(&parsing, "(data ") + 1, "{parsing}");
    let start = func(&parsing, "_start");
    assert!(start.contains("call $ty_alloc_atomic"), "{start}");
    assert!(
        start.contains(&format!("global.set {}", globals - 1)),
        "{start}"
    );
    let main = func(&parsing, "ty_user_main");
    assert!(main.contains("call $ty_int_parse"), "{main}");
    assert!(main.contains("call $ty_float_parse"), "{main}");
    assert!(
        main.contains(&format!("global.get {}", globals - 1)),
        "{main}"
    );
}

#[test]
fn a_main_returning_a_result_exits_through_ty_main_error() {
    let text = wat(concat!(
        "fn main() -> Result<None, str> {\n",
        "    let n = int.parse(\"1\")?;\n    print(n);\n    return Ok(None);\n}\n",
    ));
    let start = func(&text, "_start");
    assert!(start.contains("call $ty_user_main"), "{start}");
    assert!(start.contains("call $ty_rt_exit"), "{start}");
    assert!(start.contains("call $ty_main_error"), "{start}");
    let init = start
        .find("call $ty_rt_init")
        .expect("`_start` starts the runtime");
    let main = start
        .find("call $ty_user_main")
        .expect("`_start` runs `main`");
    assert!(init < main, "{start}");
}
