//! Tokens produced by the lexer.

use std::fmt;

use typhoon_diag::Span;

/// A lexed token: its kind, the source range it covers, and whether it
/// starts a line.
#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    /// What kind of token this is.
    pub kind: TokenKind,
    /// The source range of the token. [`TokenKind::Eof`] has an empty span.
    pub span: Span,
    /// Whether at least one line break separates this token from the
    /// previous one, or it is the first token of the input (RFC-0015 §4.2
    /// #2). Blank lines and comments in between do not matter: the mark is
    /// set whenever the two tokens are on different lines. Only a few
    /// layout rules of the parser read it (RFC-0015 §4.4).
    pub line_start: bool,
}

impl Token {
    /// Creates a token that does not start a line.
    pub fn new(kind: TokenKind, span: Span) -> Token {
        Token {
            kind,
            span,
            line_start: false,
        }
    }

    /// The same token, with its [`Token::line_start`] mark set to `line_start`.
    pub fn with_line_start(mut self, line_start: bool) -> Token {
        self.line_start = line_start;
        self
    }

    /// A human readable description of the token, for `expected ..., found ...`
    /// diagnostics. See [`TokenKind::describe`].
    pub fn describe(&self) -> String {
        self.kind.describe()
    }
}

/// One part of an f-string as the lexer sees it.
///
/// The lexer does not parse the interpolated expressions; it hands the parser
/// the raw source text together with the span it came from, so the parser can
/// re-lex it and still produce spans that point at the original file.
#[derive(Debug, Clone, PartialEq)]
pub enum RawFStringPart {
    /// Literal text; escape sequences and `{{` / `}}` are already decoded.
    Literal {
        /// The decoded text.
        value: String,
        /// Span of the text inside the literal (including the `{{` if any).
        span: Span,
    },
    /// A `{expr}` or `{expr:spec}` hole.
    Expr {
        /// The raw source text of the expression, exactly as written.
        text: String,
        /// Span of `text` in the file; `text` is the source slice of this span.
        span: Span,
        /// The raw format spec after the `:`, if present.
        spec: Option<String>,
        /// Span of the format spec text.
        spec_span: Option<Span>,
        /// Span of the whole hole, from `{` to `}` inclusive.
        full_span: Span,
    },
}

