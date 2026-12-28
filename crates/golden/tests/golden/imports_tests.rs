//! Checks of `imports.rs`.

use std::time::{Duration, Instant};

use libtest_mimic::{Failed, Trial};

use super::check;
use super::imports::imports;

/// Registers the checks of this module.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("imports/forms", forms_check),
        check("imports/recovery", recovery_check),
        check("imports/headers", headers_check),
        check("imports/declarations", declarations_check),
        check("imports/values", values_check),
        check("imports/literals", literals_check),
        check("imports/numbers", numbers_check),
        check("imports/nesting", nesting_check),
    ]
}

/// Fails unless `source` has exactly the imports `expected`, joined with dots.
fn expect_imports(source: &str, expected: &[&str]) -> Result<(), Failed> {
    let found: Vec<String> = imports(source).iter().map(|path| path.join(".")).collect();
    if found != expected {
        return Err(Failed::from(format!(
            "expected the imports {expected:?}, found {found:?} in:\n{source}"
        )));
    }
    Ok(())
}

/// The `import`s of a file, one after the other and in any layout.
fn forms_check() -> Result<(), Failed> {
    for (source, expected) in [
        ("", &[] as &[&str]),
        ("import geo;\n", &["geo"]),
        ("import geo.shapes.Circle;", &["geo.shapes.Circle"]),
        ("import geo as g;import a.b_1;", &["geo", "a.b_1"]),
        ("\r\nimport geo;\r\nimport std.io;\r\n", &["geo", "std.io"]),
        ("import\n    geo # why\n    .shapes;\n", &["geo.shapes"]),
        // `importer` and `f` are ordinary names.
        ("import importer.f;\nfn fromage() {}\n", &["importer.f"]),
        // Too late, or with a `pub`: errors, but still followed.
        ("fn f() {} import late;", &["late"]),
        ("const N: int = 1; import late;", &["late"]),
        ("pub import geo;\n", &["geo"]),
    ] {
        expect_imports(source, expected)?;
    }
    Ok(())
}

/// Which `import`s with an error in or before them count, as in the parser of
/// the compiler.
fn recovery_check() -> Result<(), Failed> {
    for (source, expected) in [
        // Followed: a missing or misplaced `;`, more than one path, and a name
        // that `enum` or `union` was meant to be.
        (
            "import geo\nimport b\nfn main() {}\n",
            &["geo", "b"] as &[&str],
        ),
        ("import geo\n;import b;\n", &["geo", "b"]),
        ("import geo, b;import c;\n", &["geo", "c"]),
        ("import geo import b; import c;\n", &["geo", "c"]),
        ("import geo b; import c;\n", &["geo", "c"]),
        ("import geo..;import b;\n", &["geo", "b"]),
        ("import geo as enum;\n", &["geo"]),
        ("import geo as union;\n", &["geo"]),
        ("import geo..b;\nimport c.0;\n", &["geo", "c"]),
        // Not followed.
        ("import geo.*;\n", &[]),
        ("import .geo;\n", &[]),
        ("import enum;\n", &[]),
        ("import geo.union.a;\n", &[]),
        // An `enum` or `union` in a path goes with its line, and what follows
        // the `;` is the next declaration. Any other word there begins one.
        ("import\n    enum; import geo;\n", &["geo"]),
        ("import\n    union; import geo;\n", &["geo"]),
        ("import a.\n    enum\n    .b; import geo;\n", &["geo"]),
        ("import\n    enum\nimport geo;\n", &["geo"]),
        ("import enum as b; import geo;\n", &["geo"]),
        ("import\n    match; import geo;\nimport b;\n", &["b"]),
        ("import geo.match;\n", &[]),
        ("import geo as fn;\n", &[]),
        ("import 1;\n", &[]),
        ("import \"geo\";\n", &[]),
        ("import", &[]),
        ("import geo.", &[]),
        ("import geo.\nimport b;\n", &["b"]),
        ("import (\n    geo\n); import b;\n", &["b"]),
        ("fn main() {\n    import geo;\n}\n", &[]),
        // `from` takes its `import` along, on the next line too, but no more.
        ("from geo.shapes import Circle; import b;\n", &["b"]),
        ("from geo.shapes\nimport Circle;\nimport b;\n", &["b"]),
        ("from geo\nimport Circle, Square\nimport b;\n", &["b"]),
        ("from geo.\nimport b;\n", &["b"]),
        ("from geo import *; import b;\n", &["b"]),
        ("from geo import\n    Circle; import b;\n", &["b"]),
        ("from geo.shapes\n", &[]),
        ("fn main() {\n    if a {}\n    import geo;\n}\n", &[]),
        // What is no declaration goes on to the end of its line, or a `}`.
        ("x = 1; import geo;\nimport b;\n", &["b"]),
        ("x import geo;\nimport b;\n", &["b"]),
        ("} import geo;\n", &["geo"]),
    ] {
        expect_imports(source, expected)?;
    }
    Ok(())
}

