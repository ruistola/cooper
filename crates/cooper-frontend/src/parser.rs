//! A hand-written recursive-descent parser with Pratt expression parsing.
//!
//! The parser collects diagnostics and recovers at statement boundaries instead
//! of bailing on the first error, so one run reports as many problems as it can.
//! Every produced node carries the source span it was parsed from.
//!
//! This module holds the token cursor, error recovery, semicolon inference, and the
//! file and top-level drivers. Its submodules extend `Parser` by syntactic category:
//! `exprs`, `stmts`, `patterns` (with `match`), and `decls` (declarations, `use`
//! blocks, and type expressions).

use crate::ast::*;
use crate::diag::{Diagnostic, Span};
use crate::lexer::{Token, TokenKind};

use TokenKind::*;

mod decls;
mod exprs;
mod patterns;
mod stmts;

/// The outcome of parsing one source file: its `use` imports and top-level
/// declarations, plus any diagnostics. A non-empty `errors` means some nodes were
/// recovered rather than cleanly parsed.
pub struct ParsedFile {
    pub uses: Vec<UseSpec>,
    pub decls: Vec<Stmt>,
    pub directives: FileDirectives,
    pub errors: Vec<Diagnostic>,
    /// The documentation comment of each declaration, member, and variant that has one, by
    /// the byte offset where the declaration (or its name) starts.
    pub docs: crate::lexer::Docs,
    pub contracts: Contracts,
}

/// The directives that apply to a whole file, written before its `use` block.
#[derive(Debug, Clone, Copy, Default)]
pub struct FileDirectives {
    /// `#private`: the file's declarations are visible only within its module.
    pub private: bool,
    /// `#testOnly`: the file is test code.
    pub test_only: bool,
    /// `#testAccess`: test code of other modules sees the file as if it were not `#private`.
    pub test_access: bool,
}

/// Parse a token stream into a source file.
pub fn parse(tokens: Vec<Token>) -> ParsedFile {
    parse_with_docs(tokens, crate::lexer::Docs::new())
}

/// [`parse`], keeping the documentation comments `docs` that sit above declarations.
pub fn parse_with_docs(tokens: Vec<Token>, mut docs: crate::lexer::Docs) -> ParsedFile {
    let mut parser = Parser::new(tokens);
    let (directives, uses, decls) = parser.parse_file();
    // Only what documents a declaration, a member, or a variant is kept.
    let mut starts = std::collections::HashSet::new();
    for decl in &decls {
        starts.insert(decl.span.start);
        match &decl.kind {
            StmtKind::StructDecl { members, .. } => starts.extend(members.iter().map(|m| m.span.start)),
            StmtKind::EnumDecl { variants, .. } => starts.extend(variants.iter().map(|v| v.span.start)),
            _ => {}
        }
    }
    docs.retain(|start, _| starts.contains(start));
    ParsedFile {
        uses,
        decls,
        directives,
        errors: parser.errors,
        docs,
        contracts: parser.contracts,
    }
}

/// A directive prefixing a declaration or statement, with its argument and the argument's span.
struct Directive {
    token: Token,
    argument: Option<(String, Span)>,
}

/// Unwinds the current production to the nearest recovery point. The diagnostic is
/// already recorded by the time this is returned, so recovery sites only need to
/// resynchronize.
struct Recover;

type PResult<T> = Result<T, Recover>;

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    paren_stack: Vec<TokenKind>,
    /// Keywords that end the unbraced single-statement bodies being parsed: `else`
    /// after a `then` branch, `while`/`until` after a `do`/`repeat` body. None of
    /// them can continue a statement, so meeting one terminates it. A braced block
    /// starts afresh.
    closers: Vec<TokenKind>,
    /// How many control-flow header expressions we are nested inside. While this
    /// is non-zero, newlines carry no meaning (like inside brackets): a long
    /// condition or iterable may span lines, and the delimiter keyword need not
    /// share the header's last line. A braced statement block resets it to zero so
    /// statements within the header still terminate at newlines.
    header_depth: u32,
    errors: Vec<Diagnostic>,
    contracts: Contracts,
}