/// Every token kind of the typhoon language.
///
/// All keywords listed in DESIGN.md are reserved from day one, even those whose
/// features arrive in a later milestone (`import`, `try`, `match`, ...), so that
/// programs do not silently use them as identifiers today.
#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    /// An identifier.
    Ident(String),

    // ---- keywords ----
    /// `fn`
    Fn,
    /// `struct` (RFC-0001)
    Struct,
    /// `union` (RFC-0018)
    Union,
    /// `enum` (RFC-0008, RFC-0018)
    Enum,
    /// `impl` (RFC-0001)
    Impl,
    /// `trait` (M3, DESIGN 3.11)
    Trait,
    /// `let` (RFC-0003)
    Let,
    /// `mut` (RFC-0003)
    Mut,
    /// `const` (RFC-0003)
    Const,
    /// `pub` (RFC-0005)
    Pub,
    /// `extern` (RFC-0007)
    Extern,
    /// `if`
    If,
    /// `elif` (retired reserved keyword; rejected by the parser in favour of `else if`)
    Elif,
    /// `else`
    Else,
    /// `while`
    While,
    /// `for`
    For,
    /// `in`
    In,
    /// `not`
    Not,
    /// `and`
    And,
    /// `or`
    Or,
    /// `return`
    Return,
    /// `break`
    Break,
    /// `continue`
    Continue,
    /// `pass` (retired reserved keyword; rejected by the parser in favour of `{}`)
    Pass,
    /// `True`
    True,
    /// `False`
    False,
    /// `None`
    None,
    /// `Ok`, the success constructor and variant of `Result` (RFC-0004)
    Ok,
    /// `Err`, the failure constructor and variant of `Result` (RFC-0004)
    Err,
    /// `is`
    Is,
    /// `import` (RFC-0005)
    Import,
    /// `from` (reserved; `from ... import` gets a migration diagnostic, RFC-0005)
    From,
    /// `try` (reserved, M4)
    Try,
    /// `except` (reserved, M4)
    Except,
    /// `finally` (reserved, M4)
    Finally,
    /// `raise` (reserved, M4)
    Raise,
    /// `match` (RFC-0008)
    Match,
    /// `case` (reserved; the parser explains that `match` arms do not use it,
    /// RFC-0008)
    Case,
    /// `as` (RFC-0005: `import path as name`)
    As,

    // ---- literals ----
    /// An integer literal, already decoded (`0x`, `0b`, `0o` and `_` handled).
    Int(i64),
    /// The literal `9223372036854775808` (in any base) right after a `-`
    /// that follows a `}`. Its magnitude only fits an `int` as `i64::MIN`, and
    /// after `}` only the parser can tell whether the `-` is a sign, which
    /// folds the two into `i64::MIN`, or binary, which leaves the literal out
    /// of range (RFC-0015 §4.2 #5). Everywhere else the lexer decides.
    IntMinMagnitude,
    /// A float literal.
    Float(f64),
    /// A string literal with escapes decoded.
    Str(String),
    /// A bytes literal (`b"..."` / `b'...'`) with escapes decoded (RFC-0009 §4.2).
    Bytes(Vec<u8>),
    /// An f-string literal, split into literal and expression parts.
    FString(Vec<RawFStringPart>),

    // ---- operators and punctuation ----
    /// `+`
    Plus,
    /// `-`
    Minus,
    /// `*`
    Star,
    /// `/`
    Slash,
    /// `//`
    SlashSlash,
    /// `%`
    Percent,
    /// `**`
    StarStar,
    /// `==`
    EqEq,
    /// `!=`
    BangEq,
    /// `<`
    Lt,
    /// `<=`
    LtEq,
    /// `>`
    Gt,
    /// `>=`
    GtEq,
    /// `=`
    Eq,
    /// `:`
    Colon,
    /// `,`
    Comma,
    /// `.`
    Dot,
    /// `..`, the rest of a named-variant pattern (RFC-0008)
    DotDot,
    /// `(`
    LParen,
    /// `)`
    RParen,
    /// `[`
    LBracket,
    /// `]`
    RBracket,
    /// `{`
    LBrace,
    /// `}`
    RBrace,
    /// `->`
    Arrow,
    /// `=>`, between a `match` pattern and its body (RFC-0008)
    FatArrow,
    /// `|`
    Pipe,
    /// `&`
    Amp,
    /// `^`
    Caret,
    /// `~`
    Tilde,
    /// `<<`
    LtLt,
    /// `>>`
    GtGt,
    /// `+=`
    PlusEq,
    /// `-=`
    MinusEq,
    /// `*=`
    StarEq,
    /// `/=`
    SlashEq,
    /// `//=`
    SlashSlashEq,
    /// `%=`
    PercentEq,
    /// `**=`
    StarStarEq,
    /// `&=`
    AmpEq,
    /// `|=`
    PipeEq,
    /// `^=`
    CaretEq,
    /// `<<=`
    LtLtEq,
    /// `>>=`
    GtGtEq,
    /// `;`, which ends a statement (RFC-0015 §4.3)
    Semi,
    /// `@`, which introduces an attribute such as `@derive(Eq)` (RFC-0001)
    At,
    /// `?`, the postfix propagation operator (RFC-0004)
    Question,

    // ---- layout ----
    /// End of input.
    Eof,
}

