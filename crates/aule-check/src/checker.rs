use crate::types::*;
use aule_diag::{Diagnostic, DiagnosticBag, ErrorCode, Span};
use aule_syntax::*;
use std::collections::{BTreeMap, HashSet};

#[derive(Debug, Clone)]
pub struct CheckedModule {
    pub module: Module,
    pub type_defs: BTreeMap<String, UserTypeDef>,
    pub fn_sigs: BTreeMap<String, FnSig>,
    pub manifest: ModuleManifest,
}

pub fn check_module(module: &Module) -> (CheckedModule, DiagnosticBag) {
    let mut checker = Checker::new(module);
    checker.run();
    let manifest = checker.build_manifest();
    (
        CheckedModule {
            module: module.clone(),
            type_defs: checker.type_defs,
            fn_sigs: checker.fn_sigs,
            manifest,
        },
        checker.diags,
    )
}

#[derive(Debug, Clone)]
struct LocalVar {
    ty: Type,
    mutable: bool,
}

#[derive(Debug, Clone)]
struct FnContext {
    kind: FnKind,
    name: String,
    param_names: Vec<String>,
    ret_type: Type,
    declared_caps: Vec<CapSpec>,
    in_test: bool,
    in_loop: bool,
    in_ensures: bool,
}

struct Checker<'a> {
    module: &'a Module,
    type_defs: BTreeMap<String, UserTypeDef>,
    fn_sigs: BTreeMap<String, FnSig>,
    diags: DiagnosticBag,
}

impl<'a> Checker<'a> {
    fn new(module: &'a Module) -> Self {
        let mut type_defs = BTreeMap::new();
        // Built-in record types
        let mut http_resp = BTreeMap::new();
        http_resp.insert("status".into(), Type::Int);
        http_resp.insert("body".into(), Type::String);
        type_defs.insert("HttpResponse".into(), UserTypeDef::Record(http_resp));

        let mut forge_art = BTreeMap::new();
        forge_art.insert("name".into(), Type::String);
        forge_art.insert("passed_tests".into(), Type::Int);
        forge_art.insert("capabilities".into(), Type::List(Box::new(Type::String)));
        type_defs.insert("ForgeArtifact".into(), UserTypeDef::Record(forge_art));

        Self {
            module,
            type_defs,
            fn_sigs: BTreeMap::new(),
            diags: DiagnosticBag::new(),
        }
    }

