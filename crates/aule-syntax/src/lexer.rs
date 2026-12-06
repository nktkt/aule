use aule_diag::{Diagnostic, DiagnosticBag, ErrorCode, Span};

#[derive(Debug, Clone, PartialEq)]
pub enum TokenKind {
    // Keywords
    Use,
    Type,
    Enum,
    Pure,
    Fn,
    Tool,
    Workflow,
    Test,
    Requires,
    Budget,
    Ensures,
    Let,
    Mut,
    If,
    Else,
    Match,
    For,
    In,
    Loop,
    Max,
    Break,
    Continue,
    Return,
    Infer,
    Forge,
    Mock,
    Assert,
    True,
    False,

    // Identifiers & Literals
    Ident(String),
    Int(i64),
    Float(f64),
    BytesSize(u64),
    DurationMs(u64),
    String(String),

    // Punctuation & Operators
    LParen,
    RParen,
    LBrace,
    RBrace,
    LBracket,
    RBracket,
    Comma,
    Colon,
    ColonColon,
    Semicolon,
    Dot,
    Pipe,
    Question,
    Arrow,    // ->
    FatArrow, // =>
    Eq,       // =
    EqEq,     // ==
    Bang,     // !
    BangEq,   // !=
    Lt,       // <
    Le,       // <=
    Gt,       // >
    Ge,       // >=
    AndAnd,   // &&
    OrOr,     // ||
    Plus,     // +
    Minus,    // -
    Star,     // *
    Slash,    // /
    Percent,  // %

    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Token {
    pub kind: TokenKind,
    pub span: Span,
}

pub struct Lexer<'a> {
    file: String,
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
    line: usize,
    col: usize,
    pub diags: DiagnosticBag,
}

impl<'a> Lexer<'a> {
    pub fn new(file: impl Into<String>, src: &'a str) -> Self {
        Self {
            file: file.into(),
            src,
            bytes: src.as_bytes(),
            pos: 0,
            line: 1,
            col: 1,
            diags: DiagnosticBag::new(),
        }
    }

    pub fn tokenize(mut self) -> (Vec<Token>, DiagnosticBag) {
        let mut tokens = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.pos >= self.bytes.len() {
                tokens.push(Token {
                    kind: TokenKind::Eof,
                    span: Span::new(&self.file, self.pos, self.pos, self.line, self.col),
                });
                break;
            }
            if let Some(tok) = self.next_token() {
                tokens.push(tok);
            }
        }
        (tokens, self.diags)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_next(&self) -> Option<u8> {
        self.bytes.get(self.pos + 1).copied()
    }

