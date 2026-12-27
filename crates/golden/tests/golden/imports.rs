//! What a source file imports, and whether it declares C functions.
//!
//! The suite links with no compiler, and so with no parser. For the layout
//! checks it is enough to split a file into words and punctuation, leaving out
//! comments and what literals hold, and to look at what stands outside of all
//! brackets: `import` and `extern` are reserved words, so there each of them
//! begins a declaration or is an error.

use libtest_mimic::{Failed, Trial};

use super::check;

/// The declarations of one source file that the layout checks look at.
#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct Outline {
    /// The path of every well-formed `import`, split at its dots.
    pub(super) imports: Vec<Vec<String>>,
    /// Whether the file has an `extern` block.
    pub(super) declares_extern: bool,
}

/// The reserved words, which no segment of an import path can be.
#[rustfmt::skip]
const KEYWORDS: [&str; 39] = [
    "fn", "struct", "union", "enum", "impl", "trait", "let", "mut", "const", "pub", "extern",
    "if", "elif", "else", "while", "for", "in", "not", "and", "or", "return", "break", "continue",
    "pass", "True", "False", "None", "Ok", "Err", "is", "import", "from", "try", "except",
    "finally", "raise", "match", "case", "as",
];

/// Reads the [`Outline`] of `source`.
pub(super) fn outline(source: &str) -> Outline {
    let tokens = tokens(source);
    let mut outline = Outline::default();
    let mut depth = 0usize;
    for (at, token) in tokens.iter().enumerate() {
        // `from a import b` is an error, not an import of `b`.
        let begins = token.first_on_line
            || at
                .checked_sub(1)
                .is_some_and(|last| matches!(tokens[last].text, ";" | "}" | "pub"));
        match token.text {
            "{" | "(" | "[" => depth += 1,
            "}" | ")" | "]" => depth = depth.saturating_sub(1),
            "extern" if depth == 0 => outline.declares_extern = true,
            "import" if depth == 0 && begins => {
                outline.imports.extend(import_path(&tokens[at + 1..]));
            }
            _ => {}
        }
    }
    outline
}

/// The path an `import` in front of `tokens` names: `a.b.c`, perhaps followed
/// by `as name`. `None` when it is malformed, as in `import geo.*`: the
/// compiler reports such an import and does not follow it.
fn import_path(tokens: &[Token<'_>]) -> Option<Vec<String>> {
    let mut texts = tokens.iter().map(|token| token.text);
    let mut path = Vec::new();
    loop {
        path.push(texts.next().filter(|text| is_name(text))?.to_string());
        match texts.next() {
            Some(".") => {}
            Some("as") => return texts.next().filter(|text| is_name(text)).map(|_| path),
            _ => return Some(path),
        }
    }
}

/// Whether the text of a token is an identifier.
fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic()) && !KEYWORDS.contains(&text)
}

/// A token, as far as [`outline`] tells tokens apart: a word (a name, a keyword
/// or a number), a single other character, or a literal, of which `text` is
/// only the opening quote.
#[derive(Debug, Clone, Copy)]
struct Token<'a> {
    text: &'a str,
    first_on_line: bool,
}

/// Splits `source` into tokens, leaving out blanks and comments.
fn tokens(source: &str) -> Vec<Token<'_>> {
    let mut scanner = Scanner { source, pos: 0 };
    let mut tokens = Vec::new();
    let mut first_on_line = true;
    while let Some(c) = scanner.peek() {
        let start = scanner.pos;
        scanner.pos += c.len_utf8();
        let end = match c {
            '\n' => {
                first_on_line = true;
                continue;
            }
            ' ' | '\t' | '\r' => continue,
            '#' => {
                while scanner.bump().is_some() {}
                continue;
            }
            '"' | '\'' => {
                scanner.skip_string(c);
                start + 1
            }
            'f' | 'b' if matches!(scanner.peek(), Some('"' | '\'')) => {
                let quote = scanner.bump().unwrap_or_default();
                if c == 'f' {
                    scanner.skip_format_string(quote);
                } else {
                    scanner.skip_string(quote);
                }
                // `f` or `b` alone would be a name.
                start + 2
            }
            c if is_word(c) => {
                while scanner.peek().is_some_and(is_word) {
                    scanner.pos += 1;
                }
                scanner.pos
            }
            _ => scanner.pos,
        };
        tokens.push(Token {
            text: &source[start..end],
            first_on_line: std::mem::take(&mut first_on_line),
        });
    }
    tokens
}

fn is_word(c: char) -> bool {
    c == '_' || c.is_ascii_alphanumeric()
}

/// A position in a source text.
struct Scanner<'a> {
    source: &'a str,
    pos: usize,
}

