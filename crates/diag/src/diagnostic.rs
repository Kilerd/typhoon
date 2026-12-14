//! [`Diagnostic`], its builder API and the [`Diagnostics`] collector.

use crate::span::Span;

/// Severity of a [`Diagnostic`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Level {
    /// Compilation cannot succeed.
    Error,
    /// Something suspicious, compilation continues.
    Warning,
}

impl Level {
    /// The lowercase name used when rendering (`"error"` / `"warning"`).
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warning => "warning",
        }
    }
}

/// A span with an explanatory message, underlined in the rendered output.
///
/// Exactly one label of a diagnostic is normally `primary`; it is underlined
/// with `^^^` and determines the `--> file:line:col` header. Secondary labels
/// are underlined with `---`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Label {
    /// Where the label points.
    pub span: Span,
    /// The message shown next to the underline. May be empty.
    pub message: String,
    /// Whether this is the primary label.
    pub primary: bool,
}

impl Label {
    /// Creates a primary label.
    pub fn primary(span: Span, message: impl Into<String>) -> Label {
        Label {
            span,
            message: message.into(),
            primary: true,
        }
    }

    /// Creates a secondary label.
    pub fn secondary(span: Span, message: impl Into<String>) -> Label {
        Label {
            span,
            message: message.into(),
            primary: false,
        }
    }
}

/// A single compiler message: a level, a headline, labelled spans and footers.
///
/// Build one with [`Diagnostic::error`] / [`Diagnostic::warning`] and the
/// `with_*` methods:
///
/// ```
/// # use typhoon_diag::{Diagnostic, FileId, Span};
/// # let span = Span::new(FileId(0), 0, 3);
/// let d = Diagnostic::error("expected `{`, found `:`")
///     .with_code("E0001")
///     .with_label(span, "expected `{` here")
///     .with_help("typhoon uses brace blocks `{ ... }`, not `:` and indentation");
/// assert_eq!(d.span(), Some(span));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    /// Error or warning.
    pub level: Level,
    /// Optional machine readable code, e.g. `"E0001"`.
    pub code: Option<String>,
    /// The headline, printed after `error: `.
    pub message: String,
    /// Labelled spans; at most one is primary.
    pub labels: Vec<Label>,
    /// `= note: ...` footers.
    pub notes: Vec<String>,
    /// `= help: ...` footers.
    pub help: Vec<String>,
}

impl Diagnostic {
    /// Creates a diagnostic with the given level and headline.
    pub fn new(level: Level, message: impl Into<String>) -> Diagnostic {
        Diagnostic {
            level,
            code: None,
            message: message.into(),
            labels: Vec::new(),
            notes: Vec::new(),
            help: Vec::new(),
        }
    }

    /// Creates an error diagnostic.
    pub fn error(message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(Level::Error, message)
    }

    /// Creates a warning diagnostic.
    pub fn warning(message: impl Into<String>) -> Diagnostic {
        Diagnostic::new(Level::Warning, message)
    }

    /// Sets the diagnostic code.
    #[must_use]
    pub fn with_code(mut self, code: impl Into<String>) -> Diagnostic {
        self.code = Some(code.into());
        self
    }

    /// Adds the primary label (`^^^`).
    #[must_use]
    pub fn with_label(mut self, span: Span, message: impl Into<String>) -> Diagnostic {
        self.labels.push(Label::primary(span, message));
        self
    }

    /// Adds a secondary label (`---`).
    #[must_use]
    pub fn with_secondary(mut self, span: Span, message: impl Into<String>) -> Diagnostic {
        self.labels.push(Label::secondary(span, message));
        self
    }

    /// Adds a `= note: ...` footer.
    #[must_use]
    pub fn with_note(mut self, note: impl Into<String>) -> Diagnostic {
        self.notes.push(note.into());
        self
    }

    /// Adds a `= help: ...` footer.
    #[must_use]
    pub fn with_help(mut self, help: impl Into<String>) -> Diagnostic {
        self.help.push(help.into());
        self
    }

    /// Adds a secondary label at `span` unless a label at `span` is already present.
    pub fn ensure_secondary(&mut self, span: Span, message: impl Into<String>) {
        if !self.labels.iter().any(|l| l.span == span) {
            self.labels.push(Label::secondary(span, message));
        }
    }

    /// Adds a `= note: ...` footer unless an identical note is already present.
    pub fn ensure_note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self.notes.iter().any(|n| n == &note) {
            self.notes.push(note);
        }
    }

    /// The span of the primary label, or of the first label if none is marked
    /// primary, or `None` for a diagnostic without labels.
    pub fn span(&self) -> Option<Span> {
        self.labels
            .iter()
            .find(|l| l.primary)
            .or_else(|| self.labels.first())
            .map(|l| l.span)
    }

    /// Returns `true` if this diagnostic is an error.
    pub fn is_error(&self) -> bool {
        self.level == Level::Error
    }
}

/// A collector for diagnostics produced during one compilation.
///
/// Every phase takes `&mut Diagnostics` and pushes into it instead of
/// returning `Result`, which is what makes multi-error reporting and parser
/// error recovery possible.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Diagnostics {
    items: Vec<Diagnostic>,
}

impl Diagnostics {
    /// Creates an empty collector.
    pub fn new() -> Diagnostics {
        Diagnostics { items: Vec::new() }
    }

    /// Appends a diagnostic.
    pub fn push(&mut self, diag: Diagnostic) {
        self.items.push(diag);
    }

    /// Appends every diagnostic of `other`.
    pub fn extend(&mut self, other: impl IntoIterator<Item = Diagnostic>) {
        self.items.extend(other);
    }

    /// Returns `true` if at least one [`Level::Error`] diagnostic was pushed.
    pub fn has_errors(&self) -> bool {
        self.items.iter().any(Diagnostic::is_error)
    }

    /// Number of collected diagnostics.
    pub fn len(&self) -> usize {
        self.items.len()
    }

    /// Truncates the collected diagnostics to `len`, discarding any newer
    /// entries. Used by parser checkpoints when rewinding speculative parses.
    pub fn truncate(&mut self, len: usize) {
        self.items.truncate(len);
    }

    /// Returns `true` if nothing was collected.
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Iterates over the collected diagnostics in insertion order.
    pub fn iter(&self) -> std::slice::Iter<'_, Diagnostic> {
        self.items.iter()
    }

    /// The collected diagnostics as a slice.
    pub fn as_slice(&self) -> &[Diagnostic] {
        &self.items
    }

    /// The collected diagnostics as a mutable slice.
    pub fn as_mut_slice(&mut self) -> &mut [Diagnostic] {
        &mut self.items
    }

    /// Consumes the collector and returns the diagnostics.
    pub fn into_vec(self) -> Vec<Diagnostic> {
        self.items
    }
}

impl<'a> IntoIterator for &'a Diagnostics {
    type Item = &'a Diagnostic;
    type IntoIter = std::slice::Iter<'a, Diagnostic>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.iter()
    }
}

impl IntoIterator for Diagnostics {
    type Item = Diagnostic;
    type IntoIter = std::vec::IntoIter<Diagnostic>;

    fn into_iter(self) -> Self::IntoIter {
        self.items.into_iter()
    }
}

impl FromIterator<Diagnostic> for Diagnostics {
    fn from_iter<T: IntoIterator<Item = Diagnostic>>(iter: T) -> Diagnostics {
        Diagnostics {
            items: iter.into_iter().collect(),
        }
    }
}

#[cfg(test)]
#[path = "diagnostic_tests.rs"]
mod tests;
