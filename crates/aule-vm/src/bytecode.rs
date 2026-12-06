use crate::value::Value;
use aule_check::{Budget, CapSpec, CheckedModule, Type, UserTypeDef};
use aule_diag::Span;
use aule_syntax::*;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone)]
pub enum Op {
    PushConst(Value),
    Pop,
    Dup,
    LoadLocal(usize),
    StoreLocal(usize),

    // Operators
    Neg,
    Not,
    Add,
    Sub,
    Mul,
    Div,
    Mod,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,

    // Collections & Constructors
    MakeList(usize),
    MakeMap(usize),
    MakeRecord {
        type_name: String,
        field_names: Vec<String>,
    },
    MakeEnum {
        enum_name: String,
        variant: String,
        has_payload: bool,
    },
    MakeOk,
    MakeErr,
    MakeSome,
    MakeNone,
    MakePath,
    GetField(String),
    Index,

    // In-place local mutations for List.push / Map.set
    ListPushLocal(usize),
    MapSetLocal(usize),

    // Control flow
    Jump(usize),
    JumpIfFalse(usize),
    JumpIfTrue(usize),
    TryUnwrap,
    Return,

    // Pattern matching helpers
    CheckVariant {
        enum_name: Option<String>,
        variant: String,
    },
    UnwrapVariantPayload,

    // Calls
    CallFn {
        name: String,
        argc: usize,
    },
    CallBuiltin {
        name: String,
        argc: usize,
    },
    CallMethod {
        method: String,
        argc: usize,
    },
    CallHost {
        namespace: String,
        action: String,
        argc: usize,
    },
    Infer {
        has_system: bool,
        has_retries: bool,
        output_type: Type,
    },
    Forge {
        grant_caps: Vec<CapSpec>,
        has_require_tests: bool,
    },

    // Testing primitives
    RegisterMock {
        namespace: String,
        action: String,
        argc: usize,
    },
    Assert {
        has_message: bool,
        span: Span,
    },
}

#[derive(Debug, Clone)]
pub struct Chunk {
    pub ops: Vec<Op>,
    pub spans: Vec<Span>,
    pub local_names: Vec<String>,
}

impl Chunk {
    fn new() -> Self {
        Self {
            ops: Vec::new(),
            spans: Vec::new(),
            local_names: Vec::new(),
        }
    }

    fn emit(&mut self, op: Op, span: Span) -> usize {
        let idx = self.ops.len();
        self.ops.push(op);
        self.spans.push(span);
        idx
    }