/// Which `import`s count that stand in or after a declaration with an error
/// before its `{`.
fn headers_check() -> Result<(), Failed> {
    for (source, expected) in [
        // In place of the name of a parameter an `import` is left out.
        ("fn bad(\n    import geo;\n) {}\n", &[] as &[&str]),
        ("fn bad(\n    x: int,\n    import geo;\n) {}\n", &[]),
        ("fn bad(\n    from geo import x;\n) {}\n", &[]),
        ("pub fn bad<T>(\n    import geo;\n) {}\n", &[]),
        (
            "fn bad(a: int = 1,\n    import geo;\n) {}\nimport b;\n",
            &["b"],
        ),
        ("fn bad(enum: int,\n    import geo;\n) {}\n", &[]),
        // So is one in place of the name of a type parameter or of a trait.
        ("fn bad<\n    import geo;\n>() {}\n", &[]),
        ("struct Bad<T: a.B + C,\n    import geo;\n> {}\n", &[]),
        ("impl<\n    import geo;\n> Bad {}\n", &[]),
        ("@derive(\n    import geo;\n)\nstruct Bad {}\n", &[]),
        ("@derive(Eq,\n    import geo;\n)\nstruct Bad {}\n", &[]),
        ("struct Bad(\n    import geo;\n) {}\n", &[]),
        // The parser does not look for the end of a list with an error in it,
        // so an `import` on the next line is followed.
        ("fn bad(\n    import geo;\n    import b;\n) {}\n", &["b"]),
        ("fn bad(\n    x: int\n    import geo;\n) {}\n", &["geo"]),
        ("fn bad(\n    mut\n    import geo;\n) {}\n", &["geo"]),
        ("fn bad(x:\n    import geo;\n) {}\n", &["geo"]),
        ("fn bad(x: dict<str,\n    import geo;\n>) {}\n", &["geo"]),
        ("fn bad(x: int = f(1,\n    import geo;\n)) {}\n", &["geo"]),
        ("fn bad() ->\n    import geo;\n", &["geo"]),
        // `->` has no `>` that ends a list, and `==` is no `=`.
        ("fn bad<T, ->\n    import geo;\n", &[]),
        ("fn bad(x: int == 1,\n    import geo;\n) {}\n", &["geo"]),
        ("fn\n    import geo;\n", &["geo"]),
        ("struct Bad\n    import geo;\n", &["geo"]),
        ("impl a.B<int> for\n    import geo;\n{}\n", &["geo"]),
        ("enum Bad: int\n    import geo;\n", &["geo"]),
        ("extern bad\n    import geo;\n", &["geo"]),
        // The same with an error in what comes before it.
        ("fn bad(1\n    import geo;\n) {}\n", &["geo"]),
        ("fn bad(x: a<,\n    import geo;\n) {}\n", &["geo"]),
        ("fn bad(x: a<, b>,\n    import geo;\n) {}\n", &["geo"]),
        ("fn bad(x: a<b = 1,\n    import geo;\n) {}\n", &["geo"]),
        ("fn bad<1\n    T\n    import geo;\n> {}\n", &["geo"]),
        ("fn bad<T: A B,\n    import geo;\n> {}\n", &["geo"]),
        ("fn bad<T: A<B>,\n    import geo;\n>() {}\n", &["geo"]),
        ("fn bad<T: a.A + None,\n    import geo;\n>() {}\n", &["geo"]),
        ("struct Bad(1\n    import geo;\n) {}\n", &["geo"]),
    ] {
        expect_imports(source, expected)?;
    }
    Ok(())
}

