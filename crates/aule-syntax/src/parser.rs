use crate::ast::*;
use crate::lexer::{Lexer, Token, TokenKind};
use aule_diag::{Diagnostic, DiagnosticBag, ErrorCode, Span};

pub fn parse_module(file: impl Into<String>, src: &str) -> (Module, DiagnosticBag) {
    let file_str = file.into();
    let (tokens, lex_diags) = Lexer::new(file_str.clone(), src).tokenize();
    let mut parser = Parser {
        tokens,
        pos: 0,
        diags: lex_diags,
    };
    let items = parser.parse_items();
    (
        Module {
            file: file_str,
            items,
        },
        parser.diags,
    )
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
    diags: DiagnosticBag,
}

impl Parser {
    fn peek(&self) -> &Token {
        self.tokens
            .get(self.pos)
            .unwrap_or_else(|| self.tokens.last().expect("EOF token"))
    }

    fn peek_kind(&self) -> &TokenKind {
        &self.peek().kind
    }

    fn peek_at(&self, offset: usize) -> Option<&Token> {
        self.tokens.get(self.pos + offset)
    }

    fn span(&self) -> Span {
        self.peek().span.clone()
    }

    fn advance(&mut self) -> Token {
        let tok = self.peek().clone();
        if self.pos + 1 < self.tokens.len() {
            self.pos += 1;
        }
        tok
    }

    fn at_eof(&self) -> bool {
        matches!(self.peek_kind(), TokenKind::Eof)
    }

    fn eat(&mut self, expected: &TokenKind) -> bool {
        if self.peek_kind() == expected {
            self.advance();
            true
        } else {
            false
        }
    }

