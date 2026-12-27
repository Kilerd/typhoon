//! What a source file imports.
//!
//! The suite links with no compiler, and so with no parser. For the layout
//! checks it is enough to split a file into words and punctuation, leaving out
//! comments and what literals hold, and to look for declarations outside of
//! all braces: `import` and `from` are reserved words, so there each of them
//! begins one or is an error.
//!
//! Files in `tests/fail/` may be wrong in these lines too. What an `import` with
//! an error in it still imports, and where the next declaration then begins, is
//! as in the parser of the compiler.

use libtest_mimic::{Failed, Trial};

use super::check;

/// The reserved words, none of which is an identifier.
#[rustfmt::skip]
const KEYWORDS: [&str; 39] = [
    "fn", "struct", "union", "enum", "impl", "trait", "let", "mut", "const", "pub", "extern",
    "if", "elif", "else", "while", "for", "in", "not", "and", "or", "return", "break", "continue",
    "pass", "True", "False", "None", "Ok", "Err", "is", "import", "from", "try", "except",
    "finally", "raise", "match", "case", "as",
];

/// What the parser takes for the start of a declaration after one with an error.
const DECLARATIONS: [&str; 12] = [
    "import", "from", "fn", "struct", "union", "enum", "impl", "trait", "const", "extern", "pub",
    "@",
];

/// The path of every `import` that the compiler follows, split at its dots.
pub(super) fn imports(source: &str) -> Vec<Vec<String>> {
    let mut parser = Parser {
        tokens: tokens(source),
        at: 0,
    };
    let mut imports = Vec::new();
    while parser.peek().is_some() {
        if parser.eat("import") {
            imports.extend(parser.import());
        } else if parser.eat("from") {
            parser.skip_from();
        } else if !parser.eat(";") {
            parser.skip_item();
        }
    }
    imports
}

/// A position among the tokens of a file.
struct Parser<'a> {
    tokens: Vec<Token<'a>>,
    at: usize,
}

impl<'a> Parser<'a> {
    /// The text of the next token.
    fn peek(&self) -> Option<&'a str> {
        self.peek_nth(0)
    }

    /// The text of the token that comes `ahead` tokens after the next one.
    fn peek_nth(&self, ahead: usize) -> Option<&'a str> {
        let token = self.tokens.get(self.at + ahead);
        token.map(|token| token.text)
    }

    /// Whether the next token is the first of its line.
    fn at_line_start(&self) -> bool {
        let next = self.tokens.get(self.at);
        next.is_some_and(|token| token.first_on_line)
    }

    /// Moves past the next token if it is `text`.
    fn eat(&mut self, text: &str) -> bool {
        let found = self.peek() == Some(text);
        self.at += usize::from(found);
        found
    }

    /// Moves past the next token if it is an identifier.
    fn name(&mut self) -> Option<&'a str> {
        let name = self.peek().filter(|text| is_name(text))?;
        self.at += 1;
        Some(name)
    }

    /// `a.b.c`, or `None` at the first token that does not belong there.
    fn path(&mut self) -> Option<Vec<String>> {
        let mut path = vec![self.name()?.to_string()];
        while self.eat(".") {
            path.push(self.name()?.to_string());
        }
        Some(path)
    }

    /// The path of an `import path [as name];`, after the `import`. An error in
    /// the path or the name makes it `None`, as the compiler does not follow
    /// such an import; but it takes `enum` and `union` for the name they were
    /// meant to be, and reports a missing `;` without giving up the import.
    fn import(&mut self) -> Option<Vec<String>> {
        let path = self.path().filter(|_| {
            !self.eat("as") || self.name().is_some() || self.eat("enum") || self.eat("union")
        });
        self.skip_statement();
        path
    }

    /// Moves past a `from path import name`, which is an error, after the
    /// `from`: up to the end of its line, wherever its `import` stands.
    fn skip_from(&mut self) {
        if self.path().is_some() && self.eat("import") {
            self.name();
        }
        while !matches!(self.peek(), None | Some(";" | "}")) && !self.at_line_start() {
            self.at += 1;
        }
        self.eat(";");
    }

    /// Moves past the rest of a statement: past its `;`, or up to a `}` or the
    /// next line, outside of all brackets.
    fn skip_statement(&mut self) {
        let mut depth = 0usize;
        while let Some(text) = self.peek() {
            if depth == 0 && (self.eat(";") || text == "}" || self.at_line_start()) {
                return;
            }
            self.at += 1;
            match text {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth = depth.saturating_sub(1),
                _ => {}
            }
        }
    }

    /// Moves past any other declaration, or into it, to where the next one may
    /// begin. That is outside of all braces: on a new line, or after the end of
    /// a declaration, which is a `}` or, if it is a constant, a `;`.
    fn skip_item(&mut self) {
        let first = self.peek();
        let constant = match (first, self.peek_nth(1)) {
            (Some("pub"), Some("import")) => {
                self.at += 1;
                return;
            }
            // The one with a `:` lacks its `const`.
            (Some("const"), _) | (Some("pub"), Some("const")) | (_, Some(":")) => true,
            _ => false,
        };
        let mut ended = first == Some("}");
        let mut depth = 0usize;
        self.at += 1;
        while let Some(text) = self.peek() {
            let may_begin = depth == 0 && (ended || self.at_line_start());
            if may_begin && DECLARATIONS.contains(&text) {
                return;
            }
            self.at += 1;
            ended = match text {
                "{" => {
                    depth += 1;
                    false
                }
                "}" => {
                    depth = depth.saturating_sub(1);
                    true
                }
                ";" => ended || constant,
                _ => false,
            };
        }
    }
}

/// Whether the text of a token is an identifier.
fn is_name(text: &str) -> bool {
    text.starts_with(|c: char| c == '_' || c.is_ascii_alphabetic()) && !KEYWORDS.contains(&text)
}

/// A token, as far as [`Parser`] tells tokens apart: a word (a name, a keyword
/// or a number), a character of punctuation, or a literal, of which `text` is
/// only the opening quote.
#[derive(Debug, Clone, Copy)]
struct Token<'a> {
    text: &'a str,
    first_on_line: bool,
}

/// The characters outside of literals and words that belong to a token.
const PUNCTUATION: &str = "+-*/%=<>|&^~.:,;@?()[]{}";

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
            // `..` and `.5` have no `.` of a path.
            '.' if matches!(scanner.peek(), Some('.' | '0'..='9')) => {
                scanner.pos += 1;
                scanner.pos
            }
            c if PUNCTUATION.contains(c) => scanner.pos,
            // The compiler reports any other character and goes on without it,
            // but for the `!` of `!=`, whose `=` does as well here.
            _ => continue,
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
        check("imports/recovery", recovery_check),
        check("imports/literals", literals_check),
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
        ("import geo as enum;\n", &["geo"]),
        ("import geo as union;\n", &["geo"]),
        ("import geo..b;\nimport c.0;\n", &["geo", "c"]),
        // Not followed.
        ("import geo.*;\n", &[]),
        ("import .geo;\n", &[]),
        ("import enum;\n", &[]),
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
    // Only the letter in front of a quote belongs to a literal.
    expect_imports("import f; const A: str = \"{\"; import b;", &["f", "b"])
}