/// Where the next declaration begins: right after one that is whole, but after
/// an error only on a new line or after a `}`.
fn declarations_check() -> Result<(), Failed> {
    for (source, expected) in [
        ("fn f() {}; import geo;\n", &["geo"] as &[&str]),
        ("fn f<T>(x: T) -> a.B<T> {}; import geo;\n", &["geo"]),
        ("pub const A: int = 1; import geo;\n", &["geo"]),
        ("extern 'C' {} import geo;\n", &["geo"]),
        ("fn bad(x: int import geo;\n) {}\n", &[]),
        ("fn bad() import geo;\n", &[]),
        ("impl 1 {}; import geo;\n", &[]),
        ("impl a.B for import geo;\n{}\n", &[]),
        ("x\nA: int = 1; import geo;\n", &["geo"]),
        ("x\ny z; import geo;\n", &[]),
        ("x <\n    import geo;\n", &["geo"]),
        ("x y {\n    import geo;\n}\n", &[]),
        // The first `}` has no `{`, so the next `{` hides nothing.
        ("fn bad() }\nimport geo; {\n} import b;\n", &["geo", "b"]),
        ("pub x: int = 1; import geo;\n", &[]),
        // After an attribute there is only the line to go by.
        ("@derive(Eq) import geo; import b;\n", &[]),
        ("@derive(Eq)\nimport geo;\n", &["geo"]),
        ("@derive(Eq)\npub import geo;\nimport b;\n", &["b"]),
        ("@derive(Eq) struct Bad {} import geo;\n", &["geo"]),
        ("@inline import geo;\nimport b;\n", &["b"]),
        ("@link(\"m\")\nextern c {} import geo;\n", &["geo"]),
        ("@link(\"m\", 1\n) import geo;\nimport b;\n", &["b"]),
        // This one takes everything up to a brace.
        ("@link(\"m\"\nimport geo;\nextern c {}\nimport b;\n", &["b"]),
        // A statement that is reserved has its own `;` or block.
        ("raise x; import geo;\n", &["geo"]),
        ("try {\n    import geo;\n}\nimport b;\n", &["b"]),
    ] {
        expect_imports(source, expected)?;
    }
    Ok(())
}