    fn expect(&mut self, expected: &TokenKind, label: &str) -> Option<Token> {
        if self.peek_kind() == expected {
            Some(self.advance())
        } else {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::Parse,
                    self.span(),
                    format!("Expected {label}, found `{}`", token_desc(self.peek_kind())),
                )
                .with_expected(label)
                .with_found(token_desc(self.peek_kind())),
            );
            None
        }
    }

    fn expect_ident(&mut self, label: &str) -> Option<(String, Span)> {
        match self.peek_kind().clone() {
            TokenKind::Ident(name) => {
                let tok = self.advance();
                Some((name, tok.span))
            }
            other => {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::Parse,
                        self.span(),
                        format!("Expected {label}, found `{}`", token_desc(&other)),
                    )
                    .with_expected(label)
                    .with_found(token_desc(&other)),
                );
                None
            }
        }
    }

    fn expect_keyword_or_ident_name(&mut self, label: &str) -> Option<(String, Span)> {
        let tok = self.peek().clone();
        let name = match &tok.kind {
            TokenKind::Ident(s) => s.clone(),
            TokenKind::Use => "use".into(),
            TokenKind::Type => "type".into(),
            TokenKind::Max => "max".into(),
            TokenKind::In => "in".into(),
            TokenKind::Tool => "tool".into(),
            TokenKind::Workflow => "workflow".into(),
            TokenKind::Test => "test".into(),
            TokenKind::Pure => "pure".into(),
            TokenKind::Forge => "forge".into(),
            TokenKind::Infer => "infer".into(),
            TokenKind::Budget => "budget".into(),
            TokenKind::Requires => "requires".into(),
            TokenKind::Ensures => "ensures".into(),
            other => {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::Parse,
                        tok.span,
                        format!("Expected {label}, found `{}`", token_desc(other)),
                    )
                    .with_expected(label),
                );
                return None;
            }
        };
        self.advance();
        Some((name, tok.span))
    }

    fn sync_top_level(&mut self) {
        while !self.at_eof() {
            match self.peek_kind() {
                TokenKind::Use
                | TokenKind::Type
                | TokenKind::Enum
                | TokenKind::Pure
                | TokenKind::Tool
                | TokenKind::Workflow
                | TokenKind::Test => break,
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn sync_stmt(&mut self) {
        while !self.at_eof() {
            match self.peek_kind() {
                TokenKind::Semicolon => {
                    self.advance();
                    break;
                }
                TokenKind::RBrace => break,
                _ => {
                    self.advance();
                }
            }
        }
    }

    fn parse_items(&mut self) -> Vec<Item> {
        let mut items = Vec::new();
        while !self.at_eof() {
            let start_pos = self.pos;
            let item = match self.peek_kind() {
                TokenKind::Use => self.parse_use_decl().map(Item::Use),
                TokenKind::Type => self.parse_type_decl().map(Item::Type),
                TokenKind::Enum => self.parse_enum_decl().map(Item::Enum),
                TokenKind::Pure => self.parse_fn_decl(FnKind::Pure).map(Item::Fn),
                TokenKind::Tool => self.parse_fn_decl(FnKind::Tool).map(Item::Fn),
                TokenKind::Workflow => self.parse_fn_decl(FnKind::Workflow).map(Item::Fn),
                TokenKind::Test => self.parse_test_decl().map(Item::Test),
                TokenKind::Fn => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::Parse,
                            self.span(),
                            "Top-level functions must declare an effect tier (`pure fn`, `tool`, or `workflow`)",
                        )
                        .with_hint("Use `pure fn name(...)`, `tool name(...)`, or `workflow name(...)`."),
                    );
                    self.advance();
                    self.sync_top_level();
                    None
                }
                other => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::Parse,
                            self.span(),
                            format!(
                                "Unexpected token `{}` at top level",
                                token_desc(other)
                            ),
                        )
                        .with_available(vec![
                            "use".into(),
                            "type".into(),
                            "enum".into(),
                            "pure fn".into(),
                            "tool".into(),
                            "workflow".into(),
                            "test".into(),
                        ]),
                    );
                    self.advance();
                    self.sync_top_level();
                    None
                }
            };
            if let Some(it) = item {
                items.push(it);
            } else if self.pos == start_pos {
                self.advance();
            }
        }
        items
    }

    fn parse_use_decl(&mut self) -> Option<UseDecl> {
        let kw = self.expect(&TokenKind::Use, "`use`")?;
        let (module_name, _) = self.expect_ident("module name")?;
        let semi = self.expect(&TokenKind::Semicolon, "`;`")?;
        Some(UseDecl {
            module_name,
            span: kw.span.merge(&semi.span),
        })
    }

    fn parse_type_decl(&mut self) -> Option<TypeDecl> {
        let kw = self.expect(&TokenKind::Type, "`type`")?;
        let (name, _) = self.expect_ident("type name")?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut fields = Vec::new();
        while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
            let (fname, fspan) = self.expect_keyword_or_ident_name("field name")?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let ty = self.parse_type_expr()?;
            let span = fspan.merge(&ty.span);
            fields.push(FieldDecl {
                name: fname,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?;
        Some(TypeDecl {
            name,
            fields,
            span: kw.span.merge(&end.span),
        })
    }

    fn parse_enum_decl(&mut self) -> Option<EnumDecl> {
        let kw = self.expect(&TokenKind::Enum, "`enum`")?;
        let (name, _) = self.expect_ident("enum name")?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut variants = Vec::new();
        while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
            let (vname, vspan) = self.expect_ident("variant name")?;
            let (payload, end_span) = if self.eat(&TokenKind::LParen) {
                let ty = self.parse_type_expr()?;
                let rp = self.expect(&TokenKind::RParen, "`)`")?;
                (Some(ty), rp.span)
            } else {
                (None, vspan.clone())
            };
            variants.push(VariantDecl {
                name: vname,
                payload,
                span: vspan.merge(&end_span),
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?;
        Some(EnumDecl {
            name,
            variants,
            span: kw.span.merge(&end.span),
        })
    }

    fn parse_fn_decl(&mut self, kind: FnKind) -> Option<FnDecl> {
        let start = self.advance();
        if kind == FnKind::Pure {
            self.expect(&TokenKind::Fn, "`fn` after `pure`")?;
        }
        let (name, _) = self.expect_ident("function name")?;
        self.expect(&TokenKind::LParen, "`(`")?;
        let mut params = Vec::new();
        while !matches!(self.peek_kind(), TokenKind::RParen | TokenKind::Eof) {
            let (pname, pspan) = self.expect_keyword_or_ident_name("parameter name")?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let ty = self.parse_type_expr()?;
            let span = pspan.merge(&ty.span);
            params.push(Param {
                name: pname,
                ty,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        self.expect(&TokenKind::RParen, "`)`")?;
        self.expect(&TokenKind::Arrow, "`->`")?;
        let ret_type = self.parse_type_expr()?;

        let mut requires = Vec::new();
        let mut budget = None;
        let mut ensures = None;

        loop {
            match self.peek_kind() {
                TokenKind::Requires => {
                    self.advance();
                    self.expect(&TokenKind::LBracket, "`[`")?;
                    while !matches!(self.peek_kind(), TokenKind::RBracket | TokenKind::Eof) {
                        if let Some(cap) = self.parse_cap_expr() {
                            requires.push(cap);
                        } else {
                            break;
                        }
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RBracket, "`]`")?;
                }
                TokenKind::Budget => {
                    budget = self.parse_budget_spec();
                }
                TokenKind::Ensures => {
                    ensures = self.parse_ensures_clause();
                }
                _ => break,
            }
        }

        let body = self.parse_block()?;
        let span = start.span.merge(&body.span);
        Some(FnDecl {
            kind,
            name,
            params,
            ret_type,
            requires,
            budget,
            ensures,
            body,
            span,
        })
    }

    fn parse_cap_expr(&mut self) -> Option<CapExpr> {
        let (ns, start_span) = self.expect_keyword_or_ident_name("capability namespace")?;
        self.expect(&TokenKind::Dot, "`.` in capability")?;
        let (action, action_span) = self.expect_keyword_or_ident_name("capability action")?;
        let (arg, end_span) = if self.eat(&TokenKind::LParen) {
            if self.eat(&TokenKind::RParen) {
                (None, self.tokens[self.pos.saturating_sub(1)].span.clone())
            } else {
                let expr = self.parse_expr(true)?;
                let rp = self.expect(&TokenKind::RParen, "`)`")?;
                (Some(expr), rp.span)
            }
        } else {
            (None, action_span)
        };
        Some(CapExpr {
            namespace: ns,
            action,
            arg,
            span: start_span.merge(&end_span),
        })
    }

    fn parse_budget_spec(&mut self) -> Option<BudgetSpec> {
        let kw = self.expect(&TokenKind::Budget, "`budget`")?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut entries = Vec::new();
        while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
            let (key, kspan) = self.expect_keyword_or_ident_name("budget key")?;
            self.expect(&TokenKind::Colon, "`:`")?;
            let val = self.parse_expr(true)?;
            let span = kspan.merge(&val.span);
            entries.push(BudgetEntry {
                key,
                value: val,
                span,
            });
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let end = self.expect(&TokenKind::RBrace, "`}`")?;
        Some(BudgetSpec {
            entries,
            span: kw.span.merge(&end.span),
        })
    }

    fn parse_ensures_clause(&mut self) -> Option<EnsuresClause> {
        let kw = self.expect(&TokenKind::Ensures, "`ensures`")?;
        self.expect(&TokenKind::Pipe, "`|`")?;
        let (param, _) = self.expect_keyword_or_ident_name("ensures parameter name")?;
        self.expect(&TokenKind::Pipe, "`|`")?;
        let expr = self.parse_expr(false)?;
        let span = kw.span.merge(&expr.span);
        Some(EnsuresClause { param, expr, span })
    }

    fn parse_test_decl(&mut self) -> Option<TestDecl> {
        let kw = self.expect(&TokenKind::Test, "`test`")?;
        let name = match self.peek_kind().clone() {
            TokenKind::String(s) => {
                self.advance();
                s
            }
            other => {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::Parse,
                        self.span(),
                        format!(
                            "Expected test name string literal, found `{}`",
                            token_desc(&other)
                        ),
                    )
                    .with_expected("string literal"),
                );
                return None;
            }
        };
        let body = self.parse_block()?;
        let span = kw.span.merge(&body.span);
        Some(TestDecl { name, body, span })
    }

    fn parse_type_expr(&mut self) -> Option<TypeExpr> {
        let (name, start_span) = self.expect_ident("type name")?;
        let mut args = Vec::new();
        let mut end_span = start_span.clone();
        if self.eat(&TokenKind::Lt) {
            while !matches!(self.peek_kind(), TokenKind::Gt | TokenKind::Eof) {
                args.push(self.parse_type_expr()?);
                if !self.eat(&TokenKind::Comma) {
                    break;
                }
            }
            if let Some(gt) = self.expect(&TokenKind::Gt, "`>`") {
                end_span = gt.span;
            }
        }
        Some(TypeExpr {
            name,
            args,
            span: start_span.merge(&end_span),
        })
    }

    fn parse_block(&mut self) -> Option<Block> {
        let lb = self.expect(&TokenKind::LBrace, "`{`")?;
        let mut stmts = Vec::new();
        while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
            let start_pos = self.pos;
            if let Some(stmt) = self.parse_stmt() {
                stmts.push(stmt);
            } else {
                self.sync_stmt();
                if self.pos == start_pos {
                    self.advance();
                }
            }
        }
        let rb = self.expect(&TokenKind::RBrace, "`}`")?;
        Some(Block {
            stmts,
            span: lb.span.merge(&rb.span),
        })
    }

    fn parse_stmt(&mut self) -> Option<Stmt> {
        // Helpful error if AI tries to write `while`
        if matches!(self.peek_kind(), TokenKind::Ident(s) if s == "while") {
            let sp = self.span();
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::Parse,
                    sp,
                    "Aule forbids unbounded `while` loops",
                )
                .with_hint("Use `loop max N { ... }` with an explicit upper bound, or `for item in list { ... }`."),
            );
            self.advance();
            return None;
        }

        match self.peek_kind() {
            TokenKind::Let => self.parse_let_stmt(),
            TokenKind::Return => self.parse_return_stmt(),
            TokenKind::If => self.parse_if_stmt(),
            TokenKind::For => self.parse_for_stmt(),
            TokenKind::Loop => self.parse_loop_max_stmt(),
            TokenKind::Break => {
                let tok = self.advance();
                let semi = self.expect(&TokenKind::Semicolon, "`;`")?;
                Some(Stmt {
                    kind: StmtKind::Break,
                    span: tok.span.merge(&semi.span),
                })
            }
            TokenKind::Continue => {
                let tok = self.advance();
                let semi = self.expect(&TokenKind::Semicolon, "`;`")?;
                Some(Stmt {
                    kind: StmtKind::Continue,
                    span: tok.span.merge(&semi.span),
                })
            }
            TokenKind::Mock => self.parse_mock_stmt(),
            TokenKind::Assert => self.parse_assert_stmt(),
            _ => {
                // Check for assignment: `ident = expr;`
                if matches!(self.peek_kind(), TokenKind::Ident(_))
                    && self.peek_at(1).is_some_and(|t| t.kind == TokenKind::Eq)
                {
                    let (name, start_span) = self.expect_ident("variable name")?;
                    self.advance(); // '='
                    let value = self.parse_expr(true)?;
                    let semi = self.expect(&TokenKind::Semicolon, "`;`")?;
                    return Some(Stmt {
                        kind: StmtKind::Assign { name, value },
                        span: start_span.merge(&semi.span),
                    });
                }

                let expr = self.parse_expr(true)?;
                let needs_semi = !matches!(
                    expr.kind,
                    ExprKind::Match { .. } | ExprKind::Block(_)
                );
                let end_span = if self.eat(&TokenKind::Semicolon) {
                    self.tokens[self.pos.saturating_sub(1)].span.clone()
                } else if needs_semi && !matches!(self.peek_kind(), TokenKind::RBrace) {
                    self.expect(&TokenKind::Semicolon, "`;`")?;
                    expr.span.clone()
                } else {
                    expr.span.clone()
                };
                let span = expr.span.merge(&end_span);
                Some(Stmt {
                    kind: StmtKind::Expr(expr),
                    span,
                })
            }
        }
    }

    fn parse_let_stmt(&mut self) -> Option<Stmt> {
        let kw = self.expect(&TokenKind::Let, "`let`")?;
        let mutable = self.eat(&TokenKind::Mut);
        let (name, _) = self.expect_ident("variable name")?;
        let ty = if self.eat(&TokenKind::Colon) {
            Some(self.parse_type_expr()?)
        } else {
            None
        };
        self.expect(&TokenKind::Eq, "`=`")?;
        let value = self.parse_expr(true)?;
        let semi = self.expect(&TokenKind::Semicolon, "`;`")?;
        Some(Stmt {
            kind: StmtKind::Let {
                name,
                mutable,
                ty,
                value,
            },
            span: kw.span.merge(&semi.span),
        })
    }

    fn parse_return_stmt(&mut self) -> Option<Stmt> {
        let kw = self.expect(&TokenKind::Return, "`return`")?;
        let value = if matches!(self.peek_kind(), TokenKind::Semicolon) {
            None
        } else {
            Some(self.parse_expr(true)?)
        };
        let semi = self.expect(&TokenKind::Semicolon, "`;`")?;
        Some(Stmt {
            kind: StmtKind::Return(value),
            span: kw.span.merge(&semi.span),
        })
    }

    fn parse_if_stmt(&mut self) -> Option<Stmt> {
        let kw = self.expect(&TokenKind::If, "`if`")?;
        let cond = self.parse_expr(false)?;
        let then_block = self.parse_block()?;
        let mut end_span = then_block.span.clone();
        let else_branch = if self.eat(&TokenKind::Else) {
            if matches!(self.peek_kind(), TokenKind::If) {
                let else_if = self.parse_if_stmt()?;
                end_span = else_if.span.clone();
                Some(ElseBranch::If(Box::new(else_if)))
            } else {
                let eb = self.parse_block()?;
                end_span = eb.span.clone();
                Some(ElseBranch::Block(eb))
            }
        } else {
            None
        };
        Some(Stmt {
            kind: StmtKind::If {
                cond,
                then_block,
                else_branch,
            },
            span: kw.span.merge(&end_span),
        })
    }

    fn parse_for_stmt(&mut self) -> Option<Stmt> {
        let kw = self.expect(&TokenKind::For, "`for`")?;
        let (var, _) = self.expect_ident("loop variable")?;
        self.expect(&TokenKind::In, "`in`")?;
        let iter = self.parse_expr(false)?;
        let body = self.parse_block()?;
        let span = kw.span.merge(&body.span);
        Some(Stmt {
            kind: StmtKind::For { var, iter, body },
            span,
        })
    }

    fn parse_loop_max_stmt(&mut self) -> Option<Stmt> {
        let kw = self.expect(&TokenKind::Loop, "`loop`")?;
        if !self.eat(&TokenKind::Max) {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::LoopBound,
                    self.span(),
                    "`loop` requires an explicit upper bound: `loop max N { ... }`",
                )
                .with_hint("Specify a positive integer bound, e.g. `loop max 10 { ... }`."),
            );
            return None;
        }
        let max = match self.peek_kind().clone() {
            TokenKind::Int(n) => {
                self.advance();
                n
            }
            other => {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::LoopBound,
                        self.span(),
                        format!(
                            "Expected integer upper bound after `loop max`, found `{}`",
                            token_desc(&other)
                        ),
                    )
                    .with_expected("positive integer literal"),
                );
                return None;
            }
        };
        let body = self.parse_block()?;
        let span = kw.span.merge(&body.span);
        Some(Stmt {
            kind: StmtKind::LoopMax { max, body },
            span,
        })
    }

    fn parse_mock_stmt(&mut self) -> Option<Stmt> {
        let kw = self.expect(&TokenKind::Mock, "`mock`")?;
        if matches!(self.peek_kind(), TokenKind::Infer)
            && self.peek_at(1).is_some_and(|t| t.kind == TokenKind::LBrace)
        {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::Parse,
                    self.span(),
                    "Cannot mock `infer { ... }` directly; mock the LLM capability instead",
                )
                .with_hint("Use `mock llm.call(\"fast\") => Ok(...);` (or `\"reason\"`) inside `test`."),
            );
            return None;
        }
        let (namespace, _) = self.expect_keyword_or_ident_name("mock namespace")?;
        self.expect(&TokenKind::Dot, "`.`")?;
        let (action, _) = self.expect_keyword_or_ident_name("mock action")?;
        let args = if self.eat(&TokenKind::LParen) {
            let a = self.parse_call_args()?;
            self.expect(&TokenKind::RParen, "`)`")?;
            a
        } else {
            Vec::new()
        };
        self.expect(&TokenKind::FatArrow, "`=>`")?;
        let response = self.parse_expr(true)?;
        let semi = self.expect(&TokenKind::Semicolon, "`;`")?;
        Some(Stmt {
            kind: StmtKind::Mock {
                namespace,
                action,
                args,
                response,
            },
            span: kw.span.merge(&semi.span),
        })
    }

    fn parse_assert_stmt(&mut self) -> Option<Stmt> {
        let kw = self.expect(&TokenKind::Assert, "`assert`")?;
        self.expect(&TokenKind::LParen, "`(`")?;
        let cond = self.parse_expr(true)?;
        let message = if self.eat(&TokenKind::Comma) {
            Some(self.parse_expr(true)?)
        } else {
            None
        };
        self.expect(&TokenKind::RParen, "`)`")?;
        let semi = self.expect(&TokenKind::Semicolon, "`;`")?;
        Some(Stmt {
            kind: StmtKind::Assert { cond, message },
            span: kw.span.merge(&semi.span),
        })
    }

    fn parse_expr(&mut self, allow_record: bool) -> Option<Expr> {
        self.parse_or(allow_record)
    }

    fn parse_or(&mut self, allow_record: bool) -> Option<Expr> {
        let mut left = self.parse_and(allow_record)?;
        while self.eat(&TokenKind::OrOr) {
            let right = self.parse_and(allow_record)?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::Or,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_and(&mut self, allow_record: bool) -> Option<Expr> {
        let mut left = self.parse_equality(allow_record)?;
        while self.eat(&TokenKind::AndAnd) {
            let right = self.parse_equality(allow_record)?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op: BinaryOp::And,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_equality(&mut self, allow_record: bool) -> Option<Expr> {
        let mut left = self.parse_comparison(allow_record)?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::EqEq => BinaryOp::Eq,
                TokenKind::BangEq => BinaryOp::Ne,
                _ => break,
            };
            self.advance();
            let right = self.parse_comparison(allow_record)?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_comparison(&mut self, allow_record: bool) -> Option<Expr> {
        let mut left = self.parse_term(allow_record)?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Lt => BinaryOp::Lt,
                TokenKind::Le => BinaryOp::Le,
                TokenKind::Gt => BinaryOp::Gt,
                TokenKind::Ge => BinaryOp::Ge,
                _ => break,
            };
            self.advance();
            let right = self.parse_term(allow_record)?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_term(&mut self, allow_record: bool) -> Option<Expr> {
        let mut left = self.parse_factor(allow_record)?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Plus => BinaryOp::Add,
                TokenKind::Minus => BinaryOp::Sub,
                _ => break,
            };
            self.advance();
            let right = self.parse_factor(allow_record)?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_factor(&mut self, allow_record: bool) -> Option<Expr> {
        let mut left = self.parse_unary(allow_record)?;
        loop {
            let op = match self.peek_kind() {
                TokenKind::Star => BinaryOp::Mul,
                TokenKind::Slash => BinaryOp::Div,
                TokenKind::Percent => BinaryOp::Mod,
                _ => break,
            };
            self.advance();
            let right = self.parse_unary(allow_record)?;
            let span = left.span.merge(&right.span);
            left = Expr {
                kind: ExprKind::Binary {
                    op,
                    left: Box::new(left),
                    right: Box::new(right),
                },
                span,
            };
        }
        Some(left)
    }

    fn parse_unary(&mut self, allow_record: bool) -> Option<Expr> {
        match self.peek_kind() {
            TokenKind::Minus => {
                let op_tok = self.advance();
                let expr = self.parse_unary(allow_record)?;
                let span = op_tok.span.merge(&expr.span);
                Some(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Neg,
                        expr: Box::new(expr),
                    },
                    span,
                })
            }
            TokenKind::Bang => {
                let op_tok = self.advance();
                let expr = self.parse_unary(allow_record)?;
                let span = op_tok.span.merge(&expr.span);
                Some(Expr {
                    kind: ExprKind::Unary {
                        op: UnaryOp::Not,
                        expr: Box::new(expr),
                    },
                    span,
                })
            }
            _ => self.parse_postfix(allow_record),
        }
    }

    fn parse_postfix(&mut self, allow_record: bool) -> Option<Expr> {
        let mut expr = self.parse_primary(allow_record)?;
        loop {
            match self.peek_kind() {
                TokenKind::LParen => {
                    self.advance();
                    let args = self.parse_call_args()?;
                    let rp = self.expect(&TokenKind::RParen, "`)`")?;
                    let span = expr.span.merge(&rp.span);
                    expr = Expr {
                        kind: ExprKind::Call {
                            callee: Box::new(expr),
                            args,
                        },
                        span,
                    };
                }
                TokenKind::Dot => {
                    self.advance();
                    let (field, fspan) = self.expect_keyword_or_ident_name("field or method name")?;
                    let span = expr.span.merge(&fspan);
                    expr = Expr {
                        kind: ExprKind::FieldAccess {
                            object: Box::new(expr),
                            field,
                        },
                        span,
                    };
                }
                TokenKind::LBracket => {
                    self.advance();
                    let index = self.parse_expr(true)?;
                    let rb = self.expect(&TokenKind::RBracket, "`]`")?;
                    let span = expr.span.merge(&rb.span);
                    expr = Expr {
                        kind: ExprKind::Index {
                            object: Box::new(expr),
                            index: Box::new(index),
                        },
                        span,
                    };
                }
                TokenKind::Question => {
                    let q = self.advance();
                    let span = expr.span.merge(&q.span);
                    expr = Expr {
                        kind: ExprKind::Try(Box::new(expr)),
                        span,
                    };
                }
                _ => break,
            }
        }
        Some(expr)
    }

    fn parse_call_args(&mut self) -> Option<Vec<CallArg>> {
        let mut args = Vec::new();
        while !matches!(self.peek_kind(), TokenKind::RParen | TokenKind::Eof) {
            let is_named = matches!(self.peek_kind(), TokenKind::Ident(_))
                && self.peek_at(1).is_some_and(|t| t.kind == TokenKind::Colon);
            if is_named {
                let (name, nspan) = self.expect_ident("argument name")?;
                self.advance(); // ':'
                let value = self.parse_expr(true)?;
                let span = nspan.merge(&value.span);
                args.push(CallArg {
                    name: Some(name),
                    value,
                    span,
                });
            } else {
                let value = self.parse_expr(true)?;
                let span = value.span.clone();
                args.push(CallArg {
                    name: None,
                    value,
                    span,
                });
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        Some(args)
    }

    fn parse_primary(&mut self, allow_record: bool) -> Option<Expr> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Int(v) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Int(v),
                    span: tok.span,
                })
            }
            TokenKind::Float(v) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Float(v),
                    span: tok.span,
                })
            }
            TokenKind::True => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Bool(true),
                    span: tok.span,
                })
            }
            TokenKind::False => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::Bool(false),
                    span: tok.span,
                })
            }
            TokenKind::String(s) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::String(s),
                    span: tok.span,
                })
            }
            TokenKind::BytesSize(b) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::BytesSize(b),
                    span: tok.span,
                })
            }
            TokenKind::DurationMs(ms) => {
                self.advance();
                Some(Expr {
                    kind: ExprKind::DurationMs(ms),
                    span: tok.span,
                })
            }
            TokenKind::LParen => {
                self.advance();
                if self.eat(&TokenKind::RParen) {
                    let rp = self.tokens[self.pos.saturating_sub(1)].span.clone();
                    return Some(Expr {
                        kind: ExprKind::Unit,
                        span: tok.span.merge(&rp),
                    });
                }
                let inner = self.parse_expr(true)?;
                self.expect(&TokenKind::RParen, "`)`")?;
                Some(inner)
            }
            TokenKind::LBracket => {
                self.advance();
                let mut items = Vec::new();
                while !matches!(self.peek_kind(), TokenKind::RBracket | TokenKind::Eof) {
                    items.push(self.parse_expr(true)?);
                    if !self.eat(&TokenKind::Comma) {
                        break;
                    }
                }
                let rb = self.expect(&TokenKind::RBracket, "`]`")?;
                Some(Expr {
                    kind: ExprKind::List(items),
                    span: tok.span.merge(&rb.span),
                })
            }
            TokenKind::Match => self.parse_match_expr(),
            TokenKind::Infer => self.parse_infer_expr(),
            TokenKind::Forge => self.parse_forge_expr(),
            TokenKind::Return => {
                self.advance();
                let (val, end_span) = if matches!(
                    self.peek_kind(),
                    TokenKind::Comma | TokenKind::Semicolon | TokenKind::RBrace | TokenKind::Eof
                ) {
                    (None, tok.span.clone())
                } else {
                    let e = self.parse_expr(true)?;
                    let sp = e.span.clone();
                    (Some(Box::new(e)), sp)
                };
                Some(Expr {
                    kind: ExprKind::Return(val),
                    span: tok.span.merge(&end_span),
                })
            }
            TokenKind::LBrace => {
                let block = self.parse_block()?;
                let span = block.span.clone();
                Some(Expr {
                    kind: ExprKind::Block(block),
                    span,
                })
            }
            TokenKind::Ident(name) => {
                self.advance();
                // Enum variant: `EnumName::Variant` or `EnumName::Variant(expr)`
                if self.eat(&TokenKind::ColonColon) {
                    let (variant, vspan) = self.expect_ident("enum variant name")?;
                    let (payload, end_span) = if self.eat(&TokenKind::LParen) {
                        let p = self.parse_expr(true)?;
                        let rp = self.expect(&TokenKind::RParen, "`)`")?;
                        (Some(Box::new(p)), rp.span)
                    } else {
                        (None, vspan)
                    };
                    return Some(Expr {
                        kind: ExprKind::EnumVariant {
                            enum_name: name,
                            variant,
                            payload,
                        },
                        span: tok.span.merge(&end_span),
                    });
                }

                // Map literal: `Map { "k": v, ... }`
                if allow_record && name == "Map" && matches!(self.peek_kind(), TokenKind::LBrace) {
                    self.advance(); // '{'
                    let mut entries = Vec::new();
                    while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
                        let k = self.parse_expr(true)?;
                        self.expect(&TokenKind::Colon, "`:`")?;
                        let v = self.parse_expr(true)?;
                        entries.push((k, v));
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let rb = self.expect(&TokenKind::RBrace, "`}`")?;
                    return Some(Expr {
                        kind: ExprKind::Map(entries),
                        span: tok.span.merge(&rb.span),
                    });
                }

                // Record literal: `TypeName { field: expr, ... }`
                let is_upper = name.chars().next().is_some_and(|c| c.is_ascii_uppercase());
                if allow_record && is_upper && matches!(self.peek_kind(), TokenKind::LBrace) {
                    self.advance(); // '{'
                    let mut fields = Vec::new();
                    while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
                        let (fname, _) = self.expect_keyword_or_ident_name("field name")?;
                        self.expect(&TokenKind::Colon, "`:`")?;
                        let fval = self.parse_expr(true)?;
                        fields.push((fname, fval));
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    let rb = self.expect(&TokenKind::RBrace, "`}`")?;
                    return Some(Expr {
                        kind: ExprKind::RecordLit { name, fields },
                        span: tok.span.merge(&rb.span),
                    });
                }

                Some(Expr {
                    kind: ExprKind::Ident(name),
                    span: tok.span,
                })
            }
            other => {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::Parse,
                        tok.span,
                        format!("Expected expression, found `{}`", token_desc(&other)),
                    )
                    .with_expected("expression"),
                );
                None
            }
        }
    }

    fn parse_match_expr(&mut self) -> Option<Expr> {
        let kw = self.expect(&TokenKind::Match, "`match`")?;
        let scrutinee = self.parse_expr(false)?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut arms = Vec::new();
        while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
            let pattern = self.parse_pattern()?;
            self.expect(&TokenKind::FatArrow, "`=>`")?;
            let body = self.parse_expr(true)?;
            let span = pattern.span.merge(&body.span);
            arms.push(MatchArm {
                pattern,
                body,
                span,
            });
            self.eat(&TokenKind::Comma);
        }
        let rb = self.expect(&TokenKind::RBrace, "`}`")?;
        Some(Expr {
            kind: ExprKind::Match {
                scrutinee: Box::new(scrutinee),
                arms,
            },
            span: kw.span.merge(&rb.span),
        })
    }

    fn parse_pattern(&mut self) -> Option<Pattern> {
        let tok = self.peek().clone();
        match tok.kind {
            TokenKind::Int(v) => {
                self.advance();
                Some(Pattern {
                    kind: PatternKind::Int(v),
                    span: tok.span,
                })
            }
            TokenKind::True => {
                self.advance();
                Some(Pattern {
                    kind: PatternKind::Bool(true),
                    span: tok.span,
                })
            }
            TokenKind::False => {
                self.advance();
                Some(Pattern {
                    kind: PatternKind::Bool(false),
                    span: tok.span,
                })
            }
            TokenKind::String(s) => {
                self.advance();
                Some(Pattern {
                    kind: PatternKind::String(s),
                    span: tok.span,
                })
            }
            TokenKind::Ident(name) => {
                self.advance();
                if name == "_" {
                    return Some(Pattern {
                        kind: PatternKind::Wildcard,
                        span: tok.span,
                    });
                }
                if self.eat(&TokenKind::ColonColon) {
                    let (variant, vspan) = self.expect_ident("enum variant name")?;
                    let (inner, end_span) = if self.eat(&TokenKind::LParen) {
                        let sub = self.parse_pattern()?;
                        let rp = self.expect(&TokenKind::RParen, "`)`")?;
                        (Some(Box::new(sub)), rp.span)
                    } else {
                        (None, vspan)
                    };
                    return Some(Pattern {
                        kind: PatternKind::Variant {
                            enum_name: Some(name),
                            variant,
                            inner,
                        },
                        span: tok.span.merge(&end_span),
                    });
                }
                // Builtin variants: Ok(pat), Err(pat), Some(pat), None
                if matches!(name.as_str(), "Ok" | "Err" | "Some" | "None") {
                    let (inner, end_span) = if self.eat(&TokenKind::LParen) {
                        let sub = self.parse_pattern()?;
                        let rp = self.expect(&TokenKind::RParen, "`)`")?;
                        (Some(Box::new(sub)), rp.span)
                    } else {
                        (None, tok.span.clone())
                    };
                    return Some(Pattern {
                        kind: PatternKind::Variant {
                            enum_name: None,
                            variant: name,
                            inner,
                        },
                        span: tok.span.merge(&end_span),
                    });
                }
                Some(Pattern {
                    kind: PatternKind::Ident(name),
                    span: tok.span,
                })
            }
            other => {
                self.diags.push(Diagnostic::error(
                    ErrorCode::Parse,
                    tok.span,
                    format!("Expected match pattern, found `{}`", token_desc(&other)),
                ));
                None
            }
        }
    }

    fn parse_infer_expr(&mut self) -> Option<Expr> {
        let kw = self.expect(&TokenKind::Infer, "`infer`")?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut model = None;
        let mut system = None;
        let mut prompt = None;
        let mut input = None;
        let mut output = None;
        let mut retries = None;

        while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
            let (key, kspan) = self.expect_keyword_or_ident_name("infer field")?;
            self.expect(&TokenKind::Colon, "`:`")?;
            match key.as_str() {
                "model" => model = Some(Box::new(self.parse_expr(true)?)),
                "system" => system = Some(Box::new(self.parse_expr(true)?)),
                "prompt" => prompt = Some(Box::new(self.parse_expr(true)?)),
                "input" => input = Some(Box::new(self.parse_expr(true)?)),
                "output" => output = Some(self.parse_type_expr()?),
                "retries" => retries = Some(Box::new(self.parse_expr(true)?)),
                _ => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::Parse,
                            kspan,
                            format!("Unknown field `{key}` in `infer` block"),
                        )
                        .with_available(vec![
                            "model".into(),
                            "system".into(),
                            "prompt".into(),
                            "input".into(),
                            "output".into(),
                            "retries".into(),
                        ]),
                    );
                    let _ = self.parse_expr(true);
                }
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let rb = self.expect(&TokenKind::RBrace, "`}`")?;
        let span = kw.span.merge(&rb.span);

        let mut missing = Vec::new();
        if model.is_none() {
            missing.push("model");
        }
        if prompt.is_none() {
            missing.push("prompt");
        }
        if input.is_none() {
            missing.push("input");
        }
        if output.is_none() {
            missing.push("output");
        }
        if !missing.is_empty() {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::Parse,
                    span.clone(),
                    format!("Missing required fields in `infer` block: {}", missing.join(", ")),
                )
                .with_hint("Required fields are `model`, `prompt`, `input`, and `output`."),
            );
            return None;
        }

        Some(Expr {
            kind: ExprKind::Infer {
                model: model.unwrap(),
                system,
                prompt: prompt.unwrap(),
                input: input.unwrap(),
                output: output.unwrap(),
                retries,
            },
            span,
        })
    }

    fn parse_forge_expr(&mut self) -> Option<Expr> {
        let kw = self.expect(&TokenKind::Forge, "`forge`")?;
        self.expect(&TokenKind::LBrace, "`{`")?;
        let mut name = None;
        let mut source = None;
        let mut grant = Vec::new();
        let mut require_tests = None;

        while !matches!(self.peek_kind(), TokenKind::RBrace | TokenKind::Eof) {
            let (key, kspan) = self.expect_keyword_or_ident_name("forge field")?;
            self.expect(&TokenKind::Colon, "`:`")?;
            match key.as_str() {
                "name" => name = Some(Box::new(self.parse_expr(true)?)),
                "source" => source = Some(Box::new(self.parse_expr(true)?)),
                "grant" => {
                    self.expect(&TokenKind::LBracket, "`[`")?;
                    while !matches!(self.peek_kind(), TokenKind::RBracket | TokenKind::Eof) {
                        if let Some(cap) = self.parse_cap_expr() {
                            grant.push(cap);
                        } else {
                            break;
                        }
                        if !self.eat(&TokenKind::Comma) {
                            break;
                        }
                    }
                    self.expect(&TokenKind::RBracket, "`]`")?;
                }
                "require_tests" => require_tests = Some(Box::new(self.parse_expr(true)?)),
                _ => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::Parse,
                            kspan,
                            format!("Unknown field `{key}` in `forge` block"),
                        )
                        .with_available(vec![
                            "name".into(),
                            "source".into(),
                            "grant".into(),
                            "require_tests".into(),
                        ]),
                    );
                    let _ = self.parse_expr(true);
                }
            }
            if !self.eat(&TokenKind::Comma) {
                break;
            }
        }
        let rb = self.expect(&TokenKind::RBrace, "`}`")?;
        let span = kw.span.merge(&rb.span);

        if name.is_none() || source.is_none() {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::Parse,
                    span.clone(),
                    "`forge` block requires `name` and `source` fields",
                )
                .with_hint("Provide `name: \"...\"`, `source: code_str`, and `grant: [...]`."),
            );
            return None;
        }

        Some(Expr {
            kind: ExprKind::Forge {
                name: name.unwrap(),
                source: source.unwrap(),
                grant,
                require_tests,
            },
            span,
        })
    }
}