    fn patch(&mut self, idx: usize, target: usize) {
        match &mut self.ops[idx] {
            Op::Jump(t) | Op::JumpIfFalse(t) | Op::JumpIfTrue(t) => *t = target,
            other => panic!("attempted to patch non-jump op: {other:?}"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct CompiledFn {
    pub kind: FnKind,
    pub name: String,
    pub param_count: usize,
    pub requires: Vec<CapSpec>,
    pub budget: Budget,
    pub chunk: Chunk,
    pub ensures_chunk: Option<Chunk>,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct CompiledTest {
    pub name: String,
    pub chunk: Chunk,
    pub span: Span,
}

#[derive(Debug, Clone)]
pub struct CompiledModule {
    pub file: String,
    pub type_defs: BTreeMap<String, UserTypeDef>,
    pub functions: BTreeMap<String, CompiledFn>,
    pub tests: Vec<CompiledTest>,
}

pub fn compile_module(checked: &CheckedModule) -> CompiledModule {
    let mut functions = BTreeMap::new();
    let mut tests = Vec::new();

    for item in &checked.module.items {
        match item {
            Item::Fn(f) => {
                let sig = checked.fn_sigs.get(&f.name).expect("checked fn sig");
                let mut fc = FnCompiler::new(&checked.type_defs);
                for p in &f.params {
                    fc.param_names.push(p.name.clone());
                    fc.alloc_local(&p.name);
                }
                fc.compile_fn_body(&f.body, sig.ret != Type::Unit);
                // Implicit unit return fallback
                fc.chunk.emit(Op::PushConst(Value::Unit), f.body.span.clone());
                fc.chunk.emit(Op::Return, f.body.span.clone());

                let ensures_chunk = f.ensures.as_ref().map(|ens| {
                    let mut ec = FnCompiler::new(&checked.type_defs);
                    for p in &f.params {
                        ec.alloc_local(&p.name);
                    }
                    ec.alloc_local(&ens.param);
                    ec.compile_expr(&ens.expr);
                    ec.chunk.emit(Op::Return, ens.span.clone());
                    ec.chunk
                });

                functions.insert(
                    f.name.clone(),
                    CompiledFn {
                        kind: f.kind,
                        name: f.name.clone(),
                        param_count: f.params.len(),
                        requires: sig.requires.clone(),
                        budget: sig.budget.clone(),
                        chunk: fc.chunk,
                        ensures_chunk,
                        span: f.span.clone(),
                    },
                );
            }
            Item::Test(t) => {
                let mut tc = FnCompiler::new(&checked.type_defs);
                tc.compile_block(&t.body);
                tc.chunk.emit(Op::PushConst(Value::Unit), t.body.span.clone());
                tc.chunk.emit(Op::Return, t.body.span.clone());
                tests.push(CompiledTest {
                    name: t.name.clone(),
                    chunk: tc.chunk,
                    span: t.span.clone(),
                });
            }
            _ => {}
        }
    }

    CompiledModule {
        file: checked.module.file.clone(),
        type_defs: checked.type_defs.clone(),
        functions,
        tests,
    }
}

struct LoopPatch {
    break_jumps: Vec<usize>,
    continue_jumps: Vec<usize>,
}

struct FnCompiler<'a> {
    type_defs: &'a BTreeMap<String, UserTypeDef>,
    param_names: Vec<String>,
    chunk: Chunk,
    scopes: Vec<HashMap<String, usize>>,
    loops: Vec<LoopPatch>,
    temp_counter: usize,
}

impl<'a> FnCompiler<'a> {
    fn new(type_defs: &'a BTreeMap<String, UserTypeDef>) -> Self {
        Self {
            type_defs,
            param_names: Vec::new(),
            chunk: Chunk::new(),
            scopes: vec![HashMap::new()],
            loops: Vec::new(),
            temp_counter: 0,
        }
    }

    fn alloc_local(&mut self, name: &str) -> usize {
        let slot = self.chunk.local_names.len();
        self.chunk.local_names.push(name.to_string());
        self.scopes
            .last_mut()
            .unwrap()
            .insert(name.to_string(), slot);
        slot
    }

    fn alloc_temp(&mut self, prefix: &str) -> usize {
        let idx = self.temp_counter;
        self.temp_counter += 1;
        let name = format!("__{prefix}_{idx}");
        let slot = self.chunk.local_names.len();
        self.chunk.local_names.push(name);
        slot
    }

    fn resolve_local(&self, name: &str) -> Option<usize> {
        for scope in self.scopes.iter().rev() {
            if let Some(&slot) = scope.get(name) {
                return Some(slot);
            }
        }
        None
    }

    fn compile_block(&mut self, block: &Block) {
        self.scopes.push(HashMap::new());
        for stmt in &block.stmts {
            self.compile_stmt(stmt);
        }
        self.scopes.pop();
    }

    fn compile_fn_body(&mut self, block: &Block, returns_value: bool) {
        self.scopes.push(HashMap::new());
        let len = block.stmts.len();
        for (idx, stmt) in block.stmts.iter().enumerate() {
            let is_last = idx + 1 == len;
            if is_last && returns_value {
                if let StmtKind::Expr(expr) = &stmt.kind {
                    self.compile_expr(expr);
                    self.chunk.emit(Op::Return, expr.span.clone());
                    continue;
                }
            }
            self.compile_stmt(stmt);
        }
        self.scopes.pop();
    }

    fn compile_stmt(&mut self, stmt: &Stmt) {
        match &stmt.kind {
            StmtKind::Let { name, value, .. } => {
                self.compile_expr(value);
                let slot = self.alloc_local(name);
                self.chunk.emit(Op::StoreLocal(slot), stmt.span.clone());
            }
            StmtKind::Assign { name, value } => {
                self.compile_expr(value);
                let slot = self.resolve_local(name).expect("checked local");
                self.chunk.emit(Op::StoreLocal(slot), stmt.span.clone());
            }
            StmtKind::Return(val) => {
                if let Some(expr) = val {
                    self.compile_expr(expr);
                } else {
                    self.chunk.emit(Op::PushConst(Value::Unit), stmt.span.clone());
                }
                self.chunk.emit(Op::Return, stmt.span.clone());
            }
            StmtKind::If {
                cond,
                then_block,
                else_branch,
            } => {
                self.compile_expr(cond);
                let jmp_else = self.chunk.emit(Op::JumpIfFalse(0), cond.span.clone());
                self.compile_block(then_block);
                if let Some(eb) = else_branch {
                    let jmp_end = self.chunk.emit(Op::Jump(0), stmt.span.clone());
                    let else_start = self.chunk.ops.len();
                    self.chunk.patch(jmp_else, else_start);
                    match eb {
                        ElseBranch::Block(b) => self.compile_block(b),
                        ElseBranch::If(s) => self.compile_stmt(s),
                    }
                    let end = self.chunk.ops.len();
                    self.chunk.patch(jmp_end, end);
                } else {
                    let end = self.chunk.ops.len();
                    self.chunk.patch(jmp_else, end);
                }
            }
            StmtKind::For { var, iter, body } => {
                self.compile_expr(iter);
                let list_slot = self.alloc_temp("for_list");
                self.chunk.emit(Op::StoreLocal(list_slot), iter.span.clone());

                let idx_slot = self.alloc_temp("for_idx");
                self.chunk.emit(Op::PushConst(Value::Int(0)), stmt.span.clone());
                self.chunk.emit(Op::StoreLocal(idx_slot), stmt.span.clone());

                let loop_start = self.chunk.ops.len();
                // condition: idx < list.len()
                self.chunk.emit(Op::LoadLocal(idx_slot), stmt.span.clone());
                self.chunk.emit(Op::LoadLocal(list_slot), stmt.span.clone());
                self.chunk.emit(
                    Op::CallMethod {
                        method: "len".into(),
                        argc: 0,
                    },
                    stmt.span.clone(),
                );
                self.chunk.emit(Op::Lt, stmt.span.clone());
                let jmp_exit = self.chunk.emit(Op::JumpIfFalse(0), stmt.span.clone());

                // var = list[idx]
                self.scopes.push(HashMap::new());
                self.chunk.emit(Op::LoadLocal(list_slot), stmt.span.clone());
                self.chunk.emit(Op::LoadLocal(idx_slot), stmt.span.clone());
                self.chunk.emit(Op::Index, stmt.span.clone());
                let var_slot = self.alloc_local(var);
                self.chunk.emit(Op::StoreLocal(var_slot), stmt.span.clone());

                self.loops.push(LoopPatch {
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                });

                for s in &body.stmts {
                    self.compile_stmt(s);
                }

                let continue_target = self.chunk.ops.len();
                // idx = idx + 1
                self.chunk.emit(Op::LoadLocal(idx_slot), stmt.span.clone());
                self.chunk.emit(Op::PushConst(Value::Int(1)), stmt.span.clone());
                self.chunk.emit(Op::Add, stmt.span.clone());
                self.chunk.emit(Op::StoreLocal(idx_slot), stmt.span.clone());
                self.chunk.emit(Op::Jump(loop_start), stmt.span.clone());

                let loop_end = self.chunk.ops.len();
                self.chunk.patch(jmp_exit, loop_end);
                let patch = self.loops.pop().unwrap();
                for j in patch.break_jumps {
                    self.chunk.patch(j, loop_end);
                }
                for j in patch.continue_jumps {
                    self.chunk.patch(j, continue_target);
                }
                self.scopes.pop();
            }
            StmtKind::LoopMax { max, body } => {
                let rem_slot = self.alloc_temp("loop_rem");
                self.chunk.emit(Op::PushConst(Value::Int(*max)), stmt.span.clone());
                self.chunk.emit(Op::StoreLocal(rem_slot), stmt.span.clone());

                let loop_start = self.chunk.ops.len();
                self.chunk.emit(Op::LoadLocal(rem_slot), stmt.span.clone());
                self.chunk.emit(Op::PushConst(Value::Int(0)), stmt.span.clone());
                self.chunk.emit(Op::Le, stmt.span.clone());
                let jmp_exit = self.chunk.emit(Op::JumpIfTrue(0), stmt.span.clone());

                // rem = rem - 1
                self.chunk.emit(Op::LoadLocal(rem_slot), stmt.span.clone());
                self.chunk.emit(Op::PushConst(Value::Int(1)), stmt.span.clone());
                self.chunk.emit(Op::Sub, stmt.span.clone());
                self.chunk.emit(Op::StoreLocal(rem_slot), stmt.span.clone());

                self.loops.push(LoopPatch {
                    break_jumps: Vec::new(),
                    continue_jumps: Vec::new(),
                });

                self.compile_block(body);
                self.chunk.emit(Op::Jump(loop_start), stmt.span.clone());

                let loop_end = self.chunk.ops.len();
                self.chunk.patch(jmp_exit, loop_end);
                let patch = self.loops.pop().unwrap();
                for j in patch.break_jumps {
                    self.chunk.patch(j, loop_end);
                }
                for j in patch.continue_jumps {
                    self.chunk.patch(j, loop_start);
                }
            }
            StmtKind::Break => {
                let j = self.chunk.emit(Op::Jump(0), stmt.span.clone());
                if let Some(lp) = self.loops.last_mut() {
                    lp.break_jumps.push(j);
                }
            }
            StmtKind::Continue => {
                let j = self.chunk.emit(Op::Jump(0), stmt.span.clone());
                if let Some(lp) = self.loops.last_mut() {
                    lp.continue_jumps.push(j);
                }
            }
            StmtKind::Mock {
                namespace,
                action,
                args,
                response,
            } => {
                for a in args {
                    self.compile_expr(&a.value);
                }
                self.compile_expr(response);
                self.chunk.emit(
                    Op::RegisterMock {
                        namespace: namespace.clone(),
                        action: action.clone(),
                        argc: args.len(),
                    },
                    stmt.span.clone(),
                );
            }
            StmtKind::Assert { cond, message } => {
                self.compile_expr(cond);
                let has_message = if let Some(m) = message {
                    self.compile_expr(m);
                    true
                } else {
                    false
                };
                self.chunk.emit(
                    Op::Assert {
                        has_message,
                        span: stmt.span.clone(),
                    },
                    stmt.span.clone(),
                );
            }
            StmtKind::Expr(expr) => {
                self.compile_expr(expr);
                self.chunk.emit(Op::Pop, stmt.span.clone());
            }
        }
    }

    fn compile_expr(&mut self, expr: &Expr) {
        match &expr.kind {
            ExprKind::Int(v) => {
                self.chunk.emit(Op::PushConst(Value::Int(*v)), expr.span.clone());
            }
            ExprKind::Float(v) => {
                self.chunk
                    .emit(Op::PushConst(Value::Float(*v)), expr.span.clone());
            }
            ExprKind::Bool(b) => {
                self.chunk.emit(Op::PushConst(Value::Bool(*b)), expr.span.clone());
            }
            ExprKind::String(s) => {
                self.chunk
                    .emit(Op::PushConst(Value::String(s.clone())), expr.span.clone());
            }
            ExprKind::BytesSize(b) => {
                self.chunk
                    .emit(Op::PushConst(Value::Int(*b as i64)), expr.span.clone());
            }
            ExprKind::DurationMs(ms) => {
                self.chunk
                    .emit(Op::PushConst(Value::DurationMs(*ms)), expr.span.clone());
            }
            ExprKind::Unit => {
                self.chunk.emit(Op::PushConst(Value::Unit), expr.span.clone());
            }
            ExprKind::Ident(name) => {
                if name == "Unit" {
                    self.chunk.emit(Op::PushConst(Value::Unit), expr.span.clone());
                } else if name == "None" {
                    self.chunk.emit(Op::MakeNone, expr.span.clone());
                } else {
                    let slot = self.resolve_local(name).expect("checked variable");
                    self.chunk.emit(Op::LoadLocal(slot), expr.span.clone());
                }
            }
            ExprKind::EnumVariant {
                enum_name,
                variant,
                payload,
            } => {
                let has_payload = if let Some(p) = payload {
                    self.compile_expr(p);
                    true
                } else {
                    false
                };
                self.chunk.emit(
                    Op::MakeEnum {
                        enum_name: enum_name.clone(),
                        variant: variant.clone(),
                        has_payload,
                    },
                    expr.span.clone(),
                );
            }
            ExprKind::List(items) => {
                for it in items {
                    self.compile_expr(it);
                }
                self.chunk.emit(Op::MakeList(items.len()), expr.span.clone());
            }
            ExprKind::Map(entries) => {
                for (k, v) in entries {
                    self.compile_expr(k);
                    self.compile_expr(v);
                }
                self.chunk
                    .emit(Op::MakeMap(entries.len()), expr.span.clone());
            }
            ExprKind::RecordLit { name, fields } => {
                let mut names = Vec::with_capacity(fields.len());
                for (fname, fexpr) in fields {
                    names.push(fname.clone());
                    self.compile_expr(fexpr);
                }
                self.chunk.emit(
                    Op::MakeRecord {
                        type_name: name.clone(),
                        field_names: names,
                    },
                    expr.span.clone(),
                );
            }
            ExprKind::FieldAccess { object, field } => {
                self.compile_expr(object);
                self.chunk
                    .emit(Op::GetField(field.clone()), expr.span.clone());
            }
            ExprKind::Index { object, index } => {
                self.compile_expr(object);
                self.compile_expr(index);
                self.chunk.emit(Op::Index, expr.span.clone());
            }
            ExprKind::Unary { op, expr: inner } => {
                self.compile_expr(inner);
                let opcode = match op {
                    UnaryOp::Neg => Op::Neg,
                    UnaryOp::Not => Op::Not,
                };
                self.chunk.emit(opcode, expr.span.clone());
            }
            ExprKind::Binary { op, left, right } => {
                // Short-circuit for && and ||
                if *op == BinaryOp::And {
                    self.compile_expr(left);
                    self.chunk.emit(Op::Dup, expr.span.clone());
                    let jmp_false = self.chunk.emit(Op::JumpIfFalse(0), expr.span.clone());
                    self.chunk.emit(Op::Pop, expr.span.clone());
                    self.compile_expr(right);
                    let end = self.chunk.ops.len();
                    self.chunk.patch(jmp_false, end);
                    return;
                }
                if *op == BinaryOp::Or {
                    self.compile_expr(left);
                    self.chunk.emit(Op::Dup, expr.span.clone());
                    let jmp_true = self.chunk.emit(Op::JumpIfTrue(0), expr.span.clone());
                    self.chunk.emit(Op::Pop, expr.span.clone());
                    self.compile_expr(right);
                    let end = self.chunk.ops.len();
                    self.chunk.patch(jmp_true, end);
                    return;
                }
                self.compile_expr(left);
                self.compile_expr(right);
                let opcode = match op {
                    BinaryOp::Add => Op::Add,
                    BinaryOp::Sub => Op::Sub,
                    BinaryOp::Mul => Op::Mul,
                    BinaryOp::Div => Op::Div,
                    BinaryOp::Mod => Op::Mod,
                    BinaryOp::Eq => Op::Eq,
                    BinaryOp::Ne => Op::Ne,
                    BinaryOp::Lt => Op::Lt,
                    BinaryOp::Le => Op::Le,
                    BinaryOp::Gt => Op::Gt,
                    BinaryOp::Ge => Op::Ge,
                    BinaryOp::And | BinaryOp::Or => unreachable!(),
                };
                self.chunk.emit(opcode, expr.span.clone());
            }
            ExprKind::Try(inner) => {
                self.compile_expr(inner);
                self.chunk.emit(Op::TryUnwrap, expr.span.clone());
            }
            ExprKind::Match { scrutinee, arms } => {
                self.compile_expr(scrutinee);
                let scr_slot = self.alloc_temp("match_scr");
                self.chunk.emit(Op::StoreLocal(scr_slot), scrutinee.span.clone());

                let mut end_jumps = Vec::new();
                for arm in arms {
                    self.scopes.push(HashMap::new());
                    let mut fail_jumps = Vec::new();
                    self.compile_pattern(&arm.pattern, scr_slot, &mut fail_jumps);
                    self.compile_expr(&arm.body);
                    end_jumps.push(self.chunk.emit(Op::Jump(0), arm.body.span.clone()));
                    let next_arm = self.chunk.ops.len();
                    for fj in fail_jumps {
                        self.chunk.patch(fj, next_arm);
                    }
                    self.scopes.pop();
                }

                // Fallback unit if exhaustive match somehow fell through
                self.chunk.emit(Op::PushConst(Value::Unit), expr.span.clone());
                let end = self.chunk.ops.len();
                for j in end_jumps {
                    self.chunk.patch(j, end);
                }
            }
            ExprKind::Infer {
                model,
                system,
                prompt,
                input,
                output,
                retries,
            } => {
                self.compile_expr(model);
                let has_system = if let Some(s) = system {
                    self.compile_expr(s);
                    true
                } else {
                    false
                };
                self.compile_expr(prompt);
                self.compile_expr(input);
                let has_retries = if let Some(r) = retries {
                    self.compile_expr(r);
                    true
                } else {
                    false
                };
                let output_type = Type::from_ast(output, self.type_defs).unwrap_or(Type::Error);
                self.chunk.emit(
                    Op::Infer {
                        has_system,
                        has_retries,
                        output_type,
                    },
                    expr.span.clone(),
                );
            }
            ExprKind::Forge {
                name,
                source,
                grant,
                require_tests,
            } => {
                self.compile_expr(name);
                self.compile_expr(source);
                let has_require_tests = if let Some(rt) = require_tests {
                    self.compile_expr(rt);
                    true
                } else {
                    false
                };
                let grant_caps = grant
                    .iter()
                    .map(|c| CapSpec::from_ast(c, &self.param_names))
                    .collect();
                self.chunk.emit(
                    Op::Forge {
                        grant_caps,
                        has_require_tests,
                    },
                    expr.span.clone(),
                );
            }
            ExprKind::Call { callee, args } => self.compile_call(callee, args, &expr.span),
            ExprKind::Return(opt_val) => {
                if let Some(v) = opt_val {
                    self.compile_expr(v);
                } else {
                    self.chunk.emit(Op::PushConst(Value::Unit), expr.span.clone());
                }
                self.chunk.emit(Op::Return, expr.span.clone());
            }
            ExprKind::Block(b) => {
                self.compile_block(b);
                self.chunk.emit(Op::PushConst(Value::Unit), b.span.clone());
            }
        }
    }

    fn compile_pattern(&mut self, pat: &Pattern, val_slot: usize, fail_jumps: &mut Vec<usize>) {
        match &pat.kind {
            PatternKind::Wildcard => {}
            PatternKind::Ident(b) => {
                self.chunk.emit(Op::LoadLocal(val_slot), pat.span.clone());
                let slot = self.alloc_local(b);
                self.chunk.emit(Op::StoreLocal(slot), pat.span.clone());
            }
            PatternKind::Int(v) => {
                self.chunk.emit(Op::LoadLocal(val_slot), pat.span.clone());
                self.chunk
                    .emit(Op::PushConst(Value::Int(*v)), pat.span.clone());
                self.chunk.emit(Op::Eq, pat.span.clone());
                fail_jumps.push(self.chunk.emit(Op::JumpIfFalse(0), pat.span.clone()));
            }
            PatternKind::Bool(b) => {
                self.chunk.emit(Op::LoadLocal(val_slot), pat.span.clone());
                self.chunk
                    .emit(Op::PushConst(Value::Bool(*b)), pat.span.clone());
                self.chunk.emit(Op::Eq, pat.span.clone());
                fail_jumps.push(self.chunk.emit(Op::JumpIfFalse(0), pat.span.clone()));
            }
            PatternKind::String(s) => {
                self.chunk.emit(Op::LoadLocal(val_slot), pat.span.clone());
                self.chunk
                    .emit(Op::PushConst(Value::String(s.clone())), pat.span.clone());
                self.chunk.emit(Op::Eq, pat.span.clone());
                fail_jumps.push(self.chunk.emit(Op::JumpIfFalse(0), pat.span.clone()));
            }
            PatternKind::Variant {
                enum_name,
                variant,
                inner,
            } => {
                self.chunk.emit(Op::LoadLocal(val_slot), pat.span.clone());
                self.chunk.emit(
                    Op::CheckVariant {
                        enum_name: enum_name.clone(),
                        variant: variant.clone(),
                    },
                    pat.span.clone(),
                );
                fail_jumps.push(self.chunk.emit(Op::JumpIfFalse(0), pat.span.clone()));
                if let Some(sub) = inner {
                    self.chunk.emit(Op::LoadLocal(val_slot), pat.span.clone());
                    self.chunk.emit(Op::UnwrapVariantPayload, pat.span.clone());
                    let sub_slot = self.alloc_temp("pat_sub");
                    self.chunk.emit(Op::StoreLocal(sub_slot), pat.span.clone());
                    self.compile_pattern(sub, sub_slot, fail_jumps);
                }
            }
        }
    }

    fn compile_call(&mut self, callee: &Expr, args: &[CallArg], span: &Span) {
        if let ExprKind::FieldAccess { object, field } = &callee.kind {
            if let ExprKind::Ident(ns) = &object.kind {
                if matches!(
                    ns.as_str(),
                    "fs" | "http" | "secret" | "sys" | "log" | "json" | "kv" | "macos"
                ) {
                    for a in args {
                        self.compile_expr(&a.value);
                    }
                    if ns == "json" {
                        self.chunk.emit(
                            Op::CallBuiltin {
                                name: format!("json.{field}"),
                                argc: args.len(),
                            },
                            span.clone(),
                        );
                    } else {
                        self.chunk.emit(
                            Op::CallHost {
                                namespace: ns.clone(),
                                action: field.clone(),
                                argc: args.len(),
                            },
                            span.clone(),
                        );
                    }
                    return;
                }
            }

            // In-place mutation methods on local variables (`list.push(x)`, `map.set(k, v)`)
            if let ExprKind::Ident(var_name) = &object.kind {
                if let Some(slot) = self.resolve_local(var_name) {
                    if field == "push" && args.len() == 1 {
                        self.compile_expr(&args[0].value);
                        self.chunk.emit(Op::ListPushLocal(slot), span.clone());
                        return;
                    }
                    if field == "set" && args.len() == 2 {
                        self.compile_expr(&args[0].value);
                        self.compile_expr(&args[1].value);
                        self.chunk.emit(Op::MapSetLocal(slot), span.clone());
                        return;
                    }
                }
            }

            self.compile_expr(object);
            for a in args {
                self.compile_expr(&a.value);
            }
            self.chunk.emit(
                Op::CallMethod {
                    method: field.clone(),
                    argc: args.len(),
                },
                span.clone(),
            );
            return;
        }

        if let ExprKind::Ident(name) = &callee.kind {
            match name.as_str() {
                "Ok" => {
                    self.compile_expr(&args[0].value);
                    self.chunk.emit(Op::MakeOk, span.clone());
                    return;
                }
                "Err" => {
                    self.compile_expr(&args[0].value);
                    self.chunk.emit(Op::MakeErr, span.clone());
                    return;
                }
                "Some" => {
                    self.compile_expr(&args[0].value);
                    self.chunk.emit(Op::MakeSome, span.clone());
                    return;
                }
                "Path" => {
                    self.compile_expr(&args[0].value);
                    self.chunk.emit(Op::MakePath, span.clone());
                    return;
                }
                "int_to_string" | "string_to_int" => {
                    for a in args {
                        self.compile_expr(&a.value);
                    }
                    self.chunk.emit(
                        Op::CallBuiltin {
                            name: name.clone(),
                            argc: args.len(),
                        },
                        span.clone(),
                    );
                    return;
                }
                _ => {
                    for a in args {
                        self.compile_expr(&a.value);
                    }
                    self.chunk.emit(
                        Op::CallFn {
                            name: name.clone(),
                            argc: args.len(),
                        },
                        span.clone(),
                    );
                    return;
                }
            }
        }
        panic!("unsupported callee in compiled AST: {callee:?}");
    }
}
