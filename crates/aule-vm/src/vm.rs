use crate::bytecode::{Chunk, CompiledModule, Op};
use crate::host::{ForgeRequest, HostRuntime, InferRequest, JournalEvent, MockHost};
use crate::value::Value;
use aule_check::Budget;
use aule_diag::{Diagnostic, ErrorCode, JsonValue, Span};
use std::collections::BTreeMap;
use std::time::Instant;

#[derive(Debug, Clone, Default)]
pub struct BudgetUsage {
    pub steps: u64,
    pub peak_mem_bytes: u64,
    pub elapsed_ms: u64,
    pub llm_calls: u64,
    pub tokens: u64,
}

impl BudgetUsage {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("steps", JsonValue::from(self.steps)),
            ("peak_mem_bytes", JsonValue::from(self.peak_mem_bytes)),
            ("elapsed_ms", JsonValue::from(self.elapsed_ms)),
            ("llm_calls", JsonValue::from(self.llm_calls)),
            ("tokens", JsonValue::from(self.tokens)),
        ])
    }
}

#[derive(Debug, Clone)]
pub struct RunResult {
    pub value: Value,
    pub usage: BudgetUsage,
    pub journal: Vec<JournalEvent>,
}

#[derive(Debug, Clone)]
pub struct TestCaseReport {
    pub name: String,
    pub passed: bool,
    pub usage: BudgetUsage,
    pub error: Option<Diagnostic>,
    pub locals_snapshot: BTreeMap<String, JsonValue>,
    pub journal: Vec<JournalEvent>,
}

impl TestCaseReport {
    pub fn to_json(&self) -> JsonValue {
        let mut map = BTreeMap::new();
        map.insert("name".into(), JsonValue::from(self.name.clone()));
        map.insert("passed".into(), JsonValue::from(self.passed));
        map.insert("usage".into(), self.usage.to_json());
        if let Some(err) = &self.error {
            map.insert("error".into(), err.to_json());
        }
        if !self.locals_snapshot.is_empty() {
            map.insert(
                "locals_snapshot".into(),
                JsonValue::Object(self.locals_snapshot.clone()),
            );
        }
        map.insert(
            "journal".into(),
            JsonValue::Array(self.journal.iter().map(JournalEvent::to_json).collect()),
        );
        JsonValue::Object(map)
    }
}

#[derive(Debug, Clone)]
pub struct TestSuiteReport {
    pub ok: bool,
    pub file: String,
    pub total: usize,
    pub passed: usize,
    pub failed: usize,
    pub cases: Vec<TestCaseReport>,
}

impl TestSuiteReport {
    pub fn to_json(&self) -> JsonValue {
        JsonValue::object([
            ("ok", JsonValue::from(self.ok)),
            ("file", JsonValue::from(self.file.clone())),
            ("total", JsonValue::from(self.total)),
            ("passed", JsonValue::from(self.passed)),
            ("failed", JsonValue::from(self.failed)),
            (
                "cases",
                JsonValue::Array(self.cases.iter().map(TestCaseReport::to_json).collect()),
            ),
        ])
    }
}

pub fn run_tests(module: &CompiledModule) -> TestSuiteReport {
    let mut cases = Vec::with_capacity(module.tests.len());
    let mut passed = 0;

    for test in &module.tests {
        let mut host = MockHost::new();
        let budget = Budget {
            steps: 500_000,
            mem_bytes: 64 * 1024 * 1024,
            time_ms: 10_000,
            llm_calls: 100,
            tokens: 1_000_000,
        };
        let mut vm = Vm::new(module, &mut host, budget);
        match vm.exec_chunk(&test.chunk, Vec::new(), true) {
            Ok(_) => {
                passed += 1;
                let mut usage = vm.usage.clone();
                usage.elapsed_ms = vm.started.elapsed().as_millis() as u64;
                cases.push(TestCaseReport {
                    name: test.name.clone(),
                    passed: true,
                    usage,
                    error: None,
                    locals_snapshot: BTreeMap::new(),
                    journal: vm.host.journal().to_vec(),
                });
            }
            Err((diag, locals_snapshot)) => {
                let mut usage = vm.usage.clone();
                usage.elapsed_ms = vm.started.elapsed().as_millis() as u64;
                cases.push(TestCaseReport {
                    name: test.name.clone(),
                    passed: false,
                    usage,
                    error: Some(diag),
                    locals_snapshot,
                    journal: vm.host.journal().to_vec(),
                });
            }
        }
    }

    let total = cases.len();
    let failed = total - passed;
    TestSuiteReport {
        ok: failed == 0,
        file: module.file.clone(),
        total,
        passed,
        failed,
        cases,
    }
}

