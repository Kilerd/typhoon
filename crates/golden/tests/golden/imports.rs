//! What a source file imports.
//!
//! The suite links with no compiler, and so with no parser. This is as much of
//! one as the layout checks take: it goes from declaration to declaration and
//! leaves out what is in blocks. Outside of those `import` and `from` are
//! reserved words that begin a declaration of their own, or are an error.
//!
//! Files in `tests/fail/` may be wrong in these lines too. What an `import` with
//! an error in it still imports, and where the next declaration begins after an
//! error in another one, is as in the parser of the compiler. Two places are too
//! involved for that: brackets that do not match within a block, and an error in
//! an `if` that is the value of a constant.

use super::tokens::{Cursor, KEYWORDS, PUNCTUATION, is_name};

/// What the parser takes for the start of a declaration after one with an error.
const DECLARATIONS: [&str; 13] = [
    "import", "from", "fn", "struct", "union", "enum", "impl", "trait", "const", "extern", "pub",
    "let", "@",
];

/// The reserved words that go on with an expression, before its next operand.
const OPERATORS: [&str; 9] = ["if", "elif", "for", "in", "not", "and", "or", "is", "match"];

/// The reserved words that are operands, as is an `enum` or `union` in place of
/// a name. Any other one ends an expression.
const OPERANDS: [&str; 7] = ["True", "False", "None", "Ok", "Err", "enum", "union"];

/// The path of every `import` that the compiler follows, split at its dots.
pub(super) fn imports(source: &str) -> Vec<Vec<String>> {
    let mut parser = Cursor::new(source);
    let mut imports = Vec::new();
    while let Some(text) = parser.peek() {
        if parser.eat("import") {
            imports.extend(parser.import());
        } else if parser.eat("from") {
            parser.skip_from();
        } else if text == ";" || (text == "pub" && parser.peek_nth(1) == Some("import")) {
            parser.at += 1;
        } else {
            parser.skip_item();
        }
    }
    imports
}