impl TokenKind {
    /// Maps an identifier spelling to its keyword token, if it is one.
    pub fn keyword(text: &str) -> Option<TokenKind> {
        let kind = match text {
            "fn" => TokenKind::Fn,
            "struct" => TokenKind::Struct,
            "union" => TokenKind::Union,
            "enum" => TokenKind::Enum,
            "impl" => TokenKind::Impl,
            "trait" => TokenKind::Trait,
            "let" => TokenKind::Let,
            "mut" => TokenKind::Mut,
            "const" => TokenKind::Const,
            "pub" => TokenKind::Pub,
            "extern" => TokenKind::Extern,
            "if" => TokenKind::If,
            "elif" => TokenKind::Elif,
            "else" => TokenKind::Else,
            "while" => TokenKind::While,
            "for" => TokenKind::For,
            "in" => TokenKind::In,
            "not" => TokenKind::Not,
            "and" => TokenKind::And,
            "or" => TokenKind::Or,
            "return" => TokenKind::Return,
            "break" => TokenKind::Break,
            "continue" => TokenKind::Continue,
            "pass" => TokenKind::Pass,
            "True" => TokenKind::True,
            "False" => TokenKind::False,
            "None" => TokenKind::None,
            "Ok" => TokenKind::Ok,
            "Err" => TokenKind::Err,
            "is" => TokenKind::Is,
            "import" => TokenKind::Import,
            "from" => TokenKind::From,
            "try" => TokenKind::Try,
            "except" => TokenKind::Except,
            "finally" => TokenKind::Finally,
            "raise" => TokenKind::Raise,
            "match" => TokenKind::Match,
            "case" => TokenKind::Case,
            "as" => TokenKind::As,
            _ => return Option::None,
        };
        Some(kind)
    }