pub struct Vm<'a, H: HostRuntime> {
    module: &'a CompiledModule,
    pub host: &'a mut H,
    budget: Budget,
    pub usage: BudgetUsage,
    pub started: Instant,
}

impl<'a, H: HostRuntime> Vm<'a, H> {
    pub fn new(module: &'a CompiledModule, host: &'a mut H, budget: Budget) -> Self {
        Self {
            module,
            host,
            budget,
            usage: BudgetUsage::default(),
            started: Instant::now(),
        }
    }

    pub fn call_entry(
        &mut self,
        fn_name: &str,
        args: Vec<Value>,
    ) -> std::result::Result<RunResult, Diagnostic> {
        let val = self
            .invoke_fn(fn_name, args, &Span::synthetic(&self.module.file))
            .map_err(|(d, _)| d)?;
        let mut usage = self.usage.clone();
        usage.elapsed_ms = self.started.elapsed().as_millis() as u64;
        Ok(RunResult {
            value: val,
            usage,
            journal: self.host.journal().to_vec(),
        })
    }

    fn charge_step(&mut self, span: &Span) -> std::result::Result<(), Diagnostic> {
        self.usage.steps += 1;
        if self.usage.steps > self.budget.steps {
            return Err(Diagnostic::error(
                ErrorCode::RuntimeBudget,
                span.clone(),
                format!(
                    "Step budget exceeded ({} > limit {})",
                    self.usage.steps, self.budget.steps
                ),
            )
            .with_hint("Reduce iterations or increase `budget { steps: ... }` if justified."));
        }
        // Check wall clock periodically to keep overhead minimal.
        if self.usage.steps % 1024 == 0 {
            let elapsed = self.started.elapsed().as_millis() as u64;
            if elapsed > self.budget.time_ms {
                return Err(Diagnostic::error(
                    ErrorCode::RuntimeBudget,
                    span.clone(),
                    format!(
                        "Time budget exceeded ({elapsed}ms > limit {}ms)",
                        self.budget.time_ms
                    ),
                ));
            }
        }
        Ok(())
    }

    fn charge_mem(&mut self, bytes: u64, span: &Span) -> std::result::Result<(), Diagnostic> {
        if bytes > self.usage.peak_mem_bytes {
            self.usage.peak_mem_bytes = bytes;
        }
        if bytes > self.budget.mem_bytes {
            return Err(Diagnostic::error(
                ErrorCode::RuntimeBudget,
                span.clone(),
                format!(
                    "Memory budget exceeded ({bytes}B > limit {}B)",
                    self.budget.mem_bytes
                ),
            ));
        }
        Ok(())
    }

    fn invoke_fn(
        &mut self,
        name: &str,
        args: Vec<Value>,
        call_span: &Span,
    ) -> std::result::Result<Value, (Diagnostic, BTreeMap<String, JsonValue>)> {
        let func = self.module.functions.get(name).ok_or_else(|| {
            (
                Diagnostic::error(
                    ErrorCode::RuntimeError,
                    call_span.clone(),
                    format!("Runtime call to unknown function `{name}`"),
                ),
                BTreeMap::new(),
            )
        })?;

        // Enforce tightened function-level budget if stricter than current VM budget.
        let prev_budget = self.budget.clone();
        self.budget.steps = self.budget.steps.min(self.usage.steps.saturating_add(func.budget.steps));
        self.budget.mem_bytes = self.budget.mem_bytes.min(func.budget.mem_bytes);
        if func.budget.llm_calls > 0 {
            self.budget.llm_calls = self
                .budget
                .llm_calls
                .min(self.usage.llm_calls.saturating_add(func.budget.llm_calls));
        }
        if func.budget.tokens > 0 {
            self.budget.tokens = self
                .budget
                .tokens
                .min(self.usage.tokens.saturating_add(func.budget.tokens));
        }

        let ret_res = self.exec_chunk(&func.chunk, args.clone(), false);
        self.budget = prev_budget;
        let ret_val = ret_res?;

        // Evaluate `ensures` postcondition if present.
        if let Some(ens_chunk) = &func.ensures_chunk {
            let check_target = match &ret_val {
                Value::Result(Ok(inner)) => Some((**inner).clone()),
                Value::Result(Err(_)) => None,
                other => Some(other.clone()),
            };
            if let Some(bound_val) = check_target {
                let mut ens_args = args;
                ens_args.push(bound_val.clone());
                let pred = self.exec_chunk(ens_chunk, ens_args, false)?;
                if pred != Value::Bool(true) {
                    let mut snap = BTreeMap::new();
                    snap.insert("return_value".into(), bound_val.to_diagnostic_json());
                    return Err((
                        Diagnostic::error(
                            ErrorCode::EnsuresFailed,
                            func.span.clone(),
                            format!(
                                "Postcondition `ensures` failed on return of `{name}`"
                            ),
                        )
                        .with_found(format!("{bound_val:?}"))
                        .with_hint("Ensure the workflow output satisfies its declared `ensures` contract."),
                        snap,
                    ));
                }
            }
        }

        Ok(ret_val)
    }

