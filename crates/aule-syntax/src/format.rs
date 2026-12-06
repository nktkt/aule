use crate::ast::*;

/// Renders an AST into canonical Aule formatting.
pub fn format_module(module: &Module) -> String {
    let mut f = Formatter {
        out: String::new(),
        indent: 0,
    };
    for (idx, item) in module.items.iter().enumerate() {
        if idx > 0 {
            f.out.push('\n');
        }
        f.fmt_item(item);
        f.out.push('\n');
    }
    f.out
}

struct Formatter {
    out: String,
    indent: usize,
}

impl Formatter {
    fn push_indent(&mut self) {
        for _ in 0..self.indent {
            self.out.push_str("  ");
        }
    }

    fn fmt_item(&mut self, item: &Item) {
        match item {
            Item::Use(u) => {
                self.out.push_str(&format!("use {};", u.module_name));
            }
            Item::Type(t) => {
                self.out.push_str(&format!("type {} {{\n", t.name));
                self.indent += 1;
                for field in &t.fields {
                    self.push_indent();
                    self.out.push_str(&format!("{}: {},\n", field.name, fmt_type(&field.ty)));
                }
                self.indent -= 1;
                self.out.push('}');
            }
            Item::Enum(e) => {
                self.out.push_str(&format!("enum {} {{\n", e.name));
                self.indent += 1;
                for v in &e.variants {
                    self.push_indent();
                    if let Some(p) = &v.payload {
                        self.out.push_str(&format!("{}({}),\n", v.name, fmt_type(p)));
                    } else {
                        self.out.push_str(&format!("{},\n", v.name));
                    }
                }
                self.indent -= 1;
                self.out.push('}');
            }
            Item::Fn(func) => {
                let prefix = match func.kind {
                    FnKind::Pure => "pure fn",
                    FnKind::Tool => "tool",
                    FnKind::Workflow => "workflow",
                };
                let params: Vec<String> = func
                    .params
                    .iter()
                    .map(|p| format!("{}: {}", p.name, fmt_type(&p.ty)))
                    .collect();
                self.out.push_str(&format!(
                    "{prefix} {}({}) -> {}",
                    func.name,
                    params.join(", "),
                    fmt_type(&func.ret_type)
                ));
                if !func.requires.is_empty() {
                    let caps: Vec<String> = func.requires.iter().map(fmt_cap).collect();
                    self.out
                        .push_str(&format!("\n  requires [{}]", caps.join(", ")));
                }
                if let Some(b) = &func.budget {
                    let entries: Vec<String> = b
                        .entries
                        .iter()
                        .map(|e| format!("{}: {}", e.key, fmt_expr(&e.value, 0)))
                        .collect();
                    self.out
                        .push_str(&format!("\n  budget   {{ {} }}", entries.join(", ")));
                }
                if let Some(e) = &func.ensures {
                    self.out.push_str(&format!(
                        "\n  ensures  |{}| {}",
                        e.param,
                        fmt_expr(&e.expr, 0)
                    ));
                }
                if !func.requires.is_empty() || func.budget.is_some() || func.ensures.is_some() {
                    self.out.push('\n');
                } else {
                    self.out.push(' ');
                }
                self.fmt_block(&func.body);
            }
            Item::Test(t) => {
                self.out
                    .push_str(&format!("test {} ", escape_string(&t.name)));
                self.fmt_block(&t.body);
            }
        }
    }

    fn fmt_block(&mut self, block: &Block) {
        self.out.push_str("{\n");
        self.indent += 1;
        for stmt in &block.stmts {
            self.push_indent();
            self.fmt_stmt(stmt);
            self.out.push('\n');
        }
        self.indent -= 1;
        self.push_indent();
        self.out.push('}');
    }