    fn run(&mut self) {
        // Pass 1a: Register all type & enum names so mutual references resolve cleanly.
        for item in &self.module.items {
            match item {
                Item::Type(t) => {
                    if self.type_defs.contains_key(&t.name) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::DuplicateDecl,
                            t.span.clone(),
                            format!("Duplicate type declaration `{}`", t.name),
                        ));
                    } else {
                        self.type_defs
                            .insert(t.name.clone(), UserTypeDef::Record(BTreeMap::new()));
                    }
                }
                Item::Enum(e) => {
                    if self.type_defs.contains_key(&e.name) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::DuplicateDecl,
                            e.span.clone(),
                            format!("Duplicate enum declaration `{}`", e.name),
                        ));
                    } else {
                        self.type_defs
                            .insert(e.name.clone(), UserTypeDef::Enum(BTreeMap::new()));
                    }
                }
                _ => {}
            }
        }

        // Pass 1b: Resolve fields and variant payloads.
        for item in &self.module.items {
            match item {
                Item::Type(t) => {
                    let mut fields = BTreeMap::new();
                    for f in &t.fields {
                        if fields.contains_key(&f.name) {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::DuplicateDecl,
                                f.span.clone(),
                                format!("Duplicate field `{}` in type `{}`", f.name, t.name),
                            ));
                            continue;
                        }
                        match Type::from_ast(&f.ty, &self.type_defs) {
                            Ok(ty) => {
                                fields.insert(f.name.clone(), ty);
                            }
                            Err(msg) => {
                                self.diags.push(Diagnostic::error(
                                    ErrorCode::TypeMismatch,
                                    f.ty.span.clone(),
                                    msg,
                                ));
                                fields.insert(f.name.clone(), Type::Error);
                            }
                        }
                    }
                    self.type_defs
                        .insert(t.name.clone(), UserTypeDef::Record(fields));
                }
                Item::Enum(e) => {
                    let mut variants = BTreeMap::new();
                    for v in &e.variants {
                        if variants.contains_key(&v.name) {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::DuplicateDecl,
                                v.span.clone(),
                                format!("Duplicate variant `{}` in enum `{}`", v.name, e.name),
                            ));
                            continue;
                        }
                        let payload = match &v.payload {
                            None => None,
                            Some(pty) => match Type::from_ast(pty, &self.type_defs) {
                                Ok(t) => Some(t),
                                Err(msg) => {
                                    self.diags.push(Diagnostic::error(
                                        ErrorCode::TypeMismatch,
                                        pty.span.clone(),
                                        msg,
                                    ));
                                    Some(Type::Error)
                                }
                            },
                        };
                        variants.insert(v.name.clone(), payload);
                    }
                    self.type_defs
                        .insert(e.name.clone(), UserTypeDef::Enum(variants));
                }
                _ => {}
            }
        }

        // Pass 1c: Register all function signatures.
        for item in &self.module.items {
            if let Item::Fn(f) = item {
                if self.fn_sigs.contains_key(&f.name) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::DuplicateDecl,
                        f.span.clone(),
                        format!("Duplicate function declaration `{}`", f.name),
                    ));
                    continue;
                }
                let sig = self.build_fn_sig(f);
                self.fn_sigs.insert(f.name.clone(), sig);
            }
        }

        // Pass 2: Check all function bodies and tests.
        for item in &self.module.items {
            match item {
                Item::Fn(f) => self.check_fn(f),
                Item::Test(t) => self.check_test(t),
                _ => {}
            }
        }
    }

    fn build_fn_sig(&mut self, f: &FnDecl) -> FnSig {
        let mut params = Vec::new();
        let mut param_names = Vec::new();
        for p in &f.params {
            if param_names.contains(&p.name) {
                self.diags.push(Diagnostic::error(
                    ErrorCode::DuplicateDecl,
                    p.span.clone(),
                    format!("Duplicate parameter `{}` in `{}`", p.name, f.name),
                ));
            }
            let ty = match Type::from_ast(&p.ty, &self.type_defs) {
                Ok(t) => t,
                Err(msg) => {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        p.ty.span.clone(),
                        msg,
                    ));
                    Type::Error
                }
            };
            param_names.push(p.name.clone());
            params.push((p.name.clone(), ty));
        }

        let ret = match Type::from_ast(&f.ret_type, &self.type_defs) {
            Ok(t) => t,
            Err(msg) => {
                self.diags.push(Diagnostic::error(
                    ErrorCode::TypeMismatch,
                    f.ret_type.span.clone(),
                    msg,
                ));
                Type::Error
            }
        };

        // Effect tier checks on declaration clauses
        if f.kind == FnKind::Pure {
            if !f.requires.is_empty() {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::EffectViolation,
                        f.requires[0].span.clone(),
                        format!(
                            "`pure fn {}` cannot declare `requires [...]` capabilities",
                            f.name
                        ),
                    )
                    .with_hint("Change `pure fn` to `tool` or `workflow` if capabilities are needed."),
                );
            }
            if let Some(b) = &f.budget {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::EffectViolation,
                        b.span.clone(),
                        format!("`pure fn {}` cannot declare `budget`", f.name),
                    )
                    .with_hint("Remove `budget` from `pure fn`, or promote to `tool`/`workflow`."),
                );
            }
        } else if f.budget.is_none() {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::BudgetRequired,
                    f.span.clone(),
                    format!(
                        "`{} {}` must declare an explicit `budget {{ ... }}` block",
                        fn_kind_label(f.kind),
                        f.name
                    ),
                )
                .with_hint("Add e.g. `budget { steps: 50_000, mem: 16MB }` before the body."),
            );
        }

        let mut requires = Vec::new();
        for cap in &f.requires {
            self.validate_cap_expr(cap, f.kind, &param_names);
            requires.push(CapSpec::from_ast(cap, &param_names));
        }

        let budget = self.parse_budget(f.kind, f.budget.as_ref());

        FnSig {
            kind: f.kind,
            name: f.name.clone(),
            params,
            ret,
            requires,
            budget,
            has_ensures: f.ensures.is_some(),
        }
    }

    fn validate_cap_expr(&mut self, cap: &CapExpr, kind: FnKind, _param_names: &[String]) {
        let key = cap.key();
        let valid_caps = [
            "fs.read",
            "fs.write",
            "http.request",
            "llm.call",
            "forge.compile",
            "forge.promote",
            "secret.use",
            "sys.clock",
            "kv.read",
            "kv.write",
            "macos.notify",
            "macos.spotlight",
            "macos.keychain",
            "macos.clipboard_read",
            "macos.clipboard_write",
        ];
        if !valid_caps.contains(&key.as_str()) {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::UnknownIdent,
                    cap.span.clone(),
                    format!("Unknown capability `{key}`"),
                )
                .with_available(valid_caps.iter().map(|s| s.to_string()).collect()),
            );
            return;
        }
        if kind == FnKind::Tool && matches!(key.as_str(), "llm.call" | "forge.compile" | "forge.promote") {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::EffectViolation,
                    cap.span.clone(),
                    format!(
                        "`tool` cannot require `{key}`; LLM inference and forging are restricted to `workflow`"
                    ),
                )
                .with_hint("Promote this `tool` to a `workflow`."),
            );
        }
    }

    fn parse_budget(&mut self, kind: FnKind, spec: Option<&BudgetSpec>) -> Budget {
        let mut budget = Budget::default_for(kind);
        let Some(spec) = spec else {
            return budget;
        };
        if spec.entries.is_empty() {
            self.diags.push(Diagnostic::error(
                ErrorCode::BudgetInvalid,
                spec.span.clone(),
                "`budget` block must specify at least one resource limit",
            ));
            return budget;
        }
        for entry in &spec.entries {
            match entry.key.as_str() {
                "steps" => match entry.value.kind {
                    ExprKind::Int(v) if v > 0 => budget.steps = v as u64,
                    _ => self.diags.push(
                        Diagnostic::error(
                            ErrorCode::BudgetInvalid,
                            entry.span.clone(),
                            "`budget.steps` must be a positive integer",
                        )
                        .with_expected("positive Int"),
                    ),
                },
                "mem" => match entry.value.kind {
                    ExprKind::BytesSize(b) if b > 0 => budget.mem_bytes = b,
                    ExprKind::Int(v) if v > 0 => budget.mem_bytes = v as u64,
                    _ => self.diags.push(
                        Diagnostic::error(
                            ErrorCode::BudgetInvalid,
                            entry.span.clone(),
                            "`budget.mem` must be a positive size literal (e.g. `16MB`)",
                        )
                        .with_expected("positive size literal"),
                    ),
                },
                "time" => match entry.value.kind {
                    ExprKind::DurationMs(ms) if ms > 0 => budget.time_ms = ms,
                    _ => self.diags.push(
                        Diagnostic::error(
                            ErrorCode::BudgetInvalid,
                            entry.span.clone(),
                            "`budget.time` must be a positive duration literal (e.g. `60s`)",
                        )
                        .with_expected("positive Duration literal"),
                    ),
                },
                "llm_calls" => match entry.value.kind {
                    ExprKind::Int(v) if v >= 0 => {
                        if kind == FnKind::Tool && v > 0 {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::EffectViolation,
                                entry.span.clone(),
                                "`tool` cannot allocate `llm_calls` budget; use `workflow`",
                            ));
                        } else {
                            budget.llm_calls = v as u64;
                        }
                    }
                    _ => self.diags.push(Diagnostic::error(
                        ErrorCode::BudgetInvalid,
                        entry.span.clone(),
                        "`budget.llm_calls` must be a non-negative integer",
                    )),
                },
                "tokens" => match entry.value.kind {
                    ExprKind::Int(v) if v >= 0 => budget.tokens = v as u64,
                    _ => self.diags.push(Diagnostic::error(
                        ErrorCode::BudgetInvalid,
                        entry.span.clone(),
                        "`budget.tokens` must be a non-negative integer",
                    )),
                },
                other => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::BudgetInvalid,
                            entry.span.clone(),
                            format!("Unknown budget resource `{other}`"),
                        )
                        .with_available(vec![
                            "steps".into(),
                            "mem".into(),
                            "time".into(),
                            "llm_calls".into(),
                            "tokens".into(),
                        ]),
                    );
                }
            }
        }
        budget
    }

    fn check_fn(&mut self, f: &FnDecl) {
        let Some(sig) = self.fn_sigs.get(&f.name).cloned() else {
            return;
        };
        let mut scopes = vec![BTreeMap::new()];
        for (pname, pty) in &sig.params {
            scopes[0].insert(
                pname.clone(),
                LocalVar {
                    ty: pty.clone(),
                    mutable: false,
                },
            );
        }

        let ctx = FnContext {
            kind: f.kind,
            name: f.name.clone(),
            param_names: sig.params.iter().map(|(n, _)| n.clone()).collect(),
            ret_type: sig.ret.clone(),
            declared_caps: sig.requires.clone(),
            in_test: false,
            in_loop: false,
            in_ensures: false,
        };

        // Check ensures clause (evaluated in pure mode against unwrapped return value)
        if let Some(ens) = &f.ensures {
            let bound_ty = match &sig.ret {
                Type::Result(ok, _) => (**ok).clone(),
                other => other.clone(),
            };
            let mut ens_scopes = scopes.clone();
            ens_scopes.push(BTreeMap::new());
            ens_scopes.last_mut().unwrap().insert(
                ens.param.clone(),
                LocalVar {
                    ty: bound_ty,
                    mutable: false,
                },
            );
            let ens_ctx = FnContext {
                kind: FnKind::Pure,
                name: format!("{}::ensures", f.name),
                param_names: ctx.param_names.clone(),
                ret_type: Type::Bool,
                declared_caps: Vec::new(),
                in_test: false,
                in_loop: false,
                in_ensures: true,
            };
            let ty = self.check_expr(&ens.expr, Some(&Type::Bool), &mut ens_scopes, &ens_ctx);
            if !ty.is_compatible(&Type::Bool) {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        ens.expr.span.clone(),
                        format!("`ensures` predicate must evaluate to `Bool`, found `{ty}`"),
                    )
                    .with_expected("Bool")
                    .with_found(ty.to_string()),
                );
            }
        }

        let returns = self.check_fn_body(&f.body, &mut scopes, &ctx);
        if sig.ret != Type::Unit && sig.ret != Type::Error && !returns {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::InvalidReturn,
                    f.body.span.clone(),
                    format!(
                        "Function `{}` does not guarantee a `return` on all paths (expected `{}`)",
                        f.name, sig.ret
                    ),
                )
                .with_hint("End the function with `return <expr>;` on all control-flow paths."),
            );
        }
    }

    fn check_fn_body(
        &mut self,
        block: &Block,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) -> bool {
        scopes.push(BTreeMap::new());
        let mut definitely_returns = false;
        let len = block.stmts.len();
        for (idx, stmt) in block.stmts.iter().enumerate() {
            let is_last = idx + 1 == len;
            if is_last && !definitely_returns && ctx.ret_type != Type::Unit {
                if let StmtKind::Expr(expr) = &stmt.kind {
                    let ty = self.check_expr(expr, Some(&ctx.ret_type), scopes, ctx);
                    if ctx.ret_type.is_compatible(&ty) {
                        definitely_returns = true;
                        continue;
                    }
                }
            }
            if self.check_stmt(stmt, scopes, ctx) {
                definitely_returns = true;
            }
        }
        scopes.pop();
        definitely_returns
    }

    fn check_test(&mut self, t: &TestDecl) {
        let mut scopes = vec![BTreeMap::new()];
        let ctx = FnContext {
            kind: FnKind::Workflow,
            name: format!("test \"{}\"", t.name),
            param_names: Vec::new(),
            ret_type: Type::Result(Box::new(Type::Unit), Box::new(Type::Unknown)),
            declared_caps: vec![
                CapSpec {
                    namespace: "fs".into(),
                    action: "read".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "fs".into(),
                    action: "write".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "http".into(),
                    action: "request".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "llm".into(),
                    action: "call".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "forge".into(),
                    action: "compile".into(),
                    scope: CapScope::None,
                },
                CapSpec {
                    namespace: "forge".into(),
                    action: "promote".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "secret".into(),
                    action: "use".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "sys".into(),
                    action: "clock".into(),
                    scope: CapScope::None,
                },
                CapSpec {
                    namespace: "kv".into(),
                    action: "read".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "kv".into(),
                    action: "write".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "macos".into(),
                    action: "notify".into(),
                    scope: CapScope::None,
                },
                CapSpec {
                    namespace: "macos".into(),
                    action: "spotlight".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "macos".into(),
                    action: "keychain".into(),
                    scope: CapScope::Literal("*".into()),
                },
                CapSpec {
                    namespace: "macos".into(),
                    action: "clipboard_read".into(),
                    scope: CapScope::None,
                },
                CapSpec {
                    namespace: "macos".into(),
                    action: "clipboard_write".into(),
                    scope: CapScope::None,
                },
            ],
            in_test: true,
            in_loop: false,
            in_ensures: false,
        };
        self.check_block(&t.body, &mut scopes, &ctx);
    }

    /// Returns true if all control-flow paths in this block definitely execute `return`.
    fn check_block(
        &mut self,
        block: &Block,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) -> bool {
        scopes.push(BTreeMap::new());
        let mut definitely_returns = false;
        for stmt in &block.stmts {
            if self.check_stmt(stmt, scopes, ctx) {
                definitely_returns = true;
            }
        }
        scopes.pop();
        definitely_returns
    }

    fn check_stmt(
        &mut self,
        stmt: &Stmt,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) -> bool {
        match &stmt.kind {
            StmtKind::Let {
                name,
                mutable,
                ty,
                value,
            } => {
                let annotated = ty.as_ref().map(|t| match Type::from_ast(t, &self.type_defs) {
                    Ok(resolved) => resolved,
                    Err(msg) => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            t.span.clone(),
                            msg,
                        ));
                        Type::Error
                    }
                });
                let val_ty = self.check_expr(value, annotated.as_ref(), scopes, ctx);
                let final_ty = if let Some(ann) = annotated {
                    if !ann.is_compatible(&val_ty) {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                value.span.clone(),
                                format!(
                                    "Variable `{name}` declared as `{ann}`, but assigned `{val_ty}`"
                                ),
                            )
                            .with_expected(ann.to_string())
                            .with_found(val_ty.to_string()),
                        );
                    }
                    ann
                } else {
                    val_ty
                };
                scopes.last_mut().unwrap().insert(
                    name.clone(),
                    LocalVar {
                        ty: final_ty,
                        mutable: *mutable,
                    },
                );
                false
            }
            StmtKind::Assign { name, value } => {
                let target = lookup_var(scopes, name).cloned();
                match target {
                    None => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::UnknownIdent,
                            stmt.span.clone(),
                            format!("Cannot assign to undeclared variable `{name}`"),
                        ));
                        self.check_expr(value, None, scopes, ctx);
                    }
                    Some(var) => {
                        if !var.mutable {
                            self.diags.push(
                                Diagnostic::error(
                                    ErrorCode::Mutability,
                                    stmt.span.clone(),
                                    format!("Cannot reassign immutable variable `{name}`"),
                                )
                                .with_hint(format!(
                                    "Declare with `let mut {name} = ...;` if mutation is intended."
                                )),
                            );
                        }
                        let val_ty = self.check_expr(value, Some(&var.ty), scopes, ctx);
                        if !var.ty.is_compatible(&val_ty) {
                            self.diags.push(
                                Diagnostic::error(
                                    ErrorCode::TypeMismatch,
                                    value.span.clone(),
                                    format!(
                                        "Cannot assign `{val_ty}` to variable `{name}` of type `{}`",
                                        var.ty
                                    ),
                                )
                                .with_expected(var.ty.to_string())
                                .with_found(val_ty.to_string()),
                            );
                        }
                    }
                }
                false
            }
            StmtKind::Return(opt_expr) => {
                let ret_ty = match opt_expr {
                    Some(expr) => self.check_expr(expr, Some(&ctx.ret_type), scopes, ctx),
                    None => Type::Unit,
                };
                if !ctx.ret_type.is_compatible(&ret_ty) {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            stmt.span.clone(),
                            format!(
                                "Return type mismatch in `{}`: expected `{}`, found `{ret_ty}`",
                                ctx.name, ctx.ret_type
                            ),
                        )
                        .with_expected(ctx.ret_type.to_string())
                        .with_found(ret_ty.to_string()),
                    );
                }
                true
            }
            StmtKind::If {
                cond,
                then_block,
                else_branch,
            } => {
                let cond_ty = self.check_expr(cond, Some(&Type::Bool), scopes, ctx);
                if !cond_ty.is_compatible(&Type::Bool) {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            cond.span.clone(),
                            format!("`if` condition must be `Bool`, found `{cond_ty}`"),
                        )
                        .with_expected("Bool")
                        .with_found(cond_ty.to_string()),
                    );
                }
                let then_ret = self.check_block(then_block, scopes, ctx);
                let else_ret = match else_branch {
                    Some(ElseBranch::Block(b)) => self.check_block(b, scopes, ctx),
                    Some(ElseBranch::If(s)) => self.check_stmt(s, scopes, ctx),
                    None => false,
                };
                then_ret && else_ret
            }
            StmtKind::For { var, iter, body } => {
                let iter_ty = self.check_expr(iter, None, scopes, ctx);
                let elem_ty = match iter_ty {
                    Type::List(inner) => *inner,
                    Type::Error | Type::Unknown => Type::Unknown,
                    other => {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                iter.span.clone(),
                                format!("`for` loop requires a `List<T>`, found `{other}`"),
                            )
                            .with_expected("List<T>")
                            .with_found(other.to_string()),
                        );
                        Type::Error
                    }
                };
                let mut loop_ctx = ctx.clone();
                loop_ctx.in_loop = true;
                scopes.push(BTreeMap::new());
                scopes.last_mut().unwrap().insert(
                    var.clone(),
                    LocalVar {
                        ty: elem_ty,
                        mutable: false,
                    },
                );
                for s in &body.stmts {
                    self.check_stmt(s, scopes, &loop_ctx);
                }
                scopes.pop();
                false
            }
            StmtKind::LoopMax { max, body } => {
                if *max <= 0 {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::LoopBound,
                            stmt.span.clone(),
                            format!("`loop max {max}` requires a positive upper bound"),
                        )
                        .with_hint("Use an integer >= 1, e.g. `loop max 5 { ... }`."),
                    );
                }
                let mut loop_ctx = ctx.clone();
                loop_ctx.in_loop = true;
                self.check_block(body, scopes, &loop_ctx);
                false
            }
            StmtKind::Break | StmtKind::Continue => {
                if !ctx.in_loop {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::Parse,
                        stmt.span.clone(),
                        "`break`/`continue` is only allowed inside `for` or `loop max`",
                    ));
                }
                false
            }
            StmtKind::Mock {
                namespace,
                action,
                args,
                response,
            } => {
                if !ctx.in_test {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::EffectViolation,
                            stmt.span.clone(),
                            "`mock` statements are only allowed inside `test` blocks",
                        )
                        .with_hint("Move `mock` declarations into a `test \"...\" { ... }` block."),
                    );
                }
                for a in args {
                    self.check_expr(&a.value, None, scopes, ctx);
                }
                let _ = (namespace, action);
                self.check_expr(response, None, scopes, ctx);
                false
            }
            StmtKind::Assert { cond, message } => {
                let cty = self.check_expr(cond, Some(&Type::Bool), scopes, ctx);
                if !cty.is_compatible(&Type::Bool) {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            cond.span.clone(),
                            format!("`assert` condition must be `Bool`, found `{cty}`"),
                        )
                        .with_expected("Bool")
                        .with_found(cty.to_string()),
                    );
                }
                if let Some(msg) = message {
                    let mty = self.check_expr(msg, Some(&Type::String), scopes, ctx);
                    self.check_no_secret(&mty, &msg.span, "assert message");
                    if !mty.is_compatible(&Type::String) {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                msg.span.clone(),
                                format!("`assert` message must be `String`, found `{mty}`"),
                            )
                            .with_expected("String")
                            .with_found(mty.to_string()),
                        );
                    }
                }
                false
            }
            StmtKind::Expr(expr) => {
                self.check_expr(expr, None, scopes, ctx);
                false
            }
        }
    }

    fn check_expr(
        &mut self,
        expr: &Expr,
        expected: Option<&Type>,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) -> Type {
        match &expr.kind {
            ExprKind::Int(_) | ExprKind::BytesSize(_) => Type::Int,
            ExprKind::Float(_) => Type::Float,
            ExprKind::Bool(_) => Type::Bool,
            ExprKind::String(_) => Type::String,
            ExprKind::DurationMs(_) => Type::Duration,
            ExprKind::Unit => Type::Unit,
            ExprKind::Ident(name) => {
                if name == "Unit" {
                    return Type::Unit;
                }
                if name == "None" {
                    return match expected {
                        Some(Type::Option(inner)) => Type::Option(inner.clone()),
                        _ => Type::Option(Box::new(Type::Unknown)),
                    };
                }
                if let Some(var) = lookup_var(scopes, name) {
                    return var.ty.clone();
                }
                self.diags.push(Diagnostic::error(
                    ErrorCode::UnknownIdent,
                    expr.span.clone(),
                    format!("Unknown identifier `{name}`"),
                ));
                Type::Error
            }
            ExprKind::EnumVariant {
                enum_name,
                variant,
                payload,
            } => {
                let def = self.type_defs.get(enum_name).cloned();
                match def {
                    Some(UserTypeDef::Enum(variants)) => match variants.get(variant) {
                        Some(expected_payload) => {
                            match (expected_payload, payload) {
                                (Some(pty), Some(pexpr)) => {
                                    let actual = self.check_expr(pexpr, Some(pty), scopes, ctx);
                                    if !pty.is_compatible(&actual) {
                                        self.diags.push(
                                            Diagnostic::error(
                                                ErrorCode::TypeMismatch,
                                                pexpr.span.clone(),
                                                format!(
                                                    "Variant `{enum_name}::{variant}` expects `{pty}`, found `{actual}`"
                                                ),
                                            )
                                            .with_expected(pty.to_string())
                                            .with_found(actual.to_string()),
                                        );
                                    }
                                }
                                (Some(pty), None) => {
                                    self.diags.push(Diagnostic::error(
                                        ErrorCode::TypeMismatch,
                                        expr.span.clone(),
                                        format!(
                                            "Variant `{enum_name}::{variant}` requires a payload of type `{pty}`"
                                        ),
                                    ));
                                }
                                (None, Some(pexpr)) => {
                                    self.diags.push(Diagnostic::error(
                                        ErrorCode::TypeMismatch,
                                        pexpr.span.clone(),
                                        format!(
                                            "Variant `{enum_name}::{variant}` does not take a payload"
                                        ),
                                    ));
                                }
                                (None, None) => {}
                            }
                            Type::Named(enum_name.clone())
                        }
                        None => {
                            self.diags.push(
                                Diagnostic::error(
                                    ErrorCode::UnknownIdent,
                                    expr.span.clone(),
                                    format!("Unknown variant `{variant}` on enum `{enum_name}`"),
                                )
                                .with_available(variants.keys().cloned().collect()),
                            );
                            Type::Error
                        }
                    },
                    _ => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::UnknownIdent,
                            expr.span.clone(),
                            format!("Unknown enum `{enum_name}`"),
                        ));
                        Type::Error
                    }
                }
            }
            ExprKind::List(items) => {
                let exp_elem = match expected {
                    Some(Type::List(t)) => Some(t.as_ref()),
                    _ => None,
                };
                let mut elem_ty = exp_elem.cloned().unwrap_or(Type::Unknown);
                for it in items {
                    let t = self.check_expr(it, Some(&elem_ty), scopes, ctx);
                    if !elem_ty.is_compatible(&t) {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                it.span.clone(),
                                format!(
                                    "List element type mismatch: expected `{elem_ty}`, found `{t}`"
                                ),
                            )
                            .with_expected(elem_ty.to_string())
                            .with_found(t.to_string()),
                        );
                    } else {
                        elem_ty = elem_ty.unify(&t);
                    }
                }
                Type::List(Box::new(elem_ty))
            }
            ExprKind::Map(entries) => {
                let exp_val = match expected {
                    Some(Type::Map(v)) => Some(v.as_ref()),
                    _ => None,
                };
                let mut val_ty = exp_val.cloned().unwrap_or(Type::Unknown);
                for (k, v) in entries {
                    let kt = self.check_expr(k, Some(&Type::String), scopes, ctx);
                    if !kt.is_compatible(&Type::String) {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                k.span.clone(),
                                format!("Map key must be `String`, found `{kt}`"),
                            )
                            .with_expected("String")
                            .with_found(kt.to_string()),
                        );
                    }
                    let vt = self.check_expr(v, Some(&val_ty), scopes, ctx);
                    if !val_ty.is_compatible(&vt) {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                v.span.clone(),
                                format!("Map value type mismatch: expected `{val_ty}`, found `{vt}`"),
                            )
                            .with_expected(val_ty.to_string())
                            .with_found(vt.to_string()),
                        );
                    } else {
                        val_ty = val_ty.unify(&vt);
                    }
                }
                Type::Map(Box::new(val_ty))
            }
            ExprKind::RecordLit { name, fields } => {
                let def = self.type_defs.get(name).cloned();
                match def {
                    Some(UserTypeDef::Record(schema)) => {
                        let mut seen = HashSet::new();
                        for (fname, fexpr) in fields {
                            if !seen.insert(fname.clone()) {
                                self.diags.push(Diagnostic::error(
                                    ErrorCode::DuplicateDecl,
                                    fexpr.span.clone(),
                                    format!("Duplicate field `{fname}` in `{name}` literal"),
                                ));
                            }
                            match schema.get(fname) {
                                Some(exp_ty) => {
                                    let actual =
                                        self.check_expr(fexpr, Some(exp_ty), scopes, ctx);
                                    if !exp_ty.is_compatible(&actual) {
                                        self.diags.push(
                                            Diagnostic::error(
                                                ErrorCode::TypeMismatch,
                                                fexpr.span.clone(),
                                                format!(
                                                    "Field `{name}.{fname}` expects `{exp_ty}`, found `{actual}`"
                                                ),
                                            )
                                            .with_expected(exp_ty.to_string())
                                            .with_found(actual.to_string()),
                                        );
                                    }
                                }
                                None => {
                                    self.diags.push(
                                        Diagnostic::error(
                                            ErrorCode::UnknownIdent,
                                            fexpr.span.clone(),
                                            format!("Unknown field `{fname}` on type `{name}`"),
                                        )
                                        .with_available(schema.keys().cloned().collect()),
                                    );
                                }
                            }
                        }
                        for req_field in schema.keys() {
                            if !seen.contains(req_field) {
                                self.diags.push(Diagnostic::error(
                                    ErrorCode::TypeMismatch,
                                    expr.span.clone(),
                                    format!("Missing field `{req_field}` in `{name}` literal"),
                                ));
                            }
                        }
                        Type::Named(name.clone())
                    }
                    _ => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::UnknownIdent,
                            expr.span.clone(),
                            format!("Unknown record type `{name}`"),
                        ));
                        Type::Error
                    }
                }
            }
            ExprKind::FieldAccess { object, field } => {
                let obj_ty = self.check_expr(object, None, scopes, ctx);
                match obj_ty {
                    Type::Named(ref name) => match self.type_defs.get(name) {
                        Some(UserTypeDef::Record(fields)) => match fields.get(field) {
                            Some(t) => t.clone(),
                            None => {
                                self.diags.push(
                                    Diagnostic::error(
                                        ErrorCode::UnknownIdent,
                                        expr.span.clone(),
                                        format!("Type `{name}` has no field `{field}`"),
                                    )
                                    .with_available(fields.keys().cloned().collect()),
                                );
                                Type::Error
                            }
                        },
                        _ => {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                expr.span.clone(),
                                format!("Cannot access field `{field}` on `{name}`"),
                            ));
                            Type::Error
                        }
                    },
                    Type::Error => Type::Error,
                    other => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            expr.span.clone(),
                            format!("Cannot access field `{field}` on type `{other}`"),
                        ));
                        Type::Error
                    }
                }
            }
            ExprKind::Index { object, index } => {
                let obj_ty = self.check_expr(object, None, scopes, ctx);
                match obj_ty {
                    Type::List(inner) => {
                        let idx_ty = self.check_expr(index, Some(&Type::Int), scopes, ctx);
                        if !idx_ty.is_compatible(&Type::Int) {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                index.span.clone(),
                                format!("List index must be `Int`, found `{idx_ty}`"),
                            ));
                        }
                        *inner
                    }
                    Type::Map(val) => {
                        let idx_ty = self.check_expr(index, Some(&Type::String), scopes, ctx);
                        if !idx_ty.is_compatible(&Type::String) {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                index.span.clone(),
                                format!("Map index must be `String`, found `{idx_ty}`"),
                            ));
                        }
                        *val
                    }
                    Type::Error => Type::Error,
                    other => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            expr.span.clone(),
                            format!("Type `{other}` cannot be indexed"),
                        ));
                        Type::Error
                    }
                }
            }
            ExprKind::Unary { op, expr: inner } => {
                let ty = self.check_expr(inner, None, scopes, ctx);
                self.check_no_secret(&ty, &inner.span, "unary operator");
                match op {
                    UnaryOp::Neg => {
                        if matches!(ty, Type::Int | Type::Float | Type::Error) {
                            ty
                        } else {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                expr.span.clone(),
                                format!("Cannot negate value of type `{ty}`"),
                            ));
                            Type::Error
                        }
                    }
                    UnaryOp::Not => {
                        if ty.is_compatible(&Type::Bool) {
                            Type::Bool
                        } else {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                expr.span.clone(),
                                format!("Logical `!` expects `Bool`, found `{ty}`"),
                            ));
                            Type::Error
                        }
                    }
                }
            }
            ExprKind::Binary { op, left, right } => {
                let lt = self.check_expr(left, None, scopes, ctx);
                let rt = self.check_expr(right, Some(&lt), scopes, ctx);
                self.check_no_secret(&lt, &left.span, "binary operator");
                self.check_no_secret(&rt, &right.span, "binary operator");
                match op {
                    BinaryOp::Add => {
                        if lt == Type::String && rt == Type::String {
                            Type::String
                        } else if lt == Type::Int && rt == Type::Int {
                            Type::Int
                        } else if lt == Type::Float && rt == Type::Float {
                            Type::Float
                        } else if lt == Type::Error || rt == Type::Error {
                            Type::Error
                        } else {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                expr.span.clone(),
                                format!("Cannot apply `+` to `{lt}` and `{rt}`"),
                            ));
                            Type::Error
                        }
                    }
                    BinaryOp::Sub | BinaryOp::Mul | BinaryOp::Div | BinaryOp::Mod => {
                        if lt == Type::Int && rt == Type::Int {
                            Type::Int
                        } else if lt == Type::Float && rt == Type::Float {
                            Type::Float
                        } else if lt == Type::Error || rt == Type::Error {
                            Type::Error
                        } else {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                expr.span.clone(),
                                format!("Arithmetic operator expects matching numeric types, found `{lt}` and `{rt}`"),
                            ));
                            Type::Error
                        }
                    }
                    BinaryOp::Eq | BinaryOp::Ne => {
                        if !lt.is_compatible(&rt) {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                expr.span.clone(),
                                format!("Cannot compare `{lt}` and `{rt}`"),
                            ));
                        }
                        Type::Bool
                    }
                    BinaryOp::Lt | BinaryOp::Le | BinaryOp::Gt | BinaryOp::Ge => {
                        if matches!(
                            (&lt, &rt),
                            (Type::Int, Type::Int)
                                | (Type::Float, Type::Float)
                                | (Type::String, Type::String)
                                | (Type::Duration, Type::Duration)
                                | (Type::Error, _)
                                | (_, Type::Error)
                        ) {
                            Type::Bool
                        } else {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                expr.span.clone(),
                                format!("Ordered comparison not supported between `{lt}` and `{rt}`"),
                            ));
                            Type::Bool
                        }
                    }
                    BinaryOp::And | BinaryOp::Or => {
                        if !lt.is_compatible(&Type::Bool) || !rt.is_compatible(&Type::Bool) {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                expr.span.clone(),
                                format!("Logical operator expects `Bool`, found `{lt}` and `{rt}`"),
                            ));
                        }
                        Type::Bool
                    }
                }
            }
            ExprKind::Try(inner) => {
                let inner_ty = self.check_expr(inner, None, scopes, ctx);
                match inner_ty {
                    Type::Result(ok, err) => {
                        if !ctx.in_test {
                            match &ctx.ret_type {
                                Type::Result(_, fn_err) => {
                                    if !fn_err.is_compatible(&err) {
                                        self.diags.push(
                                            Diagnostic::error(
                                                ErrorCode::TypeMismatch,
                                                expr.span.clone(),
                                                format!(
                                                    "`?` error type `{err}` is incompatible with function error type `{fn_err}`"
                                                ),
                                            )
                                            .with_expected(fn_err.to_string())
                                            .with_found(err.to_string()),
                                        );
                                    }
                                }
                                Type::Error => {}
                                other => {
                                    self.diags.push(
                                        Diagnostic::error(
                                            ErrorCode::TypeMismatch,
                                            expr.span.clone(),
                                            format!(
                                                "`?` can only be used in functions returning `Result<T, E>` (or inside `test`), found return type `{other}`"
                                            ),
                                        ),
                                    );
                                }
                            }
                        }
                        *ok
                    }
                    Type::Error => Type::Error,
                    other => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            expr.span.clone(),
                            format!("`?` operator requires `Result<T, E>`, found `{other}`"),
                        ));
                        Type::Error
                    }
                }
            }
            ExprKind::Match { scrutinee, arms } => {
                self.check_match(scrutinee, arms, expected, &expr.span, scopes, ctx)
            }
            ExprKind::Infer {
                model,
                system,
                prompt,
                input,
                output,
                retries,
            } => {
                if ctx.kind != FnKind::Workflow {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::EffectViolation,
                            expr.span.clone(),
                            format!(
                                "`infer` is only allowed inside `workflow`, not `{}`",
                                fn_kind_label(ctx.kind)
                            ),
                        )
                        .with_hint("Move LLM inference to a `workflow`."),
                    );
                }
                let model_ty = self.check_expr(model, Some(&Type::String), scopes, ctx);
                if !model_ty.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        model.span.clone(),
                        format!("`infer.model` must be `String`, found `{model_ty}`"),
                    ));
                }
                self.check_no_secret(&model_ty, &model.span, "infer.model");

                // Capability check for llm.call(model)
                let needed = CapSpec {
                    namespace: "llm".into(),
                    action: "call".into(),
                    scope: extract_scope(model, &ctx.param_names),
                };
                self.require_capability(&needed, &expr.span, ctx);

                if let Some(sys) = system {
                    let sty = self.check_expr(sys, Some(&Type::String), scopes, ctx);
                    self.check_no_secret(&sty, &sys.span, "infer.system");
                    if !sty.is_compatible(&Type::String) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            sys.span.clone(),
                            format!("`infer.system` must be `String`, found `{sty}`"),
                        ));
                    }
                }
                let pty = self.check_expr(prompt, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&pty, &prompt.span, "infer.prompt");
                if !pty.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        prompt.span.clone(),
                        format!("`infer.prompt` must be `String`, found `{pty}`"),
                    ));
                }

                let ity = self.check_expr(input, None, scopes, ctx);
                self.check_no_secret(&ity, &input.span, "infer.input");

                if let Some(r) = retries {
                    let rty = self.check_expr(r, Some(&Type::Int), scopes, ctx);
                    if !rty.is_compatible(&Type::Int) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            r.span.clone(),
                            format!("`infer.retries` must be `Int`, found `{rty}`"),
                        ));
                    }
                }

                let out_ty = match Type::from_ast(output, &self.type_defs) {
                    Ok(t) => {
                        self.check_no_secret(&t, &output.span, "infer.output");
                        t
                    }
                    Err(msg) => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            output.span.clone(),
                            msg,
                        ));
                        Type::Error
                    }
                };
                Type::Result(Box::new(out_ty), Box::new(Type::String))
            }
            ExprKind::Forge {
                name,
                source,
                grant,
                require_tests,
            } => {
                if ctx.kind != FnKind::Workflow {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::EffectViolation,
                            expr.span.clone(),
                            format!(
                                "`forge` is only allowed inside `workflow`, not `{}`",
                                fn_kind_label(ctx.kind)
                            ),
                        )
                        .with_hint("Move dynamic code forging to a `workflow`."),
                    );
                }
                let compile_cap = CapSpec {
                    namespace: "forge".into(),
                    action: "compile".into(),
                    scope: CapScope::None,
                };
                self.require_capability(&compile_cap, &expr.span, ctx);

                let nty = self.check_expr(name, Some(&Type::String), scopes, ctx);
                if !nty.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        name.span.clone(),
                        format!("`forge.name` must be `String`, found `{nty}`"),
                    ));
                }
                let sty = self.check_expr(source, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&sty, &source.span, "forge.source");
                if !sty.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        source.span.clone(),
                        format!("`forge.source` must be `String`, found `{sty}`"),
                    ));
                }
                if let Some(rt) = require_tests {
                    let bty = self.check_expr(rt, Some(&Type::Bool), scopes, ctx);
                    if !bty.is_compatible(&Type::Bool) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            rt.span.clone(),
                            format!("`forge.require_tests` must be `Bool`, found `{bty}`"),
                        ));
                    }
                }

                // Least Privilege Attenuation: every granted capability MUST be subsumed by parent!
                for cap_expr in grant {
                    let child_cap = CapSpec::from_ast(cap_expr, &ctx.param_names);
                    let allowed = ctx.declared_caps.iter().any(|c| c.subsumes(&child_cap));
                    if !allowed {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::CapEscalation,
                                cap_expr.span.clone(),
                                format!(
                                    "Capability escalation denied: `forge` cannot grant `{child_cap}` because `{}` does not hold it",
                                    ctx.name
                                ),
                            )
                            .with_expected(child_cap.to_string())
                            .with_available(
                                ctx.declared_caps.iter().map(|c| c.to_string()).collect(),
                            )
                            .with_hint(
                                "A forged module can only receive a subset of its parent workflow's capabilities.",
                            ),
                        );
                    }
                }

                Type::Result(
                    Box::new(Type::Named("ForgeArtifact".into())),
                    Box::new(Type::String),
                )
            }
            ExprKind::Call { callee, args } => self.check_call(callee, args, expected, &expr.span, scopes, ctx),
            ExprKind::Return(opt_val) => {
                let ret_ty = match opt_val {
                    Some(v) => self.check_expr(v, Some(&ctx.ret_type), scopes, ctx),
                    None => Type::Unit,
                };
                if !ctx.ret_type.is_compatible(&ret_ty) {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            expr.span.clone(),
                            format!(
                                "Return type mismatch in `{}`: expected `{}`, found `{ret_ty}`",
                                ctx.name, ctx.ret_type
                            ),
                        )
                        .with_expected(ctx.ret_type.to_string())
                        .with_found(ret_ty.to_string()),
                    );
                }
                Type::Unknown
            }
            ExprKind::Block(block) => {
                self.check_block(block, scopes, ctx);
                Type::Unit
            }
        }
    }

    fn check_call(
        &mut self,
        callee: &Expr,
        args: &[CallArg],
        expected: Option<&Type>,
        span: &Span,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) -> Type {
        // 1. Namespaced host/stdlib calls: `fs.*`, `http.*`, `secret.*`, `sys.*`, `log.*`, `json.*`, `kv.*`, `macos.*`
        if let ExprKind::FieldAccess { object, field } = &callee.kind {
            if let ExprKind::Ident(ns) = &object.kind {
                if matches!(
                    ns.as_str(),
                    "fs" | "http" | "secret" | "sys" | "log" | "json" | "kv" | "macos"
                ) {
                    return self.check_host_call(ns, field, args, span, scopes, ctx);
                }
            }
            // Otherwise it's a method call on a value (e.g. `s.len()`, `list.push(x)`, `p.join("a")`)
            let obj_ty = self.check_expr(object, None, scopes, ctx);
            return self.check_method_call(&obj_ty, field, args, span, scopes, ctx);
        }

        // 2. Direct identifier calls: constructors (`Ok`, `Err`, `Some`, `Path`), builtins, user functions
        if let ExprKind::Ident(name) = &callee.kind {
            match name.as_str() {
                "Ok" => {
                    let exp_ok = match expected {
                        Some(Type::Result(ok, _)) => Some(ok.as_ref()),
                        _ => None,
                    };
                    if args.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            "`Ok` expects 1 argument",
                        ));
                        return Type::Error;
                    }
                    let inner = self.check_expr(&args[0].value, exp_ok, scopes, ctx);
                    let err_ty = match expected {
                        Some(Type::Result(_, e)) => (**e).clone(),
                        _ => Type::Unknown,
                    };
                    return Type::Result(Box::new(inner), Box::new(err_ty));
                }
                "Err" => {
                    let exp_err = match expected {
                        Some(Type::Result(_, e)) => Some(e.as_ref()),
                        _ => None,
                    };
                    if args.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            "`Err` expects 1 argument",
                        ));
                        return Type::Error;
                    }
                    let inner = self.check_expr(&args[0].value, exp_err, scopes, ctx);
                    let ok_ty = match expected {
                        Some(Type::Result(ok, _)) => (**ok).clone(),
                        _ => Type::Unknown,
                    };
                    return Type::Result(Box::new(ok_ty), Box::new(inner));
                }
                "Some" => {
                    let exp_inner = match expected {
                        Some(Type::Option(t)) => Some(t.as_ref()),
                        _ => None,
                    };
                    if args.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            "`Some` expects 1 argument",
                        ));
                        return Type::Error;
                    }
                    let inner = self.check_expr(&args[0].value, exp_inner, scopes, ctx);
                    return Type::Option(Box::new(inner));
                }
                "Path" => {
                    if args.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            "`Path` expects 1 `String` argument",
                        ));
                        return Type::Error;
                    }
                    let t = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                    if !t.is_compatible(&Type::String) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            args[0].span.clone(),
                            format!("`Path(...)` expects `String`, found `{t}`"),
                        ));
                    }
                    return Type::Path;
                }
                "int_to_string" => {
                    if args.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            "`int_to_string` expects 1 `Int` argument",
                        ));
                        return Type::Error;
                    }
                    let t = self.check_expr(&args[0].value, Some(&Type::Int), scopes, ctx);
                    if !t.is_compatible(&Type::Int) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            args[0].span.clone(),
                            format!("`int_to_string` expects `Int`, found `{t}`"),
                        ));
                    }
                    return Type::String;
                }
                "string_to_int" => {
                    if args.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            "`string_to_int` expects 1 `String` argument",
                        ));
                        return Type::Error;
                    }
                    let t = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                    if !t.is_compatible(&Type::String) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            args[0].span.clone(),
                            format!("`string_to_int` expects `String`, found `{t}`"),
                        ));
                    }
                    return Type::Result(Box::new(Type::Int), Box::new(Type::String));
                }
                _ => {}
            }

            // User-defined function / tool / workflow call
            if let Some(sig) = self.fn_sigs.get(name).cloned() {
                // Effect tier enforcement
                let effect_ok = match (ctx.kind, sig.kind) {
                    (FnKind::Pure, FnKind::Pure) => true,
                    (FnKind::Tool, FnKind::Pure | FnKind::Tool) => true,
                    (FnKind::Workflow, _) => true,
                    _ => false,
                };
                if !effect_ok {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::EffectViolation,
                            span.clone(),
                            format!(
                                "`{} {}` cannot call `{} {}`",
                                fn_kind_label(ctx.kind),
                                ctx.name,
                                fn_kind_label(sig.kind),
                                sig.name
                            ),
                        )
                        .with_hint(format!(
                            "Effect hierarchy is `pure fn` < `tool` < `workflow`. Promote `{}` if needed.",
                            ctx.name
                        )),
                    );
                }

                if args.len() != sig.params.len() {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            format!(
                                "`{}` expects {} argument(s), found {}",
                                sig.name,
                                sig.params.len(),
                                args.len()
                            ),
                        )
                        .with_expected(format!("{} arguments", sig.params.len()))
                        .with_found(format!("{} arguments", args.len())),
                    );
                }

                let mut param_scope_map = BTreeMap::new();
                for (idx, (pname, pty)) in sig.params.iter().enumerate() {
                    if let Some(arg) = args.get(idx) {
                        let actual = self.check_expr(&arg.value, Some(pty), scopes, ctx);
                        if !pty.is_compatible(&actual) {
                            self.diags.push(
                                Diagnostic::error(
                                    ErrorCode::TypeMismatch,
                                    arg.span.clone(),
                                    format!(
                                        "Argument `{pname}` to `{}` expects `{pty}`, found `{actual}`",
                                        sig.name
                                    ),
                                )
                                .with_expected(pty.to_string())
                                .with_found(actual.to_string()),
                            );
                        }
                        param_scope_map
                            .insert(pname.clone(), extract_scope(&arg.value, &ctx.param_names));
                    }
                }

                // Capability propagation check
                for req in &sig.requires {
                    let concrete_req = req.substitute_param(&param_scope_map);
                    self.require_capability(&concrete_req, span, ctx);
                }

                return sig.ret;
            }

            self.diags.push(
                Diagnostic::error(
                    ErrorCode::UnknownIdent,
                    callee.span.clone(),
                    format!("Unknown function `{name}`"),
                )
                .with_available(self.fn_sigs.keys().cloned().collect()),
            );
            return Type::Error;
        }

        self.diags.push(Diagnostic::error(
            ErrorCode::TypeMismatch,
            callee.span.clone(),
            "Expression is not callable",
        ));
        Type::Error
    }

    fn check_host_call(
        &mut self,
        ns: &str,
        action: &str,
        args: &[CallArg],
        span: &Span,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) -> Type {
        // Pure stdlib json.*
        if ns == "json" {
            match action {
                "encode" => {
                    if args.len() != 1 {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            "`json.encode` expects 1 argument",
                        ));
                        return Type::Error;
                    }
                    let t = self.check_expr(&args[0].value, None, scopes, ctx);
                    self.check_no_secret(&t, &args[0].span, "json.encode");
                    return Type::String;
                }
                _ => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::UnknownIdent,
                            span.clone(),
                            format!("Unknown json function `json.{action}`"),
                        )
                        .with_available(vec!["encode".into()]),
                    );
                    return Type::Error;
                }
            }
        }

        // Everything else is an effectful host call: forbidden in `pure fn`
        if ctx.kind == FnKind::Pure {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::EffectViolation,
                    span.clone(),
                    format!(
                        "`pure fn {}` cannot perform effectful host call `{ns}.{action}`",
                        ctx.name
                    ),
                )
                .with_hint("Move host calls into a `tool` or `workflow`."),
            );
        }

        match (ns, action) {
            ("fs", "read") => {
                if args.len() != 1 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`fs.read` expects 1 argument `(path: Path)`",
                    ));
                    return Type::Error;
                }
                let t = self.check_expr(&args[0].value, Some(&Type::Path), scopes, ctx);
                if !t.is_compatible(&Type::Path) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`fs.read` expects `Path`, found `{t}`"),
                    ));
                }
                let cap = CapSpec {
                    namespace: "fs".into(),
                    action: "read".into(),
                    scope: extract_scope(&args[0].value, &ctx.param_names),
                };
                self.require_capability(&cap, span, ctx);
                Type::Result(Box::new(Type::String), Box::new(Type::String))
            }
            ("fs", "read_many") => {
                if args.is_empty() || args.len() > 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`fs.read_many` expects `(paths: List<Path>, max_bytes: Int)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(
                    &args[0].value,
                    Some(&Type::List(Box::new(Type::Path))),
                    scopes,
                    ctx,
                );
                if !t0.is_compatible(&Type::List(Box::new(Type::Path))) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`fs.read_many` first arg expects `List<Path>`, found `{t0}`"),
                    ));
                }
                if let Some(a1) = args.get(1) {
                    let t1 = self.check_expr(&a1.value, Some(&Type::Int), scopes, ctx);
                    if !t1.is_compatible(&Type::Int) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            a1.span.clone(),
                            format!("`fs.read_many` `max_bytes` expects `Int`, found `{t1}`"),
                        ));
                    }
                }
                let cap = CapSpec {
                    namespace: "fs".into(),
                    action: "read".into(),
                    scope: CapScope::Dynamic,
                };
                self.require_capability(&cap, span, ctx);
                Type::Result(Box::new(Type::List(Box::new(Type::String))), Box::new(Type::String))
            }
            ("fs", "glob") => {
                if args.len() != 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`fs.glob` expects 2 arguments `(root: Path, pattern: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::Path), scopes, ctx);
                let t1 = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                if !t0.is_compatible(&Type::Path) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`fs.glob` root expects `Path`, found `{t0}`"),
                    ));
                }
                if !t1.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[1].span.clone(),
                        format!("`fs.glob` pattern expects `String`, found `{t1}`"),
                    ));
                }
                let cap = CapSpec {
                    namespace: "fs".into(),
                    action: "read".into(),
                    scope: extract_scope(&args[0].value, &ctx.param_names),
                };
                self.require_capability(&cap, span, ctx);
                Type::Result(Box::new(Type::List(Box::new(Type::Path))), Box::new(Type::String))
            }
            ("fs", "exists") => {
                if args.len() != 1 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`fs.exists` expects 1 argument `(path: Path)`",
                    ));
                    return Type::Error;
                }
                let t = self.check_expr(&args[0].value, Some(&Type::Path), scopes, ctx);
                if !t.is_compatible(&Type::Path) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`fs.exists` expects `Path`, found `{t}`"),
                    ));
                }
                let cap = CapSpec {
                    namespace: "fs".into(),
                    action: "read".into(),
                    scope: extract_scope(&args[0].value, &ctx.param_names),
                };
                self.require_capability(&cap, span, ctx);
                Type::Result(Box::new(Type::Bool), Box::new(Type::String))
            }
            ("fs", "write") => {
                if args.len() != 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`fs.write` expects 2 arguments `(path: Path, content: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::Path), scopes, ctx);
                let t1 = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&t1, &args[1].span, "fs.write content");
                if !t0.is_compatible(&Type::Path) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`fs.write` path expects `Path`, found `{t0}`"),
                    ));
                }
                if !t1.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[1].span.clone(),
                        format!("`fs.write` content expects `String`, found `{t1}`"),
                    ));
                }
                let cap = CapSpec {
                    namespace: "fs".into(),
                    action: "write".into(),
                    scope: extract_scope(&args[0].value, &ctx.param_names),
                };
                self.require_capability(&cap, span, ctx);
                Type::Result(Box::new(Type::Unit), Box::new(Type::String))
            }
            ("fs", "remove") => {
                if args.len() != 1 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`fs.remove` expects 1 argument `(path: Path)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::Path), scopes, ctx);
                if !t0.is_compatible(&Type::Path) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`fs.remove` path expects `Path`, found `{t0}`"),
                    ));
                }
                let cap = CapSpec {
                    namespace: "fs".into(),
                    action: "write".into(),
                    scope: extract_scope(&args[0].value, &ctx.param_names),
                };
                self.require_capability(&cap, span, ctx);
                Type::Result(Box::new(Type::Unit), Box::new(Type::String))
            }
            ("http", "get") => {
                if args.is_empty() || args.len() > 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`http.get` expects `(url: String)` or `(url: String, headers: Map<String, String>)`",
                    ));
                    return Type::Error;
                }
                let u = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&u, &args[0].span, "http.get url");
                if let Some(h) = args.get(1) {
                    let ht = self.check_expr(
                        &h.value,
                        Some(&Type::Map(Box::new(Type::String))),
                        scopes,
                        ctx,
                    );
                    self.check_no_secret(&ht, &h.span, "http.get headers");
                }
                let host_scope = extract_url_host(&args[0].value);
                self.require_capability(
                    &CapSpec {
                        namespace: "http".into(),
                        action: "request".into(),
                        scope: host_scope,
                    },
                    span,
                    ctx,
                );
                Type::Result(
                    Box::new(Type::Named("HttpResponse".into())),
                    Box::new(Type::String),
                )
            }
            ("http", "get_auth") => {
                // Approved sink for `Secret<String>`!
                if args.len() != 3 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`http.get_auth` expects `(url: String, header: String, secret: Secret<String>)`",
                    ));
                    return Type::Error;
                }
                let u = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&u, &args[0].span, "http.get_auth url");
                let h = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&h, &args[1].span, "http.get_auth header");
                let s = self.check_expr(&args[2].value, Some(&Type::SecretString), scopes, ctx);
                if !s.is_compatible(&Type::SecretString) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[2].span.clone(),
                        format!("`http.get_auth` 3rd arg expects `Secret<String>`, found `{s}`"),
                    ));
                }
                let host_scope = extract_url_host(&args[0].value);
                self.require_capability(
                    &CapSpec {
                        namespace: "http".into(),
                        action: "request".into(),
                        scope: host_scope,
                    },
                    span,
                    ctx,
                );
                Type::Result(
                    Box::new(Type::Named("HttpResponse".into())),
                    Box::new(Type::String),
                )
            }
            ("secret", "get") => {
                if args.len() != 1 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`secret.get` expects 1 argument `(name: String)`",
                    ));
                    return Type::Error;
                }
                let t = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                if !t.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`secret.get` expects `String`, found `{t}`"),
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "secret".into(),
                        action: "use".into(),
                        scope: extract_scope(&args[0].value, &ctx.param_names),
                    },
                    span,
                    ctx,
                );
                Type::Result(Box::new(Type::SecretString), Box::new(Type::String))
            }
            ("sys", "now_ms") => {
                if !args.is_empty() {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`sys.now_ms` takes no arguments",
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "sys".into(),
                        action: "clock".into(),
                        scope: CapScope::None,
                    },
                    span,
                    ctx,
                );
                Type::Int
            }
            ("log", "info") => {
                if args.len() != 1 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`log.info` expects 1 `String` argument",
                    ));
                    return Type::Unit;
                }
                let t = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&t, &args[0].span, "log.info");
                if !t.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`log.info` expects `String`, found `{t}`"),
                    ));
                }
                Type::Unit
            }
            ("kv", "get") => {
                if args.len() != 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`kv.get` expects 2 arguments `(namespace: String, key: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                let t1 = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                if !t0.is_compatible(&Type::String) || !t1.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`kv.get` expects `(String, String)`",
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "kv".into(),
                        action: "read".into(),
                        scope: extract_scope(&args[0].value, &ctx.param_names),
                    },
                    span,
                    ctx,
                );
                Type::Result(
                    Box::new(Type::Option(Box::new(Type::String))),
                    Box::new(Type::String),
                )
            }
            ("kv", "set") => {
                if args.len() != 3 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`kv.set` expects 3 arguments `(namespace: String, key: String, value: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                let t1 = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                let t2 = self.check_expr(&args[2].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&t2, &args[2].span, "kv.set value");
                if !t0.is_compatible(&Type::String)
                    || !t1.is_compatible(&Type::String)
                    || !t2.is_compatible(&Type::String)
                {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`kv.set` expects `(String, String, String)`",
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "kv".into(),
                        action: "write".into(),
                        scope: extract_scope(&args[0].value, &ctx.param_names),
                    },
                    span,
                    ctx,
                );
                Type::Result(Box::new(Type::Unit), Box::new(Type::String))
            }
            ("kv", "delete") => {
                if args.len() != 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`kv.delete` expects 2 arguments `(namespace: String, key: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                let t1 = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                if !t0.is_compatible(&Type::String) || !t1.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`kv.delete` expects `(String, String)`",
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "kv".into(),
                        action: "write".into(),
                        scope: extract_scope(&args[0].value, &ctx.param_names),
                    },
                    span,
                    ctx,
                );
                Type::Result(Box::new(Type::Unit), Box::new(Type::String))
            }
            ("kv", "keys") => {
                if args.len() != 1 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`kv.keys` expects 1 argument `(namespace: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                if !t0.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`kv.keys` expects `String`, found `{t0}`"),
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "kv".into(),
                        action: "read".into(),
                        scope: extract_scope(&args[0].value, &ctx.param_names),
                    },
                    span,
                    ctx,
                );
                Type::Result(
                    Box::new(Type::List(Box::new(Type::String))),
                    Box::new(Type::String),
                )
            }
            ("macos", "notify") => {
                if args.len() != 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`macos.notify` expects 2 arguments `(title: String, body: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                let t1 = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&t0, &args[0].span, "macos.notify title");
                self.check_no_secret(&t1, &args[1].span, "macos.notify body");
                if !t0.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`macos.notify` title expects `String`, found `{t0}`"),
                    ));
                }
                if !t1.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[1].span.clone(),
                        format!("`macos.notify` body expects `String`, found `{t1}`"),
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "macos".into(),
                        action: "notify".into(),
                        scope: CapScope::None,
                    },
                    span,
                    ctx,
                );
                Type::Result(Box::new(Type::Unit), Box::new(Type::String))
            }
            ("macos", "spotlight") => {
                if args.len() != 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`macos.spotlight` expects 2 arguments `(root: Path, query: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::Path), scopes, ctx);
                let t1 = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&t1, &args[1].span, "macos.spotlight query");
                if !t0.is_compatible(&Type::Path) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`macos.spotlight` root expects `Path`, found `{t0}`"),
                    ));
                }
                if !t1.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[1].span.clone(),
                        format!("`macos.spotlight` query expects `String`, found `{t1}`"),
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "macos".into(),
                        action: "spotlight".into(),
                        scope: extract_scope(&args[0].value, &ctx.param_names),
                    },
                    span,
                    ctx,
                );
                Type::Result(Box::new(Type::List(Box::new(Type::Path))), Box::new(Type::String))
            }
            ("macos", "keychain_get") => {
                if args.len() != 2 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`macos.keychain_get` expects 2 arguments `(service: String, account: String)`",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                let t1 = self.check_expr(&args[1].value, Some(&Type::String), scopes, ctx);
                if !t0.is_compatible(&Type::String) || !t1.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`macos.keychain_get` expects `(String, String)`",
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "macos".into(),
                        action: "keychain".into(),
                        scope: extract_scope(&args[0].value, &ctx.param_names),
                    },
                    span,
                    ctx,
                );
                Type::Result(Box::new(Type::SecretString), Box::new(Type::String))
            }
            ("macos", "clipboard_read") => {
                if !args.is_empty() {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`macos.clipboard_read` takes no arguments",
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "macos".into(),
                        action: "clipboard_read".into(),
                        scope: CapScope::None,
                    },
                    span,
                    ctx,
                );
                Type::Result(Box::new(Type::String), Box::new(Type::String))
            }
            ("macos", "clipboard_write") => {
                if args.len() != 1 {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        span.clone(),
                        "`macos.clipboard_write` expects 1 `String` argument",
                    ));
                    return Type::Error;
                }
                let t0 = self.check_expr(&args[0].value, Some(&Type::String), scopes, ctx);
                self.check_no_secret(&t0, &args[0].span, "macos.clipboard_write");
                if !t0.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        args[0].span.clone(),
                        format!("`macos.clipboard_write` expects `String`, found `{t0}`"),
                    ));
                }
                self.require_capability(
                    &CapSpec {
                        namespace: "macos".into(),
                        action: "clipboard_write".into(),
                        scope: CapScope::None,
                    },
                    span,
                    ctx,
                );
                Type::Result(Box::new(Type::Unit), Box::new(Type::String))
            }
            _ => {
                self.diags.push(Diagnostic::error(
                    ErrorCode::UnknownIdent,
                    span.clone(),
                    format!("Unknown host function `{ns}.{action}`"),
                ));
                Type::Error
            }
        }
    }

    fn check_method_call(
        &mut self,
        obj_ty: &Type,
        method: &str,
        args: &[CallArg],
        span: &Span,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) -> Type {
        match obj_ty {
            Type::SecretString => {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::SecretLeak,
                        span.clone(),
                        format!(
                            "Cannot call method `.{method}` on `Secret<String>`; secret values are opaque"
                        ),
                    )
                    .with_hint("Pass `Secret<String>` directly to an authorized sink such as `http.get_auth`."),
                );
                Type::Error
            }
            Type::String => match method {
                "len" => expect_method_args(args, 0, Type::Int, span, &mut self.diags),
                "trim" | "to_lower" | "to_upper" => {
                    expect_method_args(args, 0, Type::String, span, &mut self.diags)
                }
                "contains" | "starts_with" | "ends_with" => {
                    self.check_typed_args(args, &[Type::String], span, scopes, ctx);
                    Type::Bool
                }
                "split" => {
                    self.check_typed_args(args, &[Type::String], span, scopes, ctx);
                    Type::List(Box::new(Type::String))
                }
                "replace" => {
                    self.check_typed_args(args, &[Type::String, Type::String], span, scopes, ctx);
                    Type::String
                }
                _ => {
                    let mut diag = Diagnostic::error(
                        ErrorCode::UnknownIdent,
                        span.clone(),
                        format!("Unknown method `.{method}` on `String`"),
                    )
                    .with_available(vec![
                        "len".into(),
                        "trim".into(),
                        "to_lower".into(),
                        "to_upper".into(),
                        "contains".into(),
                        "starts_with".into(),
                        "ends_with".into(),
                        "split".into(),
                        "replace".into(),
                    ]);
                    if ctx.in_ensures && matches!(method, "is_ok" | "is_err" | "unwrap_or") {
                        diag = diag.with_hint(
                            "In `ensures |out| ...`, `out` is ALREADY unwrapped from `Result<T, E>` to `T` (`String`). Assert directly on the String (e.g. `out.len() > 0`), NOT `.is_ok()`.",
                        );
                    }
                    self.diags.push(diag);
                    Type::Error
                }
            },
            Type::List(inner) => match method {
                "len" => expect_method_args(args, 0, Type::Int, span, &mut self.diags),
                "is_empty" => expect_method_args(args, 0, Type::Bool, span, &mut self.diags),
                "push" => {
                    self.check_typed_args(args, &[(**inner).clone()], span, scopes, ctx);
                    Type::Unit
                }
                "get" => {
                    self.check_typed_args(args, &[Type::Int], span, scopes, ctx);
                    Type::Option(inner.clone())
                }
                "contains" => {
                    self.check_typed_args(args, &[(**inner).clone()], span, scopes, ctx);
                    Type::Bool
                }
                "join" => {
                    if !inner.is_compatible(&Type::String) {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            span.clone(),
                            format!("`.join` requires `List<String>`, found `List<{inner}>`"),
                        ));
                    }
                    self.check_typed_args(args, &[Type::String], span, scopes, ctx);
                    Type::String
                }
                _ => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::UnknownIdent,
                            span.clone(),
                            format!("Unknown method `.{method}` on `List<{inner}>`"),
                        )
                        .with_available(vec![
                            "len".into(),
                            "is_empty".into(),
                            "push".into(),
                            "get".into(),
                            "contains".into(),
                            "join".into(),
                        ]),
                    );
                    Type::Error
                }
            },
            Type::Map(val) => match method {
                "len" => expect_method_args(args, 0, Type::Int, span, &mut self.diags),
                "keys" => {
                    expect_method_args(args, 0, Type::List(Box::new(Type::String)), span, &mut self.diags)
                }
                "get" => {
                    self.check_typed_args(args, &[Type::String], span, scopes, ctx);
                    Type::Option(val.clone())
                }
                "contains_key" => {
                    self.check_typed_args(args, &[Type::String], span, scopes, ctx);
                    Type::Bool
                }
                "set" => {
                    self.check_typed_args(args, &[Type::String, (**val).clone()], span, scopes, ctx);
                    Type::Unit
                }
                _ => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::UnknownIdent,
                            span.clone(),
                            format!("Unknown method `.{method}` on `Map<String, {val}>`"),
                        )
                        .with_available(vec![
                            "len".into(),
                            "keys".into(),
                            "get".into(),
                            "contains_key".into(),
                            "set".into(),
                        ]),
                    );
                    Type::Error
                }
            },
            Type::Path => match method {
                "to_string" => expect_method_args(args, 0, Type::String, span, &mut self.diags),
                "join" => {
                    self.check_typed_args(args, &[Type::String], span, scopes, ctx);
                    Type::Path
                }
                "file_name" | "extension" => expect_method_args(
                    args,
                    0,
                    Type::Option(Box::new(Type::String)),
                    span,
                    &mut self.diags,
                ),
                _ => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::UnknownIdent,
                            span.clone(),
                            format!("Unknown method `.{method}` on `Path`"),
                        )
                        .with_available(vec![
                            "to_string".into(),
                            "join".into(),
                            "file_name".into(),
                            "extension".into(),
                        ]),
                    );
                    Type::Error
                }
            },
            Type::Option(inner) => match method {
                "is_some" | "is_none" => {
                    expect_method_args(args, 0, Type::Bool, span, &mut self.diags)
                }
                "unwrap_or" => {
                    self.check_typed_args(args, &[(**inner).clone()], span, scopes, ctx);
                    (**inner).clone()
                }
                _ => {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::UnknownIdent,
                        span.clone(),
                        format!("Unknown method `.{method}` on `Option<{inner}>`"),
                    ));
                    Type::Error
                }
            },
            Type::Result(ok, _) => match method {
                "is_ok" | "is_err" => {
                    expect_method_args(args, 0, Type::Bool, span, &mut self.diags)
                }
                "unwrap_or" => {
                    self.check_typed_args(args, &[(**ok).clone()], span, scopes, ctx);
                    (**ok).clone()
                }
                _ => {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::UnknownIdent,
                        span.clone(),
                        format!("Unknown method `.{method}` on `Result`"),
                    ));
                    Type::Error
                }
            },
            Type::Error | Type::Unknown => Type::Error,
            other => {
                self.diags.push(Diagnostic::error(
                    ErrorCode::UnknownIdent,
                    span.clone(),
                    format!("Type `{other}` has no method `.{method}`"),
                ));
                Type::Error
            }
        }
    }

    fn check_typed_args(
        &mut self,
        args: &[CallArg],
        expected: &[Type],
        span: &Span,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) {
        if args.len() != expected.len() {
            self.diags.push(Diagnostic::error(
                ErrorCode::TypeMismatch,
                span.clone(),
                format!("Expected {} argument(s), found {}", expected.len(), args.len()),
            ));
            return;
        }
        for (arg, exp) in args.iter().zip(expected.iter()) {
            let actual = self.check_expr(&arg.value, Some(exp), scopes, ctx);
            if !exp.is_compatible(&actual) {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        arg.span.clone(),
                        format!("Argument expects `{exp}`, found `{actual}`"),
                    )
                    .with_expected(exp.to_string())
                    .with_found(actual.to_string()),
                );
            }
        }
    }

    fn check_pattern(
        &mut self,
        pat: &Pattern,
        scr_ty: &Type,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) {
        match &pat.kind {
            PatternKind::Wildcard => {}
            PatternKind::Ident(b) => {
                scopes.last_mut().unwrap().insert(
                    b.clone(),
                    LocalVar {
                        ty: scr_ty.clone(),
                        mutable: false,
                    },
                );
            }
            PatternKind::Bool(_) => {
                if !scr_ty.is_compatible(&Type::Bool) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        pat.span.clone(),
                        format!("Bool pattern cannot match `{scr_ty}`"),
                    ));
                }
            }
            PatternKind::Int(_) => {
                if !scr_ty.is_compatible(&Type::Int) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        pat.span.clone(),
                        format!("Int pattern cannot match `{scr_ty}`"),
                    ));
                }
            }
            PatternKind::String(_) => {
                if !scr_ty.is_compatible(&Type::String) {
                    self.diags.push(Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        pat.span.clone(),
                        format!("String pattern cannot match `{scr_ty}`"),
                    ));
                }
            }
            PatternKind::Variant {
                enum_name,
                variant,
                inner,
            } => match scr_ty {
                Type::Option(opt_inner) => {
                    if enum_name.is_some() {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            pat.span.clone(),
                            "Use `Some(...)` or `None` for `Option` patterns",
                        ));
                    }
                    match variant.as_str() {
                        "Some" => {
                            if let Some(sub) = inner {
                                self.check_pattern(sub, opt_inner, scopes, ctx);
                            }
                        }
                        "None" => {}
                        _ => {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                pat.span.clone(),
                                format!("Unknown `Option` variant `{variant}`"),
                            ));
                        }
                    }
                }
                Type::Result(ok, err) => match variant.as_str() {
                    "Ok" => {
                        if let Some(sub) = inner {
                            self.check_pattern(sub, ok, scopes, ctx);
                        }
                    }
                    "Err" => {
                        if let Some(sub) = inner {
                            self.check_pattern(sub, err, scopes, ctx);
                        }
                    }
                    _ => {
                        self.diags.push(Diagnostic::error(
                            ErrorCode::TypeMismatch,
                            pat.span.clone(),
                            format!("Unknown `Result` variant `{variant}`"),
                        ));
                    }
                },
                Type::Named(ename) => {
                    if let Some(pat_en) = enum_name {
                        if pat_en != ename {
                            self.diags.push(Diagnostic::error(
                                ErrorCode::TypeMismatch,
                                pat.span.clone(),
                                format!(
                                    "Pattern enum `{pat_en}` does not match scrutinee type `{ename}`"
                                ),
                            ));
                        }
                    }
                    if let Some(UserTypeDef::Enum(variants)) = self.type_defs.get(ename).cloned() {
                        match variants.get(variant) {
                            Some(payload_ty) => {
                                if let (Some(sub), Some(pty)) = (inner, payload_ty) {
                                    self.check_pattern(sub, pty, scopes, ctx);
                                }
                            }
                            None => {
                                self.diags.push(
                                    Diagnostic::error(
                                        ErrorCode::UnknownIdent,
                                        pat.span.clone(),
                                        format!("Unknown variant `{variant}` for enum `{ename}`"),
                                    )
                                    .with_available(variants.keys().cloned().collect()),
                                );
                            }
                        }
                    }
                }
                Type::Error => {}
                other => {
                    let mut diag = Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        pat.span.clone(),
                        format!("Variant pattern cannot match type `{other}`"),
                    );
                    if ctx.in_ensures && matches!(variant.as_str(), "Ok" | "Err") {
                        diag = diag.with_hint(format!(
                            "In `ensures |out| ...`, `out` is ALREADY unwrapped from `Result<T, E>` to `{other}`. Do not match `Ok`/`Err`; assert directly on `{other}`."
                        ));
                    }
                    self.diags.push(diag);
                }
            },
        }
    }

    fn check_match(
        &mut self,
        scrutinee: &Expr,
        arms: &[MatchArm],
        expected: Option<&Type>,
        span: &Span,
        scopes: &mut Vec<BTreeMap<String, LocalVar>>,
        ctx: &FnContext,
    ) -> Type {
        let scr_ty = self.check_expr(scrutinee, None, scopes, ctx);
        self.check_no_secret(&scr_ty, &scrutinee.span, "match scrutinee");

        let mut has_wildcard = false;
        let mut covered_variants = HashSet::new();
        let mut covered_some_subvariants = HashSet::new();
        let mut covered_bools = (false, false);
        let mut result_ty = expected.cloned().unwrap_or(Type::Unknown);

        for arm in arms {
            scopes.push(BTreeMap::new());
            self.check_pattern(&arm.pattern, &scr_ty, scopes, ctx);
            match &arm.pattern.kind {
                PatternKind::Wildcard | PatternKind::Ident(_) => has_wildcard = true,
                PatternKind::Bool(b) => {
                    if *b {
                        covered_bools.0 = true;
                    } else {
                        covered_bools.1 = true;
                    }
                }
                PatternKind::Variant { variant, inner, .. } => {
                    if matches!(&scr_ty, Type::Option(_)) && variant == "Some" {
                        match inner.as_deref().map(|p| &p.kind) {
                            None | Some(PatternKind::Wildcard | PatternKind::Ident(_)) => {
                                covered_variants.insert("Some".to_string());
                            }
                            Some(PatternKind::Variant {
                                variant: sub_v,
                                inner: sub_inner,
                                ..
                            }) if matches!(
                                sub_inner.as_deref().map(|p| &p.kind),
                                None | Some(PatternKind::Wildcard | PatternKind::Ident(_))
                            ) =>
                            {
                                covered_some_subvariants.insert(sub_v.clone());
                            }
                            _ => {}
                        }
                    } else {
                        covered_variants.insert(variant.clone());
                    }
                }
                _ => {}
            }

            let arm_ty = self.check_expr(&arm.body, Some(&result_ty), scopes, ctx);
            if !result_ty.is_compatible(&arm_ty) {
                self.diags.push(
                    Diagnostic::error(
                        ErrorCode::TypeMismatch,
                        arm.body.span.clone(),
                        format!(
                            "`match` arm type mismatch: expected `{result_ty}`, found `{arm_ty}`"
                        ),
                    )
                    .with_expected(result_ty.to_string())
                    .with_found(arm_ty.to_string()),
                );
            } else {
                result_ty = result_ty.unify(&arm_ty);
            }
            scopes.pop();
        }

        // If scrutinee is Option<Enum> and all enum variants were matched inside `Some(Enum::V)`, count `Some` as covered.
        if let Type::Option(inner_ty) = &scr_ty {
            if let Type::Named(ename) = inner_ty.as_ref() {
                if let Some(UserTypeDef::Enum(variants)) = self.type_defs.get(ename) {
                    if !variants.is_empty()
                        && variants
                            .keys()
                            .all(|v| covered_some_subvariants.contains(v))
                    {
                        covered_variants.insert("Some".to_string());
                    }
                }
            }
        }

        // Exhaustiveness check
        if !has_wildcard {
            match &scr_ty {
                Type::Bool => {
                    let mut missing = Vec::new();
                    if !covered_bools.0 {
                        missing.push("true");
                    }
                    if !covered_bools.1 {
                        missing.push("false");
                    }
                    if !missing.is_empty() {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::MatchNonExhaustive,
                                span.clone(),
                                format!("Non-exhaustive `match` on `Bool`: missing {}", missing.join(", ")),
                            )
                            .with_hint("Cover both `true` and `false`, or add a `_ => ...` arm."),
                        );
                    }
                }
                Type::Option(_) => {
                    let missing: Vec<&str> = ["Some", "None"]
                        .into_iter()
                        .filter(|v| !covered_variants.contains(*v))
                        .collect();
                    if !missing.is_empty() {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::MatchNonExhaustive,
                                span.clone(),
                                format!(
                                    "Non-exhaustive `match` on `Option`: missing {}",
                                    missing.join(", ")
                                ),
                            )
                            .with_hint("Handle both `Some(x)` and `None`."),
                        );
                    }
                }
                Type::Result(_, _) => {
                    let missing: Vec<&str> = ["Ok", "Err"]
                        .into_iter()
                        .filter(|v| !covered_variants.contains(*v))
                        .collect();
                    if !missing.is_empty() {
                        self.diags.push(
                            Diagnostic::error(
                                ErrorCode::MatchNonExhaustive,
                                span.clone(),
                                format!(
                                    "Non-exhaustive `match` on `Result`: missing {}",
                                    missing.join(", ")
                                ),
                            )
                            .with_hint("Handle both `Ok(v)` and `Err(e)`."),
                        );
                    }
                }
                Type::Named(ename) => {
                    if let Some(UserTypeDef::Enum(variants)) = self.type_defs.get(ename) {
                        let missing: Vec<String> = variants
                            .keys()
                            .filter(|v| !covered_variants.contains(*v))
                            .map(|v| format!("{ename}::{v}"))
                            .collect();
                        if !missing.is_empty() {
                            self.diags.push(
                                Diagnostic::error(
                                    ErrorCode::MatchNonExhaustive,
                                    span.clone(),
                                    format!(
                                        "Non-exhaustive `match` on enum `{ename}`: missing {}",
                                        missing.join(", ")
                                    ),
                                )
                                .with_hint("Cover all enum variants or add a `_ => ...` arm."),
                            );
                        }
                    }
                }
                Type::Error => {}
                other => {
                    self.diags.push(
                        Diagnostic::error(
                            ErrorCode::MatchNonExhaustive,
                            span.clone(),
                            format!("`match` on `{other}` requires a wildcard `_ => ...` arm"),
                        )
                        .with_hint("Add a `_ => ...` default arm."),
                    );
                }
            }
        }

        result_ty
    }

    fn require_capability(&mut self, needed: &CapSpec, span: &Span, ctx: &FnContext) {
        if ctx.kind == FnKind::Pure {
            // Pure violation is already reported by effect check.
            return;
        }
        let ok = ctx.declared_caps.iter().any(|c| c.subsumes(needed));
        if !ok {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::CapMissing,
                    span.clone(),
                    format!(
                        "Operation requires capability `{needed}`, which is not declared in `{} {}`",
                        fn_kind_label(ctx.kind),
                        ctx.name
                    ),
                )
                .with_expected(needed.to_string())
                .with_available(ctx.declared_caps.iter().map(|c| c.to_string()).collect())
                .with_hint(format!(
                    "Add `{needed}` to `requires [...]` on `{}` if permitted.",
                    ctx.name
                )),
            );
        }
    }

    fn check_no_secret(&mut self, ty: &Type, span: &Span, context: &str) {
        if ty.contains_secret(&self.type_defs) {
            self.diags.push(
                Diagnostic::error(
                    ErrorCode::SecretLeak,
                    span.clone(),
                    format!("`Secret<String>` value cannot flow into `{context}`"),
                )
                .with_hint(
                    "Secrets are strictly isolated from LLM prompts, logs, files, and serialization. Pass them only to approved sinks like `http.get_auth`.",
                ),
            );
        }
    }

    fn build_manifest(&self) -> ModuleManifest {
        let mut types = BTreeMap::new();
        for name in self.type_defs.keys() {
            if name == "HttpResponse" || name == "ForgeArtifact" {
                continue;
            }
            let ty = Type::Named(name.clone());
            types.insert(name.clone(), ty.to_json_schema(&self.type_defs));
        }
        let functions: Vec<FnSig> = self.fn_sigs.values().cloned().collect();
        let mut all_caps = HashSet::new();
        for f in &functions {
            for c in &f.requires {
                all_caps.insert(c.to_string());
            }
        }
        let mut all_capabilities: Vec<String> = all_caps.into_iter().collect();
        all_capabilities.sort();
        let tests: Vec<String> = self
            .module
            .items
            .iter()
            .filter_map(|it| match it {
                Item::Test(t) => Some(t.name.clone()),
                _ => None,
            })
            .collect();

        ModuleManifest {
            file: self.module.file.clone(),
            types,
            functions,
            tests,
            all_capabilities,
        }
    }
}