impl Cursor<'_> {
    /// Moves past the name that has to come next, for which the parser also
    /// takes an `enum` or `union`, after reporting it.
    fn expect_name(&mut self) -> bool {
        self.eat_name() || self.eat("enum") || self.eat("union")
    }

    /// The path of an `import path [as name];`, after the `import`. An error in
    /// the path, or no name after the `as`, makes it `None`, as the compiler
    /// does not follow such an import. It does follow one without its `;`.
    fn import(&mut self) -> Option<Vec<String>> {
        let start = self.at;
        while self.expect_name() && self.eat(".") {}
        // Names and the dots between them.
        let path: Vec<&str> = self.tokens[start..self.at]
            .iter()
            .map(|token| token.text)
            .collect();
        let valid = path.len() % 2 == 1 && path.iter().step_by(2).all(|name| is_name(name));
        let followed = valid && (!self.eat("as") || self.expect_name());
        self.skip_statement();
        followed.then(|| {
            path.iter()
                .step_by(2)
                .map(|name| name.to_string())
                .collect()
        })
    }

    /// Moves past a `from path import name`, which is an error, after the
    /// `from`: up to the end of its line, wherever its `import` stands.
    fn skip_from(&mut self) {
        let mut path = self.eat_name();
        while path && self.eat(".") {
            path = self.eat_name();
        }
        if path && self.eat("import") {
            self.eat_name();
        }
        while !self.at_any(&[";", "}"]) && !self.at_line_start() {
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

    /// Moves past any other declaration. After an error in what comes before
    /// its `{`, that is up to where the parser goes on.
    fn skip_item(&mut self) {
        loop {
            match (self.peek(), self.peek_nth(1)) {
                (Some("@"), _) => self.skip_attribute(),
                (Some("pub"), Some(next)) if next == "@" || is_item(next) => self.at += 1,
                _ => break,
            }
        }
        let Some(first) = self.peek() else { return };
        if self.eat("const") || (is_name(first) && self.peek_nth(1) == Some(":")) {
            return self.skip_constant();
        }
        // An attribute goes with neither of them, which leaves them as they are.
        if !matches!(first, "import" | "from") {
            self.at += 1;
        }
        if matches!(first, "try" | "except" | "finally" | "raise") {
            self.skip_statement();
            if self.eat("{") {
                self.skip_block();
            }
            return;
        }
        let named = match first {
            "fn" | "struct" | "union" | "enum" | "trait" => self.expect_name(),
            "extern" => self.eat("\"") || self.eat("'") || self.expect_name(),
            "impl" => true,
            _ => false,
        };
        if named && self.skip_header(first) && self.eat("{") {
            self.skip_block();
        } else {
            self.skip_to_declaration();
        }
    }

    /// Moves past what is between the name of the declaration that begins with
    /// `first` and its `{`. Returns whether the parser looks for a `{` then.
    fn skip_header(&mut self, first: &str) -> bool {
        if first != "extern" {
            self.skip_type_params();
        }
        match first {
            "fn" => {
                if self.eat("(") {
                    self.skip_params();
                }
                if self.peek() == Some("-") && self.peek_nth(1) == Some(">") {
                    self.at += 2;
                    self.skip_type();
                }
            }
            "struct" if self.eat("(") => self.skip_names(),
            "enum" if self.eat(":") => {
                self.skip_type();
            }
            "impl" => return self.skip_type() && (!self.eat("for") || self.skip_type()),
            _ => {}
        }
        true
    }

    /// Moves past the rest of a block, after its `{`.
    fn skip_block(&mut self) {
        let mut depth = 1usize;
        while depth > 0 && self.peek().is_some() {
            depth += usize::from(self.peek() == Some("{"));
            depth -= usize::from(self.peek() == Some("}"));
            self.at += 1;
        }
    }

    /// Moves to what may be the next declaration: outside of all braces, but not
    /// of other brackets, on a new line or after a `}`.
    fn skip_to_declaration(&mut self) {
        let mut depth = 0i32;
        while let Some(text) = self.peek() {
            let after_block = self.at > 0 && self.tokens[self.at - 1].text == "}";
            let constant = is_name(text) && self.peek_nth(1) == Some(":");
            if depth <= 0
                && (after_block || self.at_line_start())
                && (constant || DECLARATIONS.contains(&text))
            {
                return;
            }
            self.at += 1;
            depth += i32::from(text == "{") - i32::from(text == "}");
        }
    }

    /// Moves past an attribute, `@derive(Eq)`, `@link("m")` or an unknown one,
    /// and an error in the rest of its line.
    fn skip_attribute(&mut self) {
        self.at += 1;
        if self.peek_nth(1) == Some("(") && self.eat("derive") {
            self.at += 1;
            self.skip_names();
        } else if self.peek_nth(1) == Some("(") && self.eat("link") {
            self.at += 1;
            if self.peek() != Some(")") {
                // The string, or whatever stands in its place.
                self.at += 1;
            }
            if self.eat(",") {
                self.skip_to(&[")", "{", "}"]);
            }
            if !self.eat(")") {
                self.skip_to(&["{", "}"]);
            }
        }
        if !self.at_any(&["@", "struct", "union", "enum", "pub"]) {
            self.skip_statement();
        }
    }

    /// Moves past the names of `(Eq, Repr)`, after its `(`.
    fn skip_names(&mut self) {
        while !self.at_any(&[")", "{", "}"]) {
            if !self.expect_name() {
                self.at += 1;
            }
            if !self.eat(",") {
                break;
            }
        }
        self.eat(")");
    }

    /// Moves past a constant, from its name.
    fn skip_constant(&mut self) {
        if !self.expect_name() {
            return;
        }
        self.eat(":");
        self.skip_type();
        if self.eat("=") {
            self.skip_expression();
            self.skip_statement();
        } else {
            self.skip_to_declaration();
        }
    }

    /// Moves past the `<T, U: A + B>` of a declaration, if it has one. The
    /// parser leaves out what stands in place of a name.
    fn skip_type_params(&mut self) {
        let mut more = self.eat("<");
        while more && !self.eat(">") && !self.at_any(&["{", "}", "("]) {
            if !self.expect_name() {
                self.at += 1;
                continue;
            }
            if self.eat(":") {
                while self.skip_type() && self.eat("+") {}
            }
            more = self.eat(",");
            if !more {
                self.eat(">");
            }
        }
    }

    /// Moves past the parameters of a function, after their `(`. The parser
    /// leaves out what stands in place of a name, be it an `import`; after any
    /// other error it gives up the list where it is.
    fn skip_params(&mut self) {
        while !self.at_any(&[")", "{", "}"]) {
            let mutable = self.eat("mut");
            if self.expect_name() {
                if self.eat(":") {
                    self.skip_type();
                }
                if self.eat("=") {
                    self.skip_expression();
                }
            } else if !mutable {
                self.at += 1;
            }
            if !self.eat(",") {
                break;
            }
        }
        self.eat(")");
    }

    /// Moves past a type, or stays at one that has an error in it.
    fn skip_type(&mut self) -> bool {
        let start = self.at;
        let mut valid = self.skip_type_member();
        while valid && self.eat("|") {
            valid = self.skip_type_member();
        }
        if !valid {
            self.at = start;
        }
        valid
    }

    /// Moves past a type without a `|`: `None`, `a.B` or `dict<str, int>`.
    fn skip_type_member(&mut self) -> bool {
        if self.eat("None") {
            return true;
        }
        if !self.eat_name() {
            return false;
        }
        while self.peek() == Some(".") && self.peek_nth(1).is_some_and(is_name) {
            self.at += 2;
        }
        let mut more = self.eat("<");
        while more {
            if !self.skip_type() {
                return false;
            }
            more = self.eat(",");
            if self.eat(">") {
                return true;
            }
            if !more {
                return false;
            }
        }
        true
    }

    /// Moves past an expression, up to what cannot go on with it. That may be
    /// within brackets: the parser does not look for their end then.
    fn skip_expression(&mut self) {
        let mut open = Vec::new();
        let mut operand = false;
        loop {
            if let Some(is_operand) = self.skip_expression_token(operand, &mut open) {
                operand = is_operand;
                continue;
            }
            // But braces with a statement in them were no literal, and the
            // parser leaves out all of them.
            let block = loop {
                match open.pop() {
                    None => return,
                    Some(bracket) if bracket.end == "}" && self.holds_statement(bracket.at) => {
                        break bracket.at;
                    }
                    Some(_) => {}
                }
            };
            self.at = block + 1;
            self.skip_block();
            operand = true;
        }
    }

    /// Moves past the next token of an expression with the brackets `open`, which
    /// comes after an `operand` or an operator. Returns whether it is an operand
    /// or the end of one, or `None` if the expression cannot go on with it.
    fn skip_expression_token(&mut self, operand: bool, open: &mut Vec<Bracket>) -> Option<bool> {
        let text = self.peek()?;
        let is_operand = match text {
            "{" if operand => {
                self.at += 1;
                self.skip_block();
                return Some(true);
            }
            "(" | "[" | "{" if !operand || !self.at_line_start() => {
                let end = match text {
                    "(" => ")",
                    "[" => "]",
                    _ => "}",
                };
                open.push(Bracket {
                    at: self.at,
                    end,
                    lenient: !operand && text != "[",
                });
                false
            }
            ")" | "]" | "}" if open.last().is_some_and(|bracket| bracket.end == text) => {
                open.pop();
                true
            }
            "," if !open.is_empty() => {
                let lenient = open.last().is_some_and(|bracket| bracket.lenient);
                let left_out = lenient && self.peek_nth(1).is_some_and(ends_expression);
                self.at += usize::from(left_out);
                left_out
            }
            "?" if operand => true,
            // A `{` comes next, and is that of a block.
            "else" => true,
            "@" | "const" if !operand => false,
            "@" | "const" | "(" | "[" | ")" | "]" | "}" | "," | ";" => return None,
            _ if OPERATORS.contains(&text) || PUNCTUATION.contains(text) => false,
            _ if operand || ends_expression(text) => return None,
            _ => true,
        };
        self.at += 1;
        Some(is_operand)
    }

    /// Whether the braces from the token `open` on have a statement right in
    /// them, by its `;` or by its first word.
    fn holds_statement(&self, open: usize) -> bool {
        let (mut braces, mut others) = (0usize, 0usize);
        for token in &self.tokens[open..] {
            match token.text {
                "{" => braces += 1,
                "}" if braces == 1 => return false,
                "}" => braces -= 1,
                "(" | "[" => others += 1,
                ")" | "]" => others = others.saturating_sub(1),
                ";" | "let" | "return" | "break" | "continue" | "while" | "match"
                    if braces == 1 && others == 0 =>
                {
                    return true;
                }
                _ => {}
            }
        }
        false
    }
}

/// An open bracket of an expression.
struct Bracket {
    /// The index of its token.
    at: usize,
    /// The bracket that closes it.
    end: &'static str,
    /// Whether the parser leaves out a token that is no operand after a `,`: in
    /// a tuple, `dict` or `set`, but not in a list or a call.
    lenient: bool,
}

/// Whether `text` begins a declaration that may have a `pub`.
fn is_item(text: &str) -> bool {
    DECLARATIONS.contains(&text) && !matches!(text, "import" | "from" | "pub" | "let" | "@")
}

/// Whether `text` is a reserved word that no expression has.
fn ends_expression(text: &str) -> bool {
    KEYWORDS.contains(&text)
        && !OPERATORS.contains(&text)
        && !OPERANDS.contains(&text)
        && !matches!(text, "else" | "const")
}