/// An end-of-line becomes a semicolon only when the preceding token can end a
/// statement.
fn can_precede_semicolon(kind: TokenKind) -> bool {
    matches!(
        kind,
        Number
            | Str
            | Char
            | Identifier
            | Comma
            | CloseBracket
            | CloseParen
            | Chevron
            | Ellipsis
            | Break
            | Continue
            | Else
            | False
            | Nil
            | Return
            | Then
            | True
    )
}

/// An end-of-line becomes a semicolon only when the following token can begin one.
fn can_follow_semicolon(kind: TokenKind) -> bool {
    matches!(
        kind,
        Eof | Number
            | Str
            | Char
            | Identifier
            | Directive
            | Semicolon
            | OpenCurly
            | CloseCurly
            | OpenParen
            | Ampersand
            | Not
            | Plus
            | Dash
            | Break
            | Continue
            | Const
            | Thread
            | Defer
            | Do
            | False
            | For
            | Func
            | If
            | Let
            | Match
            | Nil
            | Repeat
            | Return
            | Struct
            | Enum
            | Type
            | True
            | Until
            | Use
            | While
    )
}

impl Parser {
    fn new(tokens: Vec<Token>) -> Self {
        Parser {
            tokens,
            pos: 0,
            paren_stack: Vec::new(),
            closers: Vec::new(),
            header_depth: 0,
            errors: Vec::new(),
            contracts: Contracts::default(),
        }
    }

    // --- token access ---

    fn eof_token(&self) -> Token {
        let end = self.tokens.last().map(|t| t.span.end).unwrap_or(0);
        Token {
            kind: Eof,
            text: String::new(),
            span: Span::new(end, end),
        }
    }

    /// The current token as the parser sees it (see [`Self::locate`]).
    fn current_token(&self) -> Token {
        self.locate().1
    }

    /// The last token consumed. A consumed end-of-line was one that stood for a `;`.
    fn prev_token(&self) -> Token {
        match self.pos.checked_sub(1).map(|i| &self.tokens[i]) {
            Some(token) if token.kind == Eol => Token { kind: Semicolon, text: ";".to_string(), span: token.span },
            Some(token) => token.clone(),
            None => self.eof_token(),
        }
    }

    /// Read-only lookahead over the next `n` significant tokens (end-of-line tokens
    /// skipped), never mutating the stream.
    fn lookahead(&self, n: usize) -> Vec<Token> {
        self.tokens[self.pos..]
            .iter()
            .filter(|t| t.kind != Eol)
            .take(n)
            .cloned()
            .collect()
    }

    /// Whether the upcoming tokens form a method receiver `( ident :`.
    fn is_method_decl_ahead(&self) -> bool {
        let ahead = self.lookahead(3);
        ahead.len() == 3
            && ahead[0].kind == OpenParen
            && ahead[1].kind == Identifier
            && ahead[2].kind == Colon
    }

    /// The current token, with end-of-line-to-semicolon inference applied: an `Eol` reads
    /// as a `Semicolon` where a statement may terminate, and is skipped as insignificant
    /// otherwise. The token list itself is never changed, so the decision is made afresh
    /// in whatever context the parser is in, including after backtracking.
    fn peek(&mut self) -> Token {
        self.locate().1
    }