    fn fmt_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let {
                name,
                mutable,
                ty,
                value,
            } => {
                self.out.push_str("let ");
                if *mutable {
                    self.out.push_str("mut ");
                }
                self.out.push_str(name);
                if let Some(t) = ty {
                    self.out.push_str(&format!(": {}", fmt_type(t)));
                }
                self.out
                    .push_str(&format!(" = {};", fmt_expr(value, self.indent)));
            }
            StmtKind::Assign { name, value } => {
                self.out
                    .push_str(&format!("{name} = {};", fmt_expr(value, self.indent)));
            }
            StmtKind::Return(val) => {
                if let Some(v) = val {
                    self.out
                        .push_str(&format!("return {};", fmt_expr(v, self.indent)));
                } else {
                    self.out.push_str("return;");
                }
            }
            StmtKind::If {
                cond,
                then_block,
                else_branch,
            } => {
                self.out
                    .push_str(&format!("if {} ", fmt_expr(cond, self.indent)));
                self.fmt_block(then_block);
                if let Some(eb) = else_branch {
                    self.out.push_str(" else ");
                    match eb {
                        ElseBranch::Block(b) => self.fmt_block(b),
                        ElseBranch::If(s) => self.fmt_stmt(s),
                    }
                }
            }
            StmtKind::For { var, iter, body } => {
                self.out
                    .push_str(&format!("for {var} in {} ", fmt_expr(iter, self.indent)));
                self.fmt_block(body);
            }
            StmtKind::LoopMax { max, body } => {
                self.out.push_str(&format!("loop max {max} "));
                self.fmt_block(body);
            }
            StmtKind::Break => self.out.push_str("break;"),
            StmtKind::Continue => self.out.push_str("continue;"),
            StmtKind::Mock {
                namespace,
                action,
                args,
                response,
            } => {
                let a: Vec<String> = args.iter().map(|arg| fmt_call_arg(arg, self.indent)).collect();
                self.out.push_str(&format!(
                    "mock {namespace}.{action}({}) => {};",
                    a.join(", "),
                    fmt_expr(response, self.indent)
                ));
            }
            StmtKind::Assert { cond, message } => {
                if let Some(msg) = message {
                    self.out.push_str(&format!(
                        "assert({}, {});",
                        fmt_expr(cond, self.indent),
                        fmt_expr(msg, self.indent)
                    ));
                } else {
                    self.out
                        .push_str(&format!("assert({});", fmt_expr(cond, self.indent)));
                }
            }
            StmtKind::Expr(e) => {
                let s = fmt_expr(e, self.indent);
                self.out.push_str(&s);
                if !matches!(e.kind, ExprKind::Match { .. } | ExprKind::Block(_)) {
                    self.out.push(';');
                }
            }
        }
    }
}

pub fn fmt_type(ty: &TypeExpr) -> String {
    if ty.args.is_empty() {
        ty.name.clone()
    } else {
        let a: Vec<String> = ty.args.iter().map(fmt_type).collect();
        format!("{}<{}>", ty.name, a.join(", "))
    }
}

pub fn fmt_cap(cap: &CapExpr) -> String {
    if let Some(arg) = &cap.arg {
        format!("{}.{}({})", cap.namespace, cap.action, fmt_expr(arg, 0))
    } else {
        format!("{}.{}", cap.namespace, cap.action)
    }
}

fn fmt_call_arg(arg: &CallArg, indent: usize) -> String {
    if let Some(name) = &arg.name {
        format!("{name}: {}", fmt_expr(&arg.value, indent))
    } else {
        fmt_expr(&arg.value, indent)
    }
}

fn fmt_bytes(b: u64) -> String {
    if b > 0 && b % (1024 * 1024 * 1024) == 0 {
        format!("{}GB", b / (1024 * 1024 * 1024))
    } else if b > 0 && b % (1024 * 1024) == 0 {
        format!("{}MB", b / (1024 * 1024))
    } else if b > 0 && b % 1024 == 0 {
        format!("{}KB", b / 1024)
    } else {
        format!("{b}B")
    }
}