    pub fn exec_chunk(
        &mut self,
        chunk: &Chunk,
        initial_args: Vec<Value>,
        is_test: bool,
    ) -> std::result::Result<Value, (Diagnostic, BTreeMap<String, JsonValue>)> {
        let mut locals = vec![Value::Unit; chunk.local_names.len()];
        for (i, v) in initial_args.into_iter().enumerate() {
            if i < locals.len() {
                locals[i] = v;
            }
        }
        let mut stack: Vec<Value> = Vec::new();
        let mut ip: usize = 0;

        while ip < chunk.ops.len() {
            let span = &chunk.spans[ip];
            if let Err(d) = self.charge_step(span) {
                return Err((d, snapshot_locals(&chunk.local_names, &locals)));
            }
            let op = &chunk.ops[ip];
            ip += 1;

            match op {
                Op::PushConst(v) => stack.push(v.clone()),
                Op::Pop => {
                    stack.pop();
                }
                Op::Dup => {
                    let top = stack.last().cloned().unwrap_or(Value::Unit);
                    stack.push(top);
                }
                Op::LoadLocal(slot) => stack.push(locals[*slot].clone()),
                Op::StoreLocal(slot) => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    if let Err(d) = self.charge_mem(v.estimated_bytes(), span) {
                        return Err((d, snapshot_locals(&chunk.local_names, &locals)));
                    }
                    locals[*slot] = v;
                }
                Op::Neg => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let res = match v {
                        Value::Int(n) => Value::Int(-n),
                        Value::Float(n) => Value::Float(-n),
                        other => {
                            return Err((
                                runtime_err(span, format!("Cannot negate {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    stack.push(res);
                }
                Op::Not => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    match v {
                        Value::Bool(b) => stack.push(Value::Bool(!b)),
                        other => {
                            return Err((
                                runtime_err(span, format!("Expected Bool for `!`, got {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    }
                }
                Op::Add => {
                    let r = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let l = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let out = match (l, r) {
                        (Value::Int(a), Value::Int(b)) => Value::Int(a.saturating_add(b)),
                        (Value::Float(a), Value::Float(b)) => Value::Float(a + b),
                        (Value::String(a), Value::String(b)) => Value::String(format!("{a}{b}")),
                        (a, b) => {
                            return Err((
                                runtime_err(span, format!("Cannot add {a:?} and {b:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    if let Err(d) = self.charge_mem(out.estimated_bytes(), span) {
                        return Err((d, snapshot_locals(&chunk.local_names, &locals)));
                    }
                    stack.push(out);
                }
                Op::Sub => {
                    let r = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let l = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let out = match (l, r) {
                        (Value::Int(a), Value::Int(b)) => Value::Int(a.saturating_sub(b)),
                        (Value::Float(a), Value::Float(b)) => Value::Float(a - b),
                        (a, b) => {
                            return Err((
                                runtime_err(span, format!("Cannot sub {a:?} and {b:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    stack.push(out);
                }
                Op::Mul => {
                    let r = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let l = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let out = match (l, r) {
                        (Value::Int(a), Value::Int(b)) => Value::Int(a.saturating_mul(b)),
                        (Value::Float(a), Value::Float(b)) => Value::Float(a * b),
                        (a, b) => {
                            return Err((
                                runtime_err(span, format!("Cannot mul {a:?} and {b:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    stack.push(out);
                }
                Op::Div => {
                    let r = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let l = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let out = match (l, r) {
                        (Value::Int(_), Value::Int(0)) => {
                            return Err((
                                runtime_err(span, "Division by zero"),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                        (Value::Int(a), Value::Int(b)) => Value::Int(a / b),
                        (Value::Float(a), Value::Float(b)) => Value::Float(a / b),
                        (a, b) => {
                            return Err((
                                runtime_err(span, format!("Cannot div {a:?} and {b:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    stack.push(out);
                }
                Op::Mod => {
                    let r = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let l = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let out = match (l, r) {
                        (Value::Int(_), Value::Int(0)) => {
                            return Err((
                                runtime_err(span, "Modulo by zero"),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                        (Value::Int(a), Value::Int(b)) => Value::Int(a % b),
                        (a, b) => {
                            return Err((
                                runtime_err(span, format!("Cannot mod {a:?} and {b:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    stack.push(out);
                }
                Op::Eq => {
                    let r = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let l = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    stack.push(Value::Bool(l == r));
                }
                Op::Ne => {
                    let r = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let l = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    stack.push(Value::Bool(l != r));
                }
                Op::Lt | Op::Le | Op::Gt | Op::Ge => {
                    let r = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let l = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let ord = match (&l, &r) {
                        (Value::Int(a), Value::Int(b)) => a.cmp(b),
                        (Value::Float(a), Value::Float(b)) => {
                            a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
                        }
                        (Value::String(a), Value::String(b)) => a.cmp(b),
                        (Value::DurationMs(a), Value::DurationMs(b)) => a.cmp(b),
                        _ => {
                            return Err((
                                runtime_err(span, format!("Cannot compare {l:?} and {r:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    let b = match op {
                        Op::Lt => ord.is_lt(),
                        Op::Le => ord.is_le(),
                        Op::Gt => ord.is_gt(),
                        Op::Ge => ord.is_ge(),
                        _ => unreachable!(),
                    };
                    stack.push(Value::Bool(b));
                }
                Op::MakeList(n) => {
                    let items = pop_n(&mut stack, *n, span, &chunk.local_names, &locals)?;
                    let list = Value::List(items);
                    if let Err(d) = self.charge_mem(list.estimated_bytes(), span) {
                        return Err((d, snapshot_locals(&chunk.local_names, &locals)));
                    }
                    stack.push(list);
                }
                Op::MakeMap(n) => {
                    let raw = pop_n(&mut stack, n * 2, span, &chunk.local_names, &locals)?;
                    let mut map = BTreeMap::new();
                    let mut it = raw.into_iter();
                    while let (Some(k), Some(v)) = (it.next(), it.next()) {
                        let key = match k {
                            Value::String(s) => s,
                            other => {
                                return Err((
                                    runtime_err(span, format!("Map key must be String, got {other:?}")),
                                    snapshot_locals(&chunk.local_names, &locals),
                                ));
                            }
                        };
                        map.insert(key, v);
                    }
                    let mval = Value::Map(map);
                    if let Err(d) = self.charge_mem(mval.estimated_bytes(), span) {
                        return Err((d, snapshot_locals(&chunk.local_names, &locals)));
                    }
                    stack.push(mval);
                }
                Op::MakeRecord {
                    type_name,
                    field_names,
                } => {
                    let vals = pop_n(&mut stack, field_names.len(), span, &chunk.local_names, &locals)?;
                    let mut fields = BTreeMap::new();
                    for (k, v) in field_names.iter().zip(vals.into_iter()) {
                        fields.insert(k.clone(), v);
                    }
                    stack.push(Value::Record {
                        type_name: type_name.clone(),
                        fields,
                    });
                }
                Op::MakeEnum {
                    enum_name,
                    variant,
                    has_payload,
                } => {
                    let payload = if *has_payload {
                        Some(Box::new(pop_val(&mut stack, span, &chunk.local_names, &locals)?))
                    } else {
                        None
                    };
                    stack.push(Value::Enum {
                        enum_name: enum_name.clone(),
                        variant: variant.clone(),
                        payload,
                    });
                }
                Op::MakeOk => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    stack.push(Value::Result(Ok(Box::new(v))));
                }
                Op::MakeErr => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    stack.push(Value::Result(Err(Box::new(v))));
                }
                Op::MakeSome => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    stack.push(Value::Option(Some(Box::new(v))));
                }
                Op::MakeNone => stack.push(Value::Option(None)),
                Op::MakePath => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    match v {
                        Value::String(s) | Value::Path(s) => stack.push(Value::Path(s)),
                        other => {
                            return Err((
                                runtime_err(span, format!("Path expects String, got {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    }
                }
                Op::GetField(field) => {
                    let obj = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    match obj {
                        Value::Record { fields, type_name } => {
                            let val = fields.get(field).cloned().ok_or_else(|| {
                                (
                                    runtime_err(
                                        span,
                                        format!("Missing field `{field}` on `{type_name}`"),
                                    ),
                                    snapshot_locals(&chunk.local_names, &locals),
                                )
                            })?;
                            stack.push(val);
                        }
                        other => {
                            return Err((
                                runtime_err(span, format!("Cannot access `.{field}` on {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    }
                }
                Op::Index => {
                    let idx = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let obj = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    match (obj, idx) {
                        (Value::List(xs), Value::Int(i)) => {
                            if i < 0 || (i as usize) >= xs.len() {
                                return Err((
                                    runtime_err(
                                        span,
                                        format!("Index {i} out of bounds for list of len {}", xs.len()),
                                    ),
                                    snapshot_locals(&chunk.local_names, &locals),
                                ));
                            }
                            stack.push(xs[i as usize].clone());
                        }
                        (Value::Map(m), Value::String(k)) => {
                            let v = m.get(&k).cloned().ok_or_else(|| {
                                (
                                    runtime_err(span, format!("Key `{k}` not found in Map")),
                                    snapshot_locals(&chunk.local_names, &locals),
                                )
                            })?;
                            stack.push(v);
                        }
                        (o, i) => {
                            return Err((
                                runtime_err(span, format!("Cannot index {o:?} with {i:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    }
                }
                Op::ListPushLocal(slot) => {
                    let item = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    if let Value::List(xs) = &mut locals[*slot] {
                        xs.push(item);
                        let est = locals[*slot].estimated_bytes();
                        if let Err(d) = self.charge_mem(est, span) {
                            return Err((d, snapshot_locals(&chunk.local_names, &locals)));
                        }
                        stack.push(Value::Unit);
                    } else {
                        return Err((
                            runtime_err(span, "`.push` target is not a List"),
                            snapshot_locals(&chunk.local_names, &locals),
                        ));
                    }
                }
                Op::MapSetLocal(slot) => {
                    let val = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let key = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    if let (Value::Map(m), Value::String(k)) = (&mut locals[*slot], key) {
                        m.insert(k, val);
                        let est = locals[*slot].estimated_bytes();
                        if let Err(d) = self.charge_mem(est, span) {
                            return Err((d, snapshot_locals(&chunk.local_names, &locals)));
                        }
                        stack.push(Value::Unit);
                    } else {
                        return Err((
                            runtime_err(span, "`.set` target is not a Map or key is not String"),
                            snapshot_locals(&chunk.local_names, &locals),
                        ));
                    }
                }
                Op::Jump(target) => ip = *target,
                Op::JumpIfFalse(target) => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    if v == Value::Bool(false) {
                        ip = *target;
                    }
                }
                Op::JumpIfTrue(target) => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    if v == Value::Bool(true) {
                        ip = *target;
                    }
                }
                Op::TryUnwrap => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    match v {
                        Value::Result(Ok(inner)) => stack.push(*inner),
                        Value::Result(Err(err_val)) => {
                            if is_test {
                                return Err((
                                    Diagnostic::error(
                                        ErrorCode::RuntimeError,
                                        span.clone(),
                                        format!("`?` unwrapped `Err({err_val:?})` inside test"),
                                    ),
                                    snapshot_locals(&chunk.local_names, &locals),
                                ));
                            } else {
                                return Ok(Value::Result(Err(err_val)));
                            }
                        }
                        other => {
                            return Err((
                                runtime_err(span, format!("`?` expected Result, got {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    }
                }
                Op::Return => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    return Ok(v);
                }
                Op::CheckVariant { enum_name, variant } => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let matched = match (&v, enum_name) {
                        (Value::Option(Some(_)), None) if variant == "Some" => true,
                        (Value::Option(None), None) if variant == "None" => true,
                        (Value::Result(Ok(_)), None) if variant == "Ok" => true,
                        (Value::Result(Err(_)), None) if variant == "Err" => true,
                        (
                            Value::Enum {
                                enum_name: en,
                                variant: vn,
                                ..
                            },
                            Some(exp_en),
                        ) => en == exp_en && vn == variant,
                        (Value::Enum { variant: vn, .. }, None) => vn == variant,
                        _ => false,
                    };
                    stack.push(Value::Bool(matched));
                }
                Op::UnwrapVariantPayload => {
                    let v = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let inner = match v {
                        Value::Option(Some(x)) => *x,
                        Value::Result(Ok(x)) | Value::Result(Err(x)) => *x,
                        Value::Enum {
                            payload: Some(x), ..
                        } => *x,
                        other => {
                            return Err((
                                runtime_err(span, format!("No payload on variant {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    stack.push(inner);
                }
                Op::CallFn { name, argc } => {
                    let args = pop_n(&mut stack, *argc, span, &chunk.local_names, &locals)?;
                    let res = self.invoke_fn(name, args, span)?;
                    stack.push(res);
                }
                Op::CallBuiltin { name, argc } => {
                    let args = pop_n(&mut stack, *argc, span, &chunk.local_names, &locals)?;
                    let res = exec_builtin(name, args, span)
                        .map_err(|d| (d, snapshot_locals(&chunk.local_names, &locals)))?;
                    stack.push(res);
                }
                Op::CallMethod { method, argc } => {
                    let args = pop_n(&mut stack, *argc, span, &chunk.local_names, &locals)?;
                    let obj = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let res = exec_method(obj, method, args, span)
                        .map_err(|d| (d, snapshot_locals(&chunk.local_names, &locals)))?;
                    stack.push(res);
                }
                Op::CallHost {
                    namespace,
                    action,
                    argc,
                } => {
                    let args = pop_n(&mut stack, *argc, span, &chunk.local_names, &locals)?;
                    let res = self
                        .host
                        .call_host(namespace, action, args, span)
                        .map_err(|d| (d, snapshot_locals(&chunk.local_names, &locals)))?;
                    stack.push(res);
                }
                Op::Infer {
                    has_system,
                    has_retries,
                    output_type,
                } => {
                    let retries = if *has_retries {
                        match pop_val(&mut stack, span, &chunk.local_names, &locals)? {
                            Value::Int(n) => n,
                            _ => 0,
                        }
                    } else {
                        0
                    };
                    let input_val = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let prompt = match pop_val(&mut stack, span, &chunk.local_names, &locals)? {
                        Value::String(s) => s,
                        other => {
                            return Err((
                                runtime_err(span, format!("infer.prompt expected String, got {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    let system = if *has_system {
                        match pop_val(&mut stack, span, &chunk.local_names, &locals)? {
                            Value::String(s) => Some(s),
                            _ => None,
                        }
                    } else {
                        None
                    };
                    let model = match pop_val(&mut stack, span, &chunk.local_names, &locals)? {
                        Value::String(s) => s,
                        other => {
                            return Err((
                                runtime_err(span, format!("infer.model expected String, got {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };

                    // Enforce LLM call budget
                    self.usage.llm_calls += 1;
                    if self.usage.llm_calls > self.budget.llm_calls {
                        return Err((
                            Diagnostic::error(
                                ErrorCode::RuntimeBudget,
                                span.clone(),
                                format!(
                                    "LLM call budget exceeded ({} > limit {})",
                                    self.usage.llm_calls, self.budget.llm_calls
                                ),
                            ),
                            snapshot_locals(&chunk.local_names, &locals),
                        ));
                    }

                    let input_json = input_val.to_safe_json().map_err(|msg| {
                        (
                            Diagnostic::error(ErrorCode::SecretLeak, span.clone(), msg),
                            snapshot_locals(&chunk.local_names, &locals),
                        )
                    })?;

                    let req = InferRequest {
                        model,
                        system,
                        prompt,
                        input: input_json,
                        output_type: output_type.clone(),
                        output_schema: output_type.to_json_schema(&self.module.type_defs),
                        retries,
                    };
                    let (val, used_tokens) = self
                        .host
                        .infer(req, &self.module.type_defs, span)
                        .map_err(|d| (d, snapshot_locals(&chunk.local_names, &locals)))?;
                    self.usage.tokens += used_tokens;
                    if self.budget.tokens > 0 && self.usage.tokens > self.budget.tokens {
                        return Err((
                            Diagnostic::error(
                                ErrorCode::RuntimeBudget,
                                span.clone(),
                                format!(
                                    "Token budget exceeded ({} > limit {})",
                                    self.usage.tokens, self.budget.tokens
                                ),
                            ),
                            snapshot_locals(&chunk.local_names, &locals),
                        ));
                    }
                    stack.push(val);
                }
                Op::Forge {
                    grant_caps,
                    has_require_tests,
                } => {
                    let require_tests = if *has_require_tests {
                        pop_val(&mut stack, span, &chunk.local_names, &locals)? == Value::Bool(true)
                    } else {
                        true
                    };
                    let source = match pop_val(&mut stack, span, &chunk.local_names, &locals)? {
                        Value::String(s) => s,
                        other => {
                            return Err((
                                runtime_err(span, format!("forge.source expected String, got {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    let name = match pop_val(&mut stack, span, &chunk.local_names, &locals)? {
                        Value::String(s) => s,
                        other => {
                            return Err((
                                runtime_err(span, format!("forge.name expected String, got {other:?}")),
                                snapshot_locals(&chunk.local_names, &locals),
                            ));
                        }
                    };
                    let req = ForgeRequest {
                        name,
                        source,
                        grant_caps: grant_caps.clone(),
                        require_tests,
                    };
                    let res = self
                        .host
                        .forge(req, span)
                        .map_err(|d| (d, snapshot_locals(&chunk.local_names, &locals)))?;
                    stack.push(res);
                }
                Op::RegisterMock {
                    namespace,
                    action,
                    argc,
                } => {
                    let response = pop_val(&mut stack, span, &chunk.local_names, &locals)?;
                    let args = pop_n(&mut stack, *argc, span, &chunk.local_names, &locals)?;
                    self.host
                        .register_mock(namespace.clone(), action.clone(), args, response);
                }
                Op::Assert {
                    has_message,
                    span: aspan,
                } => {
                    let msg = if *has_message {
                        match pop_val(&mut stack, aspan, &chunk.local_names, &locals)? {
                            Value::String(s) => Some(s),
                            other => Some(format!("{other}")),
                        }
                    } else {
                        None
                    };
                    let cond = pop_val(&mut stack, aspan, &chunk.local_names, &locals)?;
                    if cond != Value::Bool(true) {
                        let text = msg.unwrap_or_else(|| "Assertion failed".into());
                        return Err((
                            Diagnostic::error(ErrorCode::AssertFailed, aspan.clone(), text),
                            snapshot_locals(&chunk.local_names, &locals),
                        ));
                    }
                }
            }
        }

        Ok(Value::Unit)
    }
}

fn pop_val(
    stack: &mut Vec<Value>,
    span: &Span,
    local_names: &[String],
    locals: &[Value],
) -> std::result::Result<Value, (Diagnostic, BTreeMap<String, JsonValue>)> {
    stack.pop().ok_or_else(|| {
        (
            runtime_err(span, "VM stack underflow"),
            snapshot_locals(local_names, locals),
        )
    })
}

fn pop_n(
    stack: &mut Vec<Value>,
    n: usize,
    span: &Span,
    local_names: &[String],
    locals: &[Value],
) -> std::result::Result<Vec<Value>, (Diagnostic, BTreeMap<String, JsonValue>)> {
    if stack.len() < n {
        return Err((
            runtime_err(span, "VM stack underflow"),
            snapshot_locals(local_names, locals),
        ));
    }
    let split = stack.len() - n;
    Ok(stack.split_off(split))
}

fn snapshot_locals(names: &[String], locals: &[Value]) -> BTreeMap<String, JsonValue> {
    let mut map = BTreeMap::new();
    for (n, v) in names.iter().zip(locals.iter()) {
        if !n.starts_with("__") {
            map.insert(n.clone(), v.to_diagnostic_json());
        }
    }
    map
}

fn runtime_err(span: &Span, msg: impl Into<String>) -> Diagnostic {
    Diagnostic::error(ErrorCode::RuntimeError, span.clone(), msg)
}

fn exec_builtin(name: &str, args: Vec<Value>, span: &Span) -> std::result::Result<Value, Diagnostic> {
    match name {
        "int_to_string" => match &args[0] {
            Value::Int(n) => Ok(Value::String(n.to_string())),
            other => Err(runtime_err(span, format!("int_to_string expected Int, got {other:?}"))),
        },
        "string_to_int" => match &args[0] {
            Value::String(s) => match s.trim().parse::<i64>() {
                Ok(n) => Ok(Value::Result(Ok(Box::new(Value::Int(n))))),
                Err(e) => Ok(Value::Result(Err(Box::new(Value::String(e.to_string()))))),
            },
            other => Err(runtime_err(span, format!("string_to_int expected String, got {other:?}"))),
        },
        "json.encode" => match args[0].to_safe_json() {
            Ok(j) => Ok(Value::String(j.to_string())),
            Err(msg) => Err(Diagnostic::error(ErrorCode::SecretLeak, span.clone(), msg)),
        },
        _ => Err(runtime_err(span, format!("Unknown builtin `{name}`"))),
    }
}

fn exec_method(
    obj: Value,
    method: &str,
    args: Vec<Value>,
    span: &Span,
) -> std::result::Result<Value, Diagnostic> {
    match obj {
        Value::String(s) => match method {
            "len" => Ok(Value::Int(s.chars().count() as i64)),
            "trim" => Ok(Value::String(s.trim().to_string())),
            "to_lower" => Ok(Value::String(s.to_lowercase())),
            "to_upper" => Ok(Value::String(s.to_uppercase())),
            "contains" => match &args[0] {
                Value::String(pat) => Ok(Value::Bool(s.contains(pat.as_str()))),
                _ => Err(runtime_err(span, "String.contains expects String")),
            },
            "starts_with" => match &args[0] {
                Value::String(pat) => Ok(Value::Bool(s.starts_with(pat.as_str()))),
                _ => Err(runtime_err(span, "String.starts_with expects String")),
            },
            "ends_with" => match &args[0] {
                Value::String(pat) => Ok(Value::Bool(s.ends_with(pat.as_str()))),
                _ => Err(runtime_err(span, "String.ends_with expects String")),
            },
            "split" => match &args[0] {
                Value::String(sep) => Ok(Value::List(
                    s.split(sep.as_str())
                        .map(|p| Value::String(p.to_string()))
                        .collect(),
                )),
                _ => Err(runtime_err(span, "String.split expects String")),
            },
            "replace" => match (&args[0], &args[1]) {
                (Value::String(from), Value::String(to)) => {
                    Ok(Value::String(s.replace(from.as_str(), to.as_str())))
                }
                _ => Err(runtime_err(span, "String.replace expects (String, String)")),
            },
            _ => Err(runtime_err(span, format!("Unknown String method `.{method}`"))),
        },
        Value::List(xs) => match method {
            "len" => Ok(Value::Int(xs.len() as i64)),
            "is_empty" => Ok(Value::Bool(xs.is_empty())),
            "get" => match &args[0] {
                Value::Int(i) if *i >= 0 && (*i as usize) < xs.len() => {
                    Ok(Value::Option(Some(Box::new(xs[*i as usize].clone()))))
                }
                Value::Int(_) => Ok(Value::Option(None)),
                _ => Err(runtime_err(span, "List.get expects Int")),
            },
            "contains" => Ok(Value::Bool(xs.contains(&args[0]))),
            "join" => match &args[0] {
                Value::String(sep) => {
                    let parts: Vec<String> = xs
                        .into_iter()
                        .map(|v| match v {
                            Value::String(s) => s,
                            other => format!("{other}"),
                        })
                        .collect();
                    Ok(Value::String(parts.join(sep)))
                }
                _ => Err(runtime_err(span, "List.join expects String")),
            },
            _ => Err(runtime_err(span, format!("Unknown List method `.{method}`"))),
        },
        Value::Map(m) => match method {
            "len" => Ok(Value::Int(m.len() as i64)),
            "keys" => Ok(Value::List(m.keys().cloned().map(Value::String).collect())),
            "contains_key" => match &args[0] {
                Value::String(k) => Ok(Value::Bool(m.contains_key(k))),
                _ => Err(runtime_err(span, "Map.contains_key expects String")),
            },
            "get" => match &args[0] {
                Value::String(k) => Ok(Value::Option(m.get(k).cloned().map(Box::new))),
                _ => Err(runtime_err(span, "Map.get expects String")),
            },
            _ => Err(runtime_err(span, format!("Unknown Map method `.{method}`"))),
        },
        Value::Path(p) => match method {
            "to_string" => Ok(Value::String(p)),
            "join" => match &args[0] {
                Value::String(seg) => {
                    let joined = std::path::Path::new(&p).join(seg);
                    Ok(Value::Path(joined.to_string_lossy().into_owned()))
                }
                _ => Err(runtime_err(span, "Path.join expects String")),
            },
            "file_name" => {
                let name = std::path::Path::new(&p)
                    .file_name()
                    .map(|s| Box::new(Value::String(s.to_string_lossy().into_owned())));
                Ok(Value::Option(name))
            }
            "extension" => {
                let ext = std::path::Path::new(&p)
                    .extension()
                    .map(|s| Box::new(Value::String(s.to_string_lossy().into_owned())));
                Ok(Value::Option(ext))
            }
            _ => Err(runtime_err(span, format!("Unknown Path method `.{method}`"))),
        },
        Value::Option(opt) => match method {
            "is_some" => Ok(Value::Bool(opt.is_some())),
            "is_none" => Ok(Value::Bool(opt.is_none())),
            "unwrap_or" => Ok(opt.map(|b| *b).unwrap_or_else(|| args[0].clone())),
            _ => Err(runtime_err(span, format!("Unknown Option method `.{method}`"))),
        },
        Value::Result(res) => match method {
            "is_ok" => Ok(Value::Bool(res.is_ok())),
            "is_err" => Ok(Value::Bool(res.is_err())),
            "unwrap_or" => Ok(res.map(|b| *b).unwrap_or_else(|_| args[0].clone())),
            _ => Err(runtime_err(span, format!("Unknown Result method `.{method}`"))),
        },
        other => Err(runtime_err(
            span,
            format!("Cannot invoke `.{method}` on {other:?}"),
        )),
    }
}