fn token_desc(kind: &TokenKind) -> String {
    match kind {
        TokenKind::Use => "use".into(),
        TokenKind::Type => "type".into(),
        TokenKind::Enum => "enum".into(),
        TokenKind::Pure => "pure".into(),
        TokenKind::Fn => "fn".into(),
        TokenKind::Tool => "tool".into(),
        TokenKind::Workflow => "workflow".into(),
        TokenKind::Test => "test".into(),
        TokenKind::Requires => "requires".into(),
        TokenKind::Budget => "budget".into(),
        TokenKind::Ensures => "ensures".into(),
        TokenKind::Let => "let".into(),
        TokenKind::Mut => "mut".into(),
        TokenKind::If => "if".into(),
        TokenKind::Else => "else".into(),
        TokenKind::Match => "match".into(),
        TokenKind::For => "for".into(),
        TokenKind::In => "in".into(),
        TokenKind::Loop => "loop".into(),
        TokenKind::Max => "max".into(),
        TokenKind::Break => "break".into(),
        TokenKind::Continue => "continue".into(),
        TokenKind::Return => "return".into(),
        TokenKind::Infer => "infer".into(),
        TokenKind::Forge => "forge".into(),
        TokenKind::Mock => "mock".into(),
        TokenKind::Assert => "assert".into(),
        TokenKind::True => "true".into(),
        TokenKind::False => "false".into(),
        TokenKind::Ident(s) => s.clone(),
        TokenKind::Int(v) => v.to_string(),
        TokenKind::Float(v) => v.to_string(),
        TokenKind::BytesSize(b) => format!("{b}B"),
        TokenKind::DurationMs(ms) => format!("{ms}ms"),
        TokenKind::String(_) => "string literal".into(),
        TokenKind::LParen => "(".into(),
        TokenKind::RParen => ")".into(),
        TokenKind::LBrace => "{".into(),
        TokenKind::RBrace => "}".into(),
        TokenKind::LBracket => "[".into(),
        TokenKind::RBracket => "]".into(),
        TokenKind::Comma => ",".into(),
        TokenKind::Colon => ":".into(),
        TokenKind::ColonColon => "::".into(),
        TokenKind::Semicolon => ";".into(),
        TokenKind::Dot => ".".into(),
        TokenKind::Pipe => "|".into(),
        TokenKind::Question => "?".into(),
        TokenKind::Arrow => "->".into(),
        TokenKind::FatArrow => "=>".into(),
        TokenKind::Eq => "=".into(),
        TokenKind::EqEq => "==".into(),
        TokenKind::Bang => "!".into(),
        TokenKind::BangEq => "!=".into(),
        TokenKind::Lt => "<".into(),
        TokenKind::Le => "<=".into(),
        TokenKind::Gt => ">".into(),
        TokenKind::Ge => ">=".into(),
        TokenKind::AndAnd => "&&".into(),
        TokenKind::OrOr => "||".into(),
        TokenKind::Plus => "+".into(),
        TokenKind::Minus => "-".into(),
        TokenKind::Star => "*".into(),
        TokenKind::Slash => "/".into(),
        TokenKind::Percent => "%".into(),
        TokenKind::Eof => "EOF".into(),
    }
}