    /// The index of the current token in the list, and the token the parser sees there.
    fn locate(&self) -> (usize, Token) {
        let mut at = self.pos;
        loop {
            let Some(token) = self.tokens.get(at) else {
                return (at, self.eof_token());
            };
            if token.kind != Eol {
                return (at, token.clone());
            }
            let next = self.tokens[at + 1..].iter().find(|t| t.kind != Eol).map_or(Eof, |t| t.kind);
            // Never infer a terminator right before a closing brace: a block's
            // trailing value must survive unless an explicit `;` discards it.
            let outside_parens = self.paren_stack.is_empty() && self.header_depth == 0;
            let before = self.tokens[..at].iter().rev().find(|t| t.kind != Eol).map(|t| t.kind);
            let can_terminate = before.is_some_and(can_precede_semicolon) && can_follow_semicolon(next);
            if next != CloseCurly && next != Eof && outside_parens && can_terminate {
                return (at, Token { kind: Semicolon, text: ";".to_string(), span: token.span });
            }
            at += 1;
        }
    }

    /// Consume the current token unconditionally, maintaining the paren stack.
    fn advance(&mut self) -> Token {
        let (at, t) = self.locate();
        match t.kind {
            OpenParen | OpenBracket => self.paren_stack.push(t.kind),
            CloseParen | CloseBracket => self.pop_paren(t.kind),
            CloseCurly if self.paren_stack.last() == Some(&OpenCurly) => self.pop_paren(CloseCurly),
            _ => {}
        }
        self.pos = at + 1;
        t
    }

    /// Consume the current token, requiring it to be `kind`; records a diagnostic
    /// and unwinds otherwise.
    fn expect(&mut self, kind: TokenKind) -> PResult<Token> {
        let t = self.peek();
        if t.kind != kind {
            return Err(self.error(t.span, format!("expected {}, found {}", kind, t.kind)));
        }
        Ok(self.advance())
    }

    fn pop_paren(&mut self, closing: TokenKind) {
        let matched = matches!(
            (self.paren_stack.last(), closing),
            (Some(OpenParen), CloseParen)
                | (Some(OpenBracket), CloseBracket)
                | (Some(OpenCurly), CloseCurly)
        );
        if matched {
            self.paren_stack.pop();
        } else {
            let span = self.current_token().span;
            self.error(span, format!("unmatched {}", closing));
        }
    }

    fn error(&mut self, span: Span, message: impl Into<String>) -> Recover {
        self.errors.push(Diagnostic::error(span, message));
        Recover
    }

    /// Skip tokens until the next plausible statement boundary so parsing can
    /// resume after an error. A braced block the failed statement opened is skipped
    /// whole, so its closing brace is not taken for the enclosing block's.
    fn synchronize(&mut self) {
        let mut depth = 0usize;
        loop {
            match self.peek().kind {
                Eof => return,
                CloseCurly if depth == 0 => return,
                Semicolon if depth == 0 => {
                    self.advance();
                    return;
                }
                For | Func | Const | Extern | If | Let | Match | Return | Struct | Enum | Type | Use | While
                | Until | Do | Repeat | Break | Continue | Defer
                    if depth == 0 =>
                {
                    return
                }
                kind => {
                    match kind {
                        OpenCurly => depth += 1,
                        CloseCurly => depth -= 1,
                        _ => {}
                    }
                    self.advance();
                }
            }
        }
    }

    // --- statement terminators ---

    fn statement_terminates(&mut self) -> bool {
        match self.peek().kind {
            Semicolon | Eof | CloseCurly => true,
            kind if self.closers.contains(&kind) => true,
            _ => self.prev_token().kind == CloseCurly,
        }
    }

    fn consume_statement_terminator(&mut self) -> PResult<()> {
        match self.peek().kind {
            Semicolon => {
                self.advance();
                Ok(())
            }
            Eof | CloseCurly => Ok(()),
            kind if self.closers.contains(&kind) => Ok(()),
            _ if self.prev_token().kind == CloseCurly => Ok(()),
            _ => {
                let span = self.peek().span;
                Err(self.error(span, "expected statement terminator"))
            }
        }
    }

    // --- top level ---