fn fmt_duration(ms: u64) -> String {
    if ms > 0 && ms % 3_600_000 == 0 {
        format!("{}h", ms / 3_600_000)
    } else if ms > 0 && ms % 60_000 == 0 {
        format!("{}m", ms / 60_000)
    } else if ms > 0 && ms % 1000 == 0 {
        format!("{}s", ms / 1000)
    } else {
        format!("{ms}ms")
    }
}

fn escape_string(s: &str) -> String {
    let mut out = String::from("\"");
    for ch in s.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn fmt_expr(expr: &Expr, indent: usize) -> String {
    match &expr.kind {
        ExprKind::Int(v) => v.to_string(),
        ExprKind::Float(v) => v.to_string(),
        ExprKind::Bool(b) => b.to_string(),
        ExprKind::String(s) => escape_string(s),
        ExprKind::BytesSize(b) => fmt_bytes(*b),
        ExprKind::DurationMs(ms) => fmt_duration(*ms),
        ExprKind::Unit => "()".into(),
        ExprKind::Ident(s) => s.clone(),
        ExprKind::EnumVariant {
            enum_name,
            variant,
            payload,
        } => {
            if let Some(p) = payload {
                format!("{enum_name}::{variant}({})", fmt_expr(p, indent))
            } else {
                format!("{enum_name}::{variant}")
            }
        }
        ExprKind::List(items) => {
            let s: Vec<String> = items.iter().map(|i| fmt_expr(i, indent)).collect();
            format!("[{}]", s.join(", "))
        }
        ExprKind::Map(entries) => {
            let s: Vec<String> = entries
                .iter()
                .map(|(k, v)| format!("{}: {}", fmt_expr(k, indent), fmt_expr(v, indent)))
                .collect();
            format!("Map {{ {} }}", s.join(", "))
        }
        ExprKind::RecordLit { name, fields } => {
            let s: Vec<String> = fields
                .iter()
                .map(|(k, v)| format!("{k}: {}", fmt_expr(v, indent)))
                .collect();
            format!("{name} {{ {} }}", s.join(", "))
        }
        ExprKind::Call { callee, args } => {
            let s: Vec<String> = args.iter().map(|a| fmt_call_arg(a, indent)).collect();
            format!("{}({})", fmt_expr(callee, indent), s.join(", "))
        }
        ExprKind::FieldAccess { object, field } => {
            format!("{}.{field}", fmt_expr(object, indent))
        }
        ExprKind::Index { object, index } => {
            format!("{}[{}]", fmt_expr(object, indent), fmt_expr(index, indent))
        }
        ExprKind::Unary { op, expr } => {
            let sym = match op {
                UnaryOp::Neg => "-",
                UnaryOp::Not => "!",
            };
            let inner = match expr.kind {
                ExprKind::Binary { .. } => format!("({})", fmt_expr(expr, indent)),
                _ => fmt_expr(expr, indent),
            };
            format!("{sym}{inner}")
        }
        ExprKind::Binary { op, left, right } => {
            let sym = match op {
                BinaryOp::Add => "+",
                BinaryOp::Sub => "-",
                BinaryOp::Mul => "*",
                BinaryOp::Div => "/",
                BinaryOp::Mod => "%",
                BinaryOp::Eq => "==",
                BinaryOp::Ne => "!=",
                BinaryOp::Lt => "<",
                BinaryOp::Le => "<=",
                BinaryOp::Gt => ">",
                BinaryOp::Ge => ">=",
                BinaryOp::And => "&&",
                BinaryOp::Or => "||",
            };
            let prec = bin_prec(*op);
            let l_str = match &left.kind {
                ExprKind::Binary { op: lop, .. } if bin_prec(*lop) < prec => {
                    format!("({})", fmt_expr(left, indent))
                }
                _ => fmt_expr(left, indent),
            };
            let r_str = match &right.kind {
                ExprKind::Binary { op: rop, .. } if bin_prec(*rop) <= prec => {
                    format!("({})", fmt_expr(right, indent))
                }
                _ => fmt_expr(right, indent),
            };
            format!("{l_str} {sym} {r_str}")
        }
        ExprKind::Try(inner) => format!("{}?", fmt_expr(inner, indent)),
        ExprKind::Match { scrutinee, arms } => {
            let pad = "  ".repeat(indent);
            let inner_pad = "  ".repeat(indent + 1);
            let mut out = format!("match {} {{\n", fmt_expr(scrutinee, indent));
            for arm in arms {
                out.push_str(&format!(
                    "{inner_pad}{} => {},\n",
                    fmt_pattern(&arm.pattern),
                    fmt_expr(&arm.body, indent + 1)
                ));
            }
            out.push_str(&format!("{pad}}}"));
            out
        }
        ExprKind::Infer {
            model,
            system,
            prompt,
            input,
            output,
            retries,
        } => {
            let pad = "  ".repeat(indent);
            let inner_pad = "  ".repeat(indent + 1);
            let mut out = String::from("infer {\n");
            out.push_str(&format!("{inner_pad}model: {},\n", fmt_expr(model, indent + 1)));
            if let Some(sys) = system {
                out.push_str(&format!("{inner_pad}system: {},\n", fmt_expr(sys, indent + 1)));
            }
            out.push_str(&format!("{inner_pad}prompt: {},\n", fmt_expr(prompt, indent + 1)));
            out.push_str(&format!("{inner_pad}input: {},\n", fmt_expr(input, indent + 1)));
            out.push_str(&format!("{inner_pad}output: {},\n", fmt_type(output)));
            if let Some(r) = retries {
                out.push_str(&format!("{inner_pad}retries: {},\n", fmt_expr(r, indent + 1)));
            }
            out.push_str(&format!("{pad}}}"));
            out
        }
        ExprKind::Forge {
            name,
            source,
            grant,
            require_tests,
        } => {
            let pad = "  ".repeat(indent);
            let inner_pad = "  ".repeat(indent + 1);
            let caps: Vec<String> = grant.iter().map(fmt_cap).collect();
            let mut out = String::from("forge {\n");
            out.push_str(&format!("{inner_pad}name: {},\n", fmt_expr(name, indent + 1)));
            out.push_str(&format!("{inner_pad}source: {},\n", fmt_expr(source, indent + 1)));
            out.push_str(&format!("{inner_pad}grant: [{}],\n", caps.join(", ")));
            if let Some(rt) = require_tests {
                out.push_str(&format!(
                    "{inner_pad}require_tests: {},\n",
                    fmt_expr(rt, indent + 1)
                ));
            }
            out.push_str(&format!("{pad}}}"));
            out
        }
        ExprKind::Return(val) => match val {
            Some(v) => format!("return {}", fmt_expr(v, indent)),
            None => "return".into(),
        },
        ExprKind::Block(b) => {
            let mut f = Formatter {
                out: String::new(),
                indent,
            };
            f.fmt_block(b);
            f.out
        }
    }
}

fn bin_prec(op: BinaryOp) -> u8 {
    match op {
        BinaryOp::Or => 1,
        BinaryOp::And => 2,
        BinaryOp::Eq | BinaryOp::Ne => 3,
        BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => 4,
        BinaryOp::Add | BinaryOp::Sub => 5,
        BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => 6,
    }
}

fn fmt_pattern(pat: &Pattern) -> String {
    match &pat.kind {
        PatternKind::Wildcard => "_".into(),
        PatternKind::Ident(s) => s.clone(),
        PatternKind::Int(v) => v.to_string(),
        PatternKind::Bool(b) => b.to_string(),
        PatternKind::String(s) => escape_string(s),
        PatternKind::Variant {
            enum_name,
            variant,
            inner,
        } => {
            let head = if let Some(e) = enum_name {
                format!("{e}::{variant}")
            } else {
                variant.clone()
            };
            if let Some(sub) = inner {
                format!("{head}({})", fmt_pattern(sub))
            } else {
                head
            }
        }
    }
}