/// Which `import`s count that stand in or after a constant.
fn values_check() -> Result<(), Failed> {
    for (source, expected) in [
        ("A: int = 1; import geo;\n", &["geo"] as &[&str]),
        ("const A: int = 1 import geo; import b;\n", &["b"]),
        ("const A: int = 1\nimport geo;\n", &["geo"]),
        ("const A: int = 1\nx = 2; import geo;\nimport b;\n", &["b"]),
        (
            "const A: int = -a.b(1, c=[2])[0]?\n    + 1; import geo;\n",
            &["geo"],
        ),
        (
            "const A: int = a\n    (b); import geo;\nimport b;\n",
            &["b"],
        ),
        (
            "const A: int = if a { 1 }\nelse { 2; 3 }; import geo;\n",
            &["geo"],
        ),
        ("const A: int = if a {}; import geo;\n", &["geo"]),
        // The next line is no part of a value that ended.
        ("const A: int = if a { 1 }\nx; import geo;\n", &[]),
        ("const A: int = (1)\nx; import geo;\n", &[]),
        ("const A: a = {;}\nx; import geo;\n", &[]),
        (
            "const A: a.B<int, str> | None = None; import geo;\n",
            &["geo"],
        ),
        ("const A: int; import geo;\nimport b;\n", &["b"]),
        ("const A: int == 1; import geo;\nimport b;\n", &["b"]),
        ("const A: bool = 1 ==\n1; import geo;\n", &["geo"]),
        ("const import geo;\n", &["geo"]),
        // A list or a call ends at an `import`, wherever that stands.
        ("const A: a = [\n    import geo;\n];\n", &["geo"]),
        ("const A: a = [1,\n    import geo;\n];\n", &["geo"]),
        ("const A: a = f(1,\n    import geo;\n);\n", &["geo"]),
        ("const A: a = (\n    import geo;\n);\n", &["geo"]),
        // A tuple, a `dict` or a `set` leaves it out after a comma.
        ("const A: a = (1,\n    import geo;\n);\n", &[]),
        (
            "const A: a = (1,\n    import geo;\n    import b;\n);\n",
            &["b"],
        ),
        ("const A: a = {1: 2,\n    import geo\n};\n", &[]),
        ("const A: a = {\n    import geo\n};\n", &["geo"]),
        // Braces with a statement right in them are left out as a whole.
        ("const A: a = {\n    import geo;\n}; import b;\n", &["b"]),
        ("const A: a = {{1}: 2; }; import geo;\n", &["geo"]),
        ("const A: a = {\n    import geo\n", &["geo"]),
        ("const A: a = {(1; 2)\n    import geo\n};\n", &["geo"]),
        (
            "const A: a = [{\n    import geo;\n}\n    import b;\n];\n",
            &["b"],
        ),
    ] {
        expect_imports(source, expected)?;
    }
    Ok(())
}

/// No comment or literal is taken for code, and none hides the code after it.
fn literals_check() -> Result<(), Failed> {
    // These end where they say, or at the first quote of their own kind.
    for literal in [
        "\"import no; { #\"",
        "'import no; { \" #'",
        r#""\" import no; {""#,
        r#""ends in \\""#,
        r#"b"\" import no; {""#,
        r#"f"import no; }} {{ \" {{""#,
        r#"f"{x} { } {{""#,
        r#"f"{d['}']} {d['\'}"']:>{w}} {{""#,
        r#"f"{ {1: (2, [3])}[1] } import no; {{ {""#,
        r#"f"{ {(1): 2}['"'] }'{(x)}""#,
        r#"f"{x""#,
        "f'{\"' {\"}'",
        "\"é\\é\"",
        "é\u{1f600}",
    ] {
        let source = format!("import a;\nconst A: str = {literal}; import b;\n");
        expect_imports(&source, &["a", "b"])?;
    }
    // These end with their line.
    for text in [
        "# import no; {",
        "\"never closed; import no; {",
        "'never closed; import no; {\\",
        "b'never closed; import no; {",
        "f\"never closed {x; import no;",
        "f\"never closed {'x; import no;",
    ] {
        expect_imports(&format!("import a;\n{text}\nimport b;\n"), &["a", "b"])?;
    }
    // None of them is a name.
    for literal in ["\"a\"", "f\"a\"", "b'a'"] {
        expect_imports(&format!("import {literal}; import a.{literal};"), &[])?;
    }
    // Only the letter in front of a quote belongs to a literal.
    expect_imports("import f; const A: str = \"{\"; import b;", &["f", "b"])
}