    /// Parse a whole file: its file directives, any number of `use` blocks, then
    /// top-level declarations. A `use` appearing after a declaration, a directive after
    /// either, or a non-declaration at top level (a bare expression or control-flow
    /// statement), is a diagnostic — a file is a set of declarations, not a script.
    fn parse_file(&mut self) -> (FileDirectives, Vec<UseSpec>, Vec<Stmt>) {
        let mut file = FileDirectives::default();
        let mut uses = Vec::new();
        let mut decls = Vec::new();
        let mut seen_decl = false;
        while self.peek().kind != Eof {
            let before = self.pos;
            if self.peek().kind == Semicolon {
                self.advance();
                continue;
            }
            let token = self.peek();
            if token.kind == Directive && matches!(token.text.as_str(), "#private" | "#testOnly" | "#testAccess") {
                let directive = self.advance();
                if seen_decl || !uses.is_empty() {
                    self.error(
                        directive.span,
                        format!("`{}` applies to the whole file and goes before the `use` block", directive.text),
                    );
                }
                match directive.text.as_str() {
                    "#private" => file.private = true,
                    "#testOnly" => file.test_only = true,
                    _ => file.test_access = true,
                }
                continue;
            }
            if self.peek().kind == Directive {
                let directives = self.prefix_directives();
                if let Ok(decl) = self.parse_top_level_decl() {
                    self.apply_directives(directives, &decl, true);
                    seen_decl = true;
                    decls.push(decl);
                } else {
                    self.synchronize();
                }
                continue;
            }
            if self.peek().kind == Use {
                let span = self.peek().span;
                match self.parse_use_block() {
                    Ok(specs) => {
                        if seen_decl {
                            self.errors.push(Diagnostic::error(
                                span,
                                "use declarations must appear at the top of the file",
                            ));
                        }
                        uses.extend(specs);
                    }
                    Err(_) => self.synchronize(),
                }
            } else {
                match self.parse_top_level_decl() {
                    Ok(s) => {
                        seen_decl = true;
                        decls.push(s);
                    }
                    Err(_) => self.synchronize(),
                }
            }
            // Guarantee forward progress. A stray closing brace halts
            // `synchronize` without being consumed, and it cannot begin a
            // top-level declaration, so recovery would otherwise retry it
            // forever; drop one token whenever an iteration consumed nothing.
            if self.pos == before {
                self.advance();
            }
        }
        (file, uses, decls)
    }

    /// The directives prefixing a declaration or statement.
    pub(super) fn prefix_directives(&mut self) -> Vec<Directive> {
        let mut directives = Vec::new();
        while self.peek().kind == Directive {
            let token = self.advance();
            let argument = match self.peek() {
                // The parenthesis must touch the name: `#local (a, b) := …` prefixes a tuple binding.
                next if next.kind == OpenParen && next.span.start == token.span.end => self.directive_argument().ok(),
                _ => None,
            };
            directives.push(Directive { token, argument });
        }
        directives
    }

    /// A directive's argument: `("text")`, a string without holes.
    fn directive_argument(&mut self) -> PResult<(String, Span)> {
        let open = self.expect(OpenParen)?;
        let literal = self.expect(Str)?;
        let text = match self.string_literal(&literal)? {
            ExprKind::Str(text) => crate::typecheck::decode_string_literal(&text)
                .map_err(|escape| self.error(literal.span, format!("unknown escape {escape}")))?,
            _ => return Err(self.error(literal.span, "a directive's argument is a string without holes")),
        };
        let close = self.expect(CloseParen)?;
        // The end of the line after `)` reads as a statement terminator.
        if self.peek().kind == Semicolon {
            self.advance();
        }
        Ok((text, open.span.to(close.span)))
    }