fn lookup_var<'a>(
    scopes: &'a [BTreeMap<String, LocalVar>],
    name: &str,
) -> Option<&'a LocalVar> {
    for scope in scopes.iter().rev() {
        if let Some(v) = scope.get(name) {
            return Some(v);
        }
    }
    None
}

fn expect_method_args(
    args: &[CallArg],
    expected: usize,
    ret: Type,
    span: &Span,
    diags: &mut DiagnosticBag,
) -> Type {
    if args.len() != expected {
        diags.push(Diagnostic::error(
            ErrorCode::TypeMismatch,
            span.clone(),
            format!("Method expects {expected} argument(s), found {}", args.len()),
        ));
    }
    ret
}

fn extract_url_host(expr: &Expr) -> CapScope {
    if let ExprKind::String(url) = &expr.kind {
        let rest = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"))
            .unwrap_or(url);
        let host = rest.split('/').next().unwrap_or(rest);
        let host_no_port = host.split(':').next().unwrap_or(host);
        if !host_no_port.is_empty() {
            return CapScope::Literal(host_no_port.to_string());
        }
    }
    CapScope::Dynamic
}

fn fn_kind_label(kind: FnKind) -> &'static str {
    match kind {
        FnKind::Pure => "pure fn",
        FnKind::Tool => "tool",
        FnKind::Workflow => "workflow",
    }
}