    fn advance(&mut self) -> Option<char> {
        if self.pos >= self.src.len() {
            return None;
        }
        let ch = self.src[self.pos..].chars().next()?;
        self.pos += ch.len_utf8();
        if ch == '\n' {
            self.line += 1;
            self.col = 1;
        } else {
            self.col += 1;
        }
        Some(ch)
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if b.is_ascii_whitespace() {
                    self.advance();
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'/') && self.peek_next() == Some(b'/') {
                while let Some(ch) = self.advance() {
                    if ch == '\n' {
                        break;
                    }
                }
                continue;
            }
            if self.peek() == Some(b'/') && self.peek_next() == Some(b'*') {
                let start = self.pos;
                let line = self.line;
                let col = self.col;
                self.advance();
                self.advance();
                let mut closed = false;
                while self.pos < self.bytes.len() {
                    if self.peek() == Some(b'*') && self.peek_next() == Some(b'/') {
                        self.advance();
                        self.advance();
                        closed = true;
                        break;
                    }
                    self.advance();
                }
                if !closed {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::Lex,
                        Span::new(&self.file, start, self.pos, line, col),
                        "Unterminated block comment",
                    ));
                }
                continue;
            }
            break;
        }
    }

    fn next_token(&mut self) -> Option<Token> {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        let b = self.peek()?;

        if b == b'"' {
            return Some(self.lex_string());
        }
        if b.is_ascii_digit() {
            return Some(self.lex_number());
        }
        if b.is_ascii_alphabetic() || b == b'_' {
            return Some(self.lex_ident());
        }

        self.advance();
        let kind = match b {
            b'(' => TokenKind::LParen,
            b')' => TokenKind::RParen,
            b'{' => TokenKind::LBrace,
            b'}' => TokenKind::RBrace,
            b'[' => TokenKind::LBracket,
            b']' => TokenKind::RBracket,
            b',' => TokenKind::Comma,
            b';' => TokenKind::Semicolon,
            b'.' => TokenKind::Dot,
            b'?' => TokenKind::Question,
            b'+' => TokenKind::Plus,
            b'*' => TokenKind::Star,
            b'/' => TokenKind::Slash,
            b'%' => TokenKind::Percent,
            b':' => {
                if self.peek() == Some(b':') {
                    self.advance();
                    TokenKind::ColonColon
                } else {
                    TokenKind::Colon
                }
            }
            b'-' => {
                if self.peek() == Some(b'>') {
                    self.advance();
                    TokenKind::Arrow
                } else {
                    TokenKind::Minus
                }
            }
            b'=' => match self.peek() {
                Some(b'=') => {
                    self.advance();
                    TokenKind::EqEq
                }
                Some(b'>') => {
                    self.advance();
                    TokenKind::FatArrow
                }
                _ => TokenKind::Eq,
            },
            b'!' => {
                if self.peek() == Some(b'=') {
                    self.advance();
                    TokenKind::BangEq
                } else {
                    TokenKind::Bang
                }
            }
            b'<' => {
                if self.peek() == Some(b'=') {
                    self.advance();
                    TokenKind::Le
                } else {
                    TokenKind::Lt
                }
            }
            b'>' => {
                if self.peek() == Some(b'=') {
                    self.advance();
                    TokenKind::Ge
                } else {
                    TokenKind::Gt
                }
            }
            b'&' => {
                if self.peek() == Some(b'&') {
                    self.advance();
                    TokenKind::AndAnd
                } else {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::Lex,
                            Span::new(&self.file, start, self.pos, line, col),
                            "Unexpected `&`; use `&&` for logical AND",
                        )
                        .with_hint("Replace `&` with `&&`."),
                    );
                    return None;
                }
            }
            b'|' => {
                if self.peek() == Some(b'|') {
                    self.advance();
                    TokenKind::OrOr
                } else {
                    TokenKind::Pipe
                }
            }
            other => {
                self.diags.push(Diagnostic::error(
                    ErrorCode::Lex,
                    Span::new(&self.file, start, self.pos, line, col),
                    format!("Unexpected character `{}`", other as char),
                ));
                return None;
            }
        };

        Some(Token {
            kind,
            span: Span::new(&self.file, start, self.pos, line, col),
        })
    }

    fn lex_string(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        self.advance(); // opening '"'
        let mut val = String::new();
        let mut closed = false;

        while let Some(ch) = self.advance() {
            match ch {
                '"' => {
                    closed = true;
                    break;
                }
                '\\' => match self.advance() {
                    Some('n') => val.push('\n'),
                    Some('r') => val.push('\r'),
                    Some('t') => val.push('\t'),
                    Some('\\') => val.push('\\'),
                    Some('"') => val.push('"'),
                    Some(esc) => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::Lex,
                            Span::new(&self.file, start, self.pos, line, col),
                            format!("Unknown escape sequence `\\{esc}`"),
                        ));
                    }
                    None => break,
                },
                c => val.push(c),
            }
        }

        if !closed {
            self.diags.push(Diagnostic::error(
                ErrorCode::Lex,
                Span::new(&self.file, start, self.pos, line, col),
                "Unterminated string literal",
            ));
        }

        Token {
            kind: TokenKind::String(val),
            span: Span::new(&self.file, start, self.pos, line, col),
        }
    }

    fn lex_number(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        let mut num_str = String::new();
        let mut is_float = false;

        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                num_str.push(b as char);
                self.advance();
            } else if b == b'_' {
                self.advance();
            } else if b == b'.' && !is_float && self.peek_next().is_some_and(|n| n.is_ascii_digit())
            {
                is_float = true;
                num_str.push('.');
                self.advance();
            } else {
                break;
            }
        }

        // Check for optional unit suffix (e.g., KB, MB, GB, B, ms, s, m, h)
        let suffix_start = self.pos;
        if !is_float && self.peek().is_some_and(|b| b.is_ascii_alphabetic()) {
            while let Some(b) = self.peek() {
                if b.is_ascii_alphabetic() {
                    self.advance();
                } else {
                    break;
                }
            }
            let suffix = &self.src[suffix_start..self.pos];
            let base: u64 = num_str.parse().unwrap_or(0);
            let span = Span::new(&self.file, start, self.pos, line, col);
            let kind = match suffix {
                "B" => TokenKind::BytesSize(base),
                "KB" => TokenKind::BytesSize(base.saturating_mul(1024)),
                "MB" => TokenKind::BytesSize(base.saturating_mul(1024 * 1024)),
                "GB" => TokenKind::BytesSize(base.saturating_mul(1024 * 1024 * 1024)),
                "ms" => TokenKind::DurationMs(base),
                "s" => TokenKind::DurationMs(base.saturating_mul(1000)),
                "m" => TokenKind::DurationMs(base.saturating_mul(60 * 1000)),
                "h" => TokenKind::DurationMs(base.saturating_mul(3600 * 1000)),
                _ => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::Lex,
                            span.clone(),
                            format!("Unknown numeric unit suffix `{suffix}`"),
                        )
                        .with_available(vec![
                            "B".into(),
                            "KB".into(),
                            "MB".into(),
                            "GB".into(),
                            "ms".into(),
                            "s".into(),
                            "m".into(),
                            "h".into(),
                        ]),
                    );
                    TokenKind::Int(base as i64)
                }
            };
            return Token { kind, span };
        }

        let span = Span::new(&self.file, start, self.pos, line, col);
        let kind = if is_float {
            match num_str.parse::<f64>() {
                Ok(v) => TokenKind::Float(v),
                Err(_) => {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::Lex,
                        span.clone(),
                        format!("Invalid float literal `{num_str}`"),
                    ));
                    TokenKind::Float(0.0)
                }
            }
        } else {
            match num_str.parse::<i64>() {
                Ok(v) => TokenKind::Int(v),
                Err(_) => {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::Lex,
                        span.clone(),
                        format!("Integer literal out of 64-bit range: `{num_str}`"),
                    ));
                    TokenKind::Int(0)
                }
            }
        };

        Token { kind, span }
    }

    fn lex_ident(&mut self) -> Token {
        let start = self.pos;
        let line = self.line;
        let col = self.col;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' {
                self.advance();
            } else {
                break;
            }
        }
        let text = &self.src[start..self.pos];
        let kind = match text {
            "use" => TokenKind::Use,
            "type" => TokenKind::Type,
            "enum" => TokenKind::Enum,
            "pure" => TokenKind::Pure,
            "fn" => TokenKind::Fn,
            "tool" => TokenKind::Tool,
            "workflow" => TokenKind::Workflow,
            "test" => TokenKind::Test,
            "requires" => TokenKind::Requires,
            "budget" => TokenKind::Budget,
            "ensures" => TokenKind::Ensures,
            "let" => TokenKind::Let,
            "mut" => TokenKind::Mut,
            "if" => TokenKind::If,
            "else" => TokenKind::Else,
            "match" => TokenKind::Match,
            "for" => TokenKind::For,
            "in" => TokenKind::In,
            "loop" => TokenKind::Loop,
            "max" => TokenKind::Max,
            "break" => TokenKind::Break,
            "continue" => TokenKind::Continue,
            "return" => TokenKind::Return,
            "infer" => TokenKind::Infer,
            "forge" => TokenKind::Forge,
            "mock" => TokenKind::Mock,
            "assert" => TokenKind::Assert,
            "true" => TokenKind::True,
            "false" => TokenKind::False,
            _ => TokenKind::Ident(text.to_string()),
        };
        Token {
            kind,
            span: Span::new(&self.file, start, self.pos, line, col),
        }
    }
}
