use aule_diag::Span;

#[derive(Debug, Clone, PartialEq)]
pub struct Module {
    pub file: String,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Item {
    Use(UseDecl),
    Type(TypeDecl),
    Enum(EnumDecl),
    Fn(FnDecl),
    Test(TestDecl),
}

#[derive(Debug, Clone, PartialEq)]
pub struct UseDecl {
    pub module_name: String,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeDecl {
    pub name: String,
    pub fields: Vec<FieldDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FieldDecl {
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnumDecl {
    pub name: String,
    pub variants: Vec<VariantDecl>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct VariantDecl {
    pub name: String,
    pub payload: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FnKind {
    Pure,
    Tool,
    Workflow,
}

impl FnKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            FnKind::Pure => "pure",
            FnKind::Tool => "tool",
            FnKind::Workflow => "workflow",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Param {
    pub name: String,
    pub ty: TypeExpr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CapExpr {
    pub namespace: String,
    pub action: String,
    pub arg: Option<Expr>,
    pub span: Span,
}

impl CapExpr {
    pub fn key(&self) -> String {
        format!("{}.{}", self.namespace, self.action)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct BudgetEntry {
    pub key: String,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BudgetSpec {
    pub entries: Vec<BudgetEntry>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnsuresClause {
    pub param: String,
    pub expr: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct FnDecl {
    pub kind: FnKind,
    pub name: String,
    pub params: Vec<Param>,
    pub ret_type: TypeExpr,
    pub requires: Vec<CapExpr>,
    pub budget: Option<BudgetSpec>,
    pub ensures: Option<EnsuresClause>,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TestDecl {
    pub name: String,
    pub body: Block,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TypeExpr {
    pub name: String,
    pub args: Vec<TypeExpr>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Block {
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Stmt {
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum StmtKind {
    Let {
        name: String,
        mutable: bool,
        ty: Option<TypeExpr>,
        value: Expr,
    },
    Assign {
        name: String,
        value: Expr,
    },
    Return(Option<Expr>),
    If {
        cond: Expr,
        then_block: Block,
        else_branch: Option<ElseBranch>,
    },
    For {
        var: String,
        iter: Expr,
        body: Block,
    },
    LoopMax {
        max: i64,
        body: Block,
    },
    Break,
    Continue,
    Mock {
        namespace: String,
        action: String,
        args: Vec<CallArg>,
        response: Expr,
    },
    Assert {
        cond: Expr,
        message: Option<Expr>,
    },
    Expr(Expr),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ElseBranch {
    Block(Block),
    If(Box<Stmt>),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Expr {
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CallArg {
    pub name: Option<String>,
    pub value: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MatchArm {
    pub pattern: Pattern,
    pub body: Expr,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pattern {
    pub kind: PatternKind,
    pub span: Span,
}

#[derive(Debug, Clone, PartialEq)]
pub enum PatternKind {
    Wildcard,
    Ident(String),
    Int(i64),
    Bool(bool),
    String(String),
    Variant {
        enum_name: Option<String>,
        variant: String,
        inner: Option<Box<Pattern>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnaryOp {
    Neg,
    Not,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryOp {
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
    And,
    Or,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ExprKind {
    Int(i64),
    Float(f64),
    Bool(bool),
    String(String),
    BytesSize(u64),
    DurationMs(u64),
    Unit,
    Ident(String),
    EnumVariant {
        enum_name: String,
        variant: String,
        payload: Option<Box<Expr>>,
    },
    List(Vec<Expr>),
    Map(Vec<(Expr, Expr)>),
    RecordLit {
        name: String,
        fields: Vec<(String, Expr)>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<CallArg>,
    },
    FieldAccess {
        object: Box<Expr>,
        field: String,
    },
    Index {
        object: Box<Expr>,
        index: Box<Expr>,
    },
    Unary {
        op: UnaryOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinaryOp,
        left: Box<Expr>,
        right: Box<Expr>,
    },
    Try(Box<Expr>),
    Match {
        scrutinee: Box<Expr>,
        arms: Vec<MatchArm>,
    },
    Infer {
        model: Box<Expr>,
        system: Option<Box<Expr>>,
        prompt: Box<Expr>,
        input: Box<Expr>,
        output: TypeExpr,
        retries: Option<Box<Expr>>,
    },
    Forge {
        name: Box<Expr>,
        source: Box<Expr>,
        grant: Vec<CapExpr>,
        require_tests: Option<Box<Expr>>,
    },
    Return(Option<Box<Expr>>),
    Block(Block),
}