    /// The source spelling of a keyword, operator or punctuation token.
    /// Returns `None` for tokens whose text varies (identifiers, literals) and
    /// for layout tokens.
    pub fn fixed_text(&self) -> Option<&'static str> {
        if let Some(text) = self.keyword_text() {
            return Some(text);
        }
        let text = match self {
            TokenKind::Plus => "+",
            TokenKind::Minus => "-",
            TokenKind::Star => "*",
            TokenKind::Slash => "/",
            TokenKind::SlashSlash => "//",
            TokenKind::Percent => "%",
            TokenKind::StarStar => "**",
            TokenKind::EqEq => "==",
            TokenKind::BangEq => "!=",
            TokenKind::Lt => "<",
            TokenKind::LtEq => "<=",
            TokenKind::Gt => ">",
            TokenKind::GtEq => ">=",
            TokenKind::Eq => "=",
            TokenKind::Colon => ":",
            TokenKind::Comma => ",",
            TokenKind::Dot => ".",
            TokenKind::DotDot => "..",
            TokenKind::LParen => "(",
            TokenKind::RParen => ")",
            TokenKind::LBracket => "[",
            TokenKind::RBracket => "]",
            TokenKind::LBrace => "{",
            TokenKind::RBrace => "}",
            TokenKind::Arrow => "->",
            TokenKind::FatArrow => "=>",
            TokenKind::Pipe => "|",
            TokenKind::Amp => "&",
            TokenKind::Caret => "^",
            TokenKind::Tilde => "~",
            TokenKind::LtLt => "<<",
            TokenKind::GtGt => ">>",
            TokenKind::PlusEq => "+=",
            TokenKind::MinusEq => "-=",
            TokenKind::StarEq => "*=",
            TokenKind::SlashEq => "/=",
            TokenKind::SlashSlashEq => "//=",
            TokenKind::PercentEq => "%=",
            TokenKind::StarStarEq => "**=",
            TokenKind::AmpEq => "&=",
            TokenKind::PipeEq => "|=",
            TokenKind::CaretEq => "^=",
            TokenKind::LtLtEq => "<<=",
            TokenKind::GtGtEq => ">>=",
            TokenKind::Semi => ";",
            TokenKind::At => "@",
            TokenKind::Question => "?",
            _ => return Option::None,
        };
        Some(text)
    }

    /// The source spelling of a keyword; `None` for every other token.
    fn keyword_text(&self) -> Option<&'static str> {
        let text = match self {
            TokenKind::Fn => "fn",
            TokenKind::Struct => "struct",
            TokenKind::Union => "union",
            TokenKind::Enum => "enum",
            TokenKind::Impl => "impl",
            TokenKind::Trait => "trait",
            TokenKind::Let => "let",
            TokenKind::Mut => "mut",
            TokenKind::Const => "const",
            TokenKind::Pub => "pub",
            TokenKind::Extern => "extern",
            TokenKind::If => "if",
            TokenKind::Elif => "elif",
            TokenKind::Else => "else",
            TokenKind::While => "while",
            TokenKind::For => "for",
            TokenKind::In => "in",
            TokenKind::Not => "not",
            TokenKind::And => "and",
            TokenKind::Or => "or",
            TokenKind::Return => "return",
            TokenKind::Break => "break",
            TokenKind::Continue => "continue",
            TokenKind::Pass => "pass",
            TokenKind::True => "True",
            TokenKind::False => "False",
            TokenKind::None => "None",
            TokenKind::Ok => "Ok",
            TokenKind::Err => "Err",
            TokenKind::Is => "is",
            TokenKind::Import => "import",
            TokenKind::From => "from",
            TokenKind::Try => "try",
            TokenKind::Except => "except",
            TokenKind::Finally => "finally",
            TokenKind::Raise => "raise",
            TokenKind::Match => "match",
            TokenKind::Case => "case",
            TokenKind::As => "as",
            _ => return Option::None,
        };
        Some(text)
    }

    /// Whether this token is a reserved keyword.
    pub fn is_keyword(&self) -> bool {
        matches!(
            self,
            TokenKind::Fn
                | TokenKind::Struct
                | TokenKind::Union
                | TokenKind::Enum
                | TokenKind::Impl
                | TokenKind::Trait
                | TokenKind::Let
                | TokenKind::Mut
                | TokenKind::Const
                | TokenKind::Pub
                | TokenKind::Extern
                | TokenKind::If
                | TokenKind::Elif
                | TokenKind::Else
                | TokenKind::While
                | TokenKind::For
                | TokenKind::In
                | TokenKind::Not
                | TokenKind::And
                | TokenKind::Or
                | TokenKind::Return
                | TokenKind::Break
                | TokenKind::Continue
                | TokenKind::Pass
                | TokenKind::True
                | TokenKind::False
                | TokenKind::None
                | TokenKind::Ok
                | TokenKind::Err
                | TokenKind::Is
                | TokenKind::Import
                | TokenKind::From
                | TokenKind::Try
                | TokenKind::Except
                | TokenKind::Finally
                | TokenKind::Raise
                | TokenKind::Match
                | TokenKind::Case
                | TokenKind::As
        )
    }

    /// The identifier text, for [`TokenKind::Ident`] only.
    pub fn ident_name(&self) -> Option<&str> {
        match self {
            TokenKind::Ident(name) => Some(name),
            _ => Option::None,
        }
    }

    /// A human readable description of the token, used in
    /// `expected ..., found ...` diagnostics.
    pub fn describe(&self) -> String {
        match self {
            TokenKind::Ident(name) => format!("`{name}`"),
            TokenKind::Int(v) => format!("`{v}`"),
            TokenKind::Float(v) => format!("`{v:?}`"),
            TokenKind::Str(_) => "string literal".to_string(),
            TokenKind::Bytes(_) => "bytes literal".to_string(),
            TokenKind::FString(_) => "f-string".to_string(),
            TokenKind::IntMinMagnitude => "`9223372036854775808`".to_string(),
            TokenKind::Eof => "end of file".to_string(),
            other => match other.fixed_text() {
                Some(text) => format!("`{text}`"),
                Option::None => "token".to_string(),
            },
        }
    }
}

impl fmt::Display for TokenKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

#[cfg(test)]
mod tests;