impl Scanner<'_> {
    fn peek(&self) -> Option<char> {
        self.source[self.pos..].chars().next()
    }

    /// Moves past the next character of this line and returns it; `None` at the
    /// end of the line, which also ends every comment and literal.
    fn bump(&mut self) -> Option<char> {
        let c = self.peek().filter(|&c| c != '\n')?;
        self.pos += c.len_utf8();
        Some(c)
    }

    /// Moves past the rest of a string after its opening `quote`.
    fn skip_string(&mut self, quote: char) {
        while let Some(c) = self.bump() {
            if c == quote {
                return;
            }
            if c == '\\' {
                self.bump();
            }
        }
    }

    /// Moves past the rest of an f-string after its opening `quote`.
    fn skip_format_string(&mut self, quote: char) {
        while let Some(c) = self.bump() {
            if c == quote {
                return;
            }
            match c {
                '\\' => {
                    self.bump();
                }
                '{' if self.peek() == Some('{') => self.pos += 1,
                '{' if !self.skip_hole(quote) => return,
                _ => {}
            }
        }
    }

    /// Moves past the rest of an f-string hole after its `{`. A string of the
    /// other kind of quote may stand in it, and hold `quote` or a bracket.
    /// Returns `false` when the hole is not closed: at the end of the line, or
    /// at a `quote`, which ends the f-string as well.
    fn skip_hole(&mut self, quote: char) -> bool {
        let mut depth = 0usize;
        while let Some(c) = self.bump() {
            match c {
                _ if c == quote => return false,
                '"' | '\'' => self.skip_string(c),
                '(' | '[' | '{' => depth += 1,
                '}' if depth == 0 => return true,
                ')' | ']' | '}' => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
        false
    }
}

/// Registers the checks of this module.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        check("imports/forms", forms_check),
        check("imports/literals", literals_check),
        check("imports/extern", extern_check),
    ]
}

/// Fails unless `source` has exactly the imports `expected`, joined with dots.
fn expect_imports(source: &str, expected: &[&str]) -> Result<(), Failed> {
    let outline = outline(source);
    let found: Vec<String> = outline.imports.iter().map(|path| path.join(".")).collect();
    if found != expected {
        return Err(Failed::from(format!(
            "expected the imports {expected:?}, found {found:?} in:\n{source}"
        )));
    }
    Ok(())
}

/// Which `import`s count: those outside of all brackets with a path the
/// compiler follows.
fn forms_check() -> Result<(), Failed> {
    for (source, expected) in [
        ("", &[] as &[&str]),
        ("import geo;\n", &["geo"]),
        ("import geo.shapes.Circle;", &["geo.shapes.Circle"]),
        ("import geo as g;import a.b_1;", &["geo", "a.b_1"]),
        ("\r\nimport geo;\r\nimport std.io;\r\n", &["geo", "std.io"]),
        ("import geo\nimport b\nfn main() {}\n", &["geo", "b"]),
        ("import\n    geo # why\n    .shapes;\n", &["geo.shapes"]),
        ("fn f() {} import late;", &["late"]),
        ("pub import geo;\n", &["geo"]),
        // `importer` and `f` are ordinary names.
        ("import importer.f;\n", &["importer.f"]),
        // Errors, which the compiler reports and does not follow.
        ("import geo.*;\n", &[]),
        ("import .geo;\n", &[]),
        ("import enum;\n", &[]),
        ("import geo.match;\n", &[]),
        ("import geo as fn;\n", &[]),
        ("import 1;\n", &[]),
        ("import \"geo\";\n", &[]),
        ("import", &[]),
        ("import geo.", &[]),
        ("from geo.shapes import Circle;\n", &[]),
        ("fn main() {\n    import geo;\n}\n", &[]),
        ("const A: list<int> = [\n    import geo;\n", &[]),
        // A stray closing bracket does not hide what follows.
        (")\nimport geo;\n", &["geo"]),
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
        expect_imports(&format!("import a;\n{literal}; import b;\n"), &["a", "b"])?;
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
    // Only the letter in front of a quote belongs to a literal.
    expect_imports("import f; \"{\"; import b;", &["f", "b"])
}

/// `extern` is found outside of brackets, comments and literals.
fn extern_check() -> Result<(), Failed> {
    for (source, expected) in [
        ("extern libc {\n    fn abs(n: c_int) -> c_int;\n}\n", true),
        ("@link(\"-lm\")\npub extern m {}\n", true),
        ("fn main() {}\n", false),
        (
            "# extern libc {}\nfn main() { print(\"extern\"); }\n",
            false,
        ),
        ("fn external() { let extern_c = 1; }\n", false),
    ] {
        if outline(source).declares_extern != expected {
            return Err(Failed::from(format!(
                "expected declares_extern to be {expected} in:\n{source}"
            )));
        }
    }
    Ok(())
}
