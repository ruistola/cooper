//! Source spans and compiler diagnostics.
//!
//! Every diagnostic carries the [`Span`] of the offending source range, so the
//! whole pipeline can surface many precisely located errors from a single run
//! rather than aborting at the first one. Rendering is delegated to [`ariadne`],
//! which draws the underlined snippet and any attached note.

use std::ops::Range;

use ariadne::{Color, Label, Report, ReportKind, Source};

/// A half-open byte range `[start, end)` into the source text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn new(start: usize, end: usize) -> Self {
        Span { start, end }
    }

    /// The smallest span covering both `self` and `other`.
    pub fn to(self, other: Span) -> Span {
        Span::new(self.start.min(other.start), self.end.max(other.end))
    }
}

/// The 1-based line and column (in characters) of byte `offset` within `source`.
pub fn line_col(source: &str, offset: usize) -> (usize, usize) {
    let before = &source[..offset.min(source.len())];
    let line_start = before.rfind('\n').map_or(0, |i| i + 1);
    let line = before.matches('\n').count() + 1;
    (line, before[line_start..].chars().count() + 1)
}

impl From<Span> for Range<usize> {
    fn from(span: Span) -> Range<usize> {
        span.start..span.end
    }
}

impl From<Range<usize>> for Span {
    fn from(range: Range<usize>) -> Span {
        Span::new(range.start, range.end)
    }
}

/// Whether a diagnostic stops compilation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Severity {
    Error,
    /// Reported, but the program still compiles: a use of a `#deprecated` declaration.
    Warning,
}

/// A located compiler error or warning with an optional explanatory note. `file` names
/// the source file the span indexes into, set once a diagnostic leaves the per-file
/// passes so a multi-file project can render each one against the right source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub severity: Severity,
    pub span: Span,
    pub message: String,
    pub note: Option<String>,
    pub file: Option<String>,
}

impl Diagnostic {
    pub fn error(span: Span, message: impl Into<String>) -> Self {
        Diagnostic {
            severity: Severity::Error,
            span,
            message: message.into(),
            note: None,
            file: None,
        }
    }

    pub fn warning(span: Span, message: impl Into<String>) -> Self {
        Diagnostic { severity: Severity::Warning, ..Diagnostic::error(span, message) }
    }

    /// Attach a secondary note, rendered beneath the primary label.
    pub fn with_note(mut self, note: impl Into<String>) -> Self {
        self.note = Some(note.into());
        self
    }

    /// Record the source file this diagnostic's span indexes into.
    pub fn in_file(mut self, file: impl Into<String>) -> Self {
        self.file = Some(file.into());
        self
    }

    /// Render this diagnostic against `source`, labelling the file as `filename`.
    pub fn render(&self, filename: &str, source: &str) -> String {
        let range: Range<usize> = self.span.into();
        let (kind, color) = match self.severity {
            Severity::Error => (ReportKind::Error, Color::Red),
            Severity::Warning => (ReportKind::Warning, Color::Yellow),
        };
        let mut report = Report::build(kind, (filename, range.clone()))
            .with_message(&self.message)
            .with_label(Label::new((filename, range)).with_message(&self.message).with_color(color));
        if let Some(note) = &self.note {
            report = report.with_note(note);
        }

        let mut buf = Vec::new();
        report
            .finish()
            .write((filename, Source::from(source)), &mut buf)
            .expect("writing a report to an in-memory buffer cannot fail");
        String::from_utf8_lossy(&buf).into_owned()
    }
}