/// A number is one token, whatever it looks like, and takes no `.` along that
/// belongs to what comes next.
fn numbers_check() -> Result<(), Failed> {
    for number in [
        "1", "1_000", "1.5", "0.5", "1_0.2_5", "1e3", "1E3", "1e-3", "1.5e+2", "1.5E-1_0", "0x1F",
        "0Xe", "0b10", "0B1", "0o17", "0O7", // With an error in it.
        "1.", "1.e5", ".5", ".5e-3", "1e", "1e+", "1.5e-", "12abc", "1.5f", "0x", "0b12e", "007",
    ] {
        // Two operands would end the value, and so would half of a number.
        let parameter = format!("fn bad(x: float = {number},\n    import geo;\n) {{}}\n");
        expect_imports(&parameter, &[])?;
        let constant = format!("const A: float = {number} +\n    {number}; import geo;\n");
        expect_imports(&constant, &["geo"])?;
    }
    for (source, expected) in [
        (
            "const A: int = 1.f(2.g); import geo;\n",
            &["geo"] as &[&str],
        ),
        ("const A: int = 1 ..\n2; import geo;\n", &[]),
        ("const A: int = 1..2\nx; import geo;\n", &[]),
        ("const A: int = ..\nx; import geo;\n", &[]),
        ("const A: float = 1e+\nx; import geo;\n", &[]),
        ("fn bad(x: int = 1.f(),\n    import geo;\n) {}\n", &[]),
        ("const A: float = 1.\nx; import geo;\n", &[]),
        ("fn bad(x: int = 1..2,\n    import geo;\n) {}\n", &["geo"]),
        ("fn bad(x: int = 1..f,\n    import geo;\n) {}\n", &["geo"]),
        ("const A: int = 1\n.5; import geo;\n", &[]),
        ("const A: int = 0x1.e; import geo;\n", &["geo"]),
        ("const A: int = 0xe+\n1; import geo;\n", &["geo"]),
        ("import a.5; import geo;\n", &["a", "geo"]),
    ] {
        expect_imports(source, expected)?;
    }
    Ok(())
}

/// Brackets may be nested to any depth, closed or not, and take a time that
/// only grows with the length of the file.
fn nesting_check() -> Result<(), Failed> {
    const DEPTH: usize = 100_000;
    let start = Instant::now();
    let nested = |open: &str, close: &str| open.repeat(DEPTH) + "int" + &close.repeat(DEPTH);
    let types = nested("list<", ">");
    let parameter = |ty: &str| format!("fn bad(x: {ty},\n    import geo;\n) {{}}\n");
    expect_imports_of("types", &parameter(&types), &[])?;
    expect_imports_of(
        "open types",
        &parameter(&types[..types.len() - 1]),
        &["geo"],
    )?;
    for (open, close) in [
        ("(", ")"),
        ("[", "]"),
        ("{", "}"),
        ("{1: ", "}"),
        ("f(", ")"),
    ] {
        let value = nested(open, close);
        let source = format!("const A: a = {value}; import geo;\n");
        expect_imports_of(open, &source, &["geo"])?;
        let source = format!("const A: a = {}\nimport geo\n", open.repeat(DEPTH));
        expect_imports_of(open, &source, &["geo"])?;
    }
    // With statements, which make blocks of them: all open, all closed, and
    // with an error in each one after the end of the one within.
    let open = format!("const A: a = {}", "{;".repeat(DEPTH));
    expect_imports_of("open blocks", &format!("{open}\nimport geo;\n"), &[])?;
    let closed = format!("{open}{}; import geo;\n", "}".repeat(DEPTH));
    expect_imports_of("blocks", &closed, &["geo"])?;
    let braces = "{".repeat(DEPTH) + &"; }".repeat(DEPTH);
    let source = format!("const A: a = {braces}; import geo;\n");
    expect_imports_of("blocks with late errors", &source, &["geo"])?;

    // A few milliseconds each. One that reads the rest of the file again for
    // every bracket would take minutes.
    let time = start.elapsed();
    if time > Duration::from_secs(20) {
        return Err(Failed::from(format!("that took {time:?}")));
    }
    Ok(())
}

/// Like [`expect_imports`], for a source that is too long for the message.
fn expect_imports_of(what: &str, source: &str, expected: &[&str]) -> Result<(), Failed> {
    expect_imports(source, expected)
        .map_err(|_| Failed::from(format!("the imports next to nested `{what}` are wrong")))
}