    /// Record what `directives` assert of `stmt`, the declaration or statement they prefix, or
    /// report that they do not apply to it. `top_level` says whether `stmt` is a module-level
    /// declaration.
    pub(super) fn apply_directives(&mut self, directives: Vec<Directive>, stmt: &Stmt, top_level: bool) {
        for Directive { token: directive, argument } in directives {
            let span = directive.span;
            if let Some((_, argument_span)) = argument.as_ref().filter(|_| directive.text != "#deprecated") {
                self.error(*argument_span, format!("`{}` takes no argument", directive.text));
                continue;
            }
            match (directive.text.as_str(), &stmt.kind) {
                ("#local", StmtKind::VarDecl { init, .. }) if !top_level => self.contracts.local.push(LocalContract {
                    directive: span,
                    binding: stmt.span,
                    init: init.as_ref().and_then(allocation),
                }),
                ("#local", StmtKind::Expression(Expr { kind: ExprKind::Let { value, .. }, span: binding })) => {
                    self.contracts.local.push(LocalContract { directive: span, binding: *binding, init: allocation(value) })
                }
                ("#local", _) => {
                    self.error(span, "`#local` goes before the declaration of a local variable (`x := …` or `let x …`)");
                }
                ("#noalloc", StmtKind::FuncDecl(func)) if top_level => {
                    self.contracts.noalloc.push(NoallocContract { directive: span, function: func.span })
                }
                ("#noalloc", _) => {
                    self.error(span, "`#noalloc` goes before a module-level function or method");
                }
                ("#test", StmtKind::FuncDecl(func)) if top_level && func.receiver.is_none() => {
                    if let Some(timing) = crate::resolve::module_hook_timing(&func.name) {
                        self.error(func.name_span, format!("a module's `{}` runs {timing} the tests and cannot be one", func.name));
                    } else if func.params.is_empty() && func.return_type.is_none() && func.type_params.is_empty() {
                        self.contracts.tests.push(func.span);
                    } else {
                        self.error(func.name_span, "a test takes no parameters, has no type parameters, and returns nothing");
                    }
                }
                ("#test", _) => {
                    self.error(span, "`#test` goes before a module-level function");
                }
                ("#deprecated", _) if top_level => {
                    let message = argument.map(|(text, _)| text);
                    self.contracts.deprecated.push(Deprecation { declaration: stmt.span, message });
                }
                ("#deprecated", _) => {
                    self.error(span, "`#deprecated` goes before a module-level declaration");
                }
                _ => {
                    self.error(span, format!("`{}` applies to the whole file and goes before the `use` block", directive.text));
                }
            }
        }
    }

    /// Parse a single top-level declaration: a function or method, a struct, a sum
    /// type, or a module-level variable. Anything else — a bare expression or a
    /// control-flow statement — is rejected: those only belong inside a body.
    fn parse_top_level_decl(&mut self) -> PResult<Stmt> {
        if self.peek().kind == OpenParen && self.is_method_decl_ahead() {
            let decl = self.parse_func_decl()?;
            let span = decl.span;
            return Ok(Stmt {
                kind: StmtKind::FuncDecl(decl),
                span,
            });
        }
        match self.peek().kind {
            Func => {
                let decl = self.parse_func_decl()?;
                let span = decl.span;
                Ok(Stmt {
                    kind: StmtKind::FuncDecl(decl),
                    span,
                })
            }
            Extern => self.parse_extern(),
            Struct => self.parse_struct_decl_stmt(),
            Enum => self.parse_enum_decl_stmt(),
            Type => self.parse_type_alias(),
            Const => self.parse_const_decl(),
            Let => self.parse_var_decl_stmt(),
            _ => {
                let token = self.peek();
                Err(self.error(
                    token.span,
                    format!("expected a top-level declaration, found {}", token.kind),
                ))
            }
        }
    }

}

/// The span of the allocation `init` makes directly, as a `#local` binding's initializer: a
/// function literal's environment or an array literal's storage.
fn allocation(init: &Expr) -> Option<Span> {
    match &init.kind {
        ExprKind::Func { .. } | ExprKind::Array(_) => Some(init.span),
        ExprKind::Group(inner) => allocation(inner),
        _ => None,
    }
}
