//! The recovery gate of RFC-0015 §4.14 #4: deleting any one `;` token of
//! `examples/` and the `std` sources gives exactly one of three results.
//!
//! - *optional*: the `;` followed a block statement. No diagnostic, and the
//!   same AST, except that the block becomes open-ended when the statement
//!   is an `if` or a `match` and the block's last item (§4.5 #1, §4.7 #2);
//!   after `while` and `for`, nothing changes.
//! - *becomes a tail*: the `;` ended its block's last expression statement,
//!   which is now the tail, alone or joined with a tail that starts with `-`
//!   or `+`. No diagnostic.
//! - *recognizable missing `;`*: exactly one diagnostic, `` expected `;`
//!   after <what>, found <token> ``, at the first token after the deleted
//!   `;`: with `line_start`, the label sits at the end of the token before
//!   it, otherwise on it (§4.10 #1). The declarations after the one that held
//!   the `;` parse to the same AST as before.
//!
//! What a deletion must give is decided from the AST of the unchanged file;
//! the hand-written cases cover layouts the corpus may lack.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use typhoon_ast::{Block, Expr, ExprKind, ImportDecl, Item, Module, ReflectStmt, Stmt, StmtKind};
use typhoon_diag::{Diagnostic, Diagnostics, FileId, Span};
use typhoon_lexer::{Token, TokenKind};

const FILE: FileId = FileId(0);

/// What deleting a `;` must give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Expected {
    /// The `;` follows a block statement; `opens` when its block becomes
    /// open-ended.
    Optional { opens: bool },
    /// The `;` ends the expression statement that becomes the tail.
    Tail,
    /// `` expected `;` after <what> ``.
    Missing(&'static str),
}

/// How many deletions fell into each class.
#[derive(Debug, Default)]
struct Counts {
    files: usize,
    optional: usize,
    opens: usize,
    tail: usize,
    missing: usize,
}

impl Counts {
    fn add(&mut self, expected: Expected) {
        match expected {
            Expected::Optional { opens } => {
                self.optional += 1;
                self.opens += usize::from(opens);
            }
            Expected::Tail => self.tail += 1,
            Expected::Missing(_) => self.missing += 1,
        }
    }

    fn total(&self) -> usize {
        self.optional + self.tail + self.missing
    }
}

/// The `.ty` files of `examples/` and the `std` sources, sorted.
fn corpus() -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in ["examples", "crates/std-sources"] {
        collect_sources(&repo_root().join(dir), &mut files);
    }
    files.sort();
    files
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn collect_sources(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display()));
    for entry in entries {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            collect_sources(&path, out);
        } else if path.extension().is_some_and(|ext| ext == "ty") {
            out.push(path);
        }
    }
}

fn tokenize(src: &str) -> Vec<Token> {
    let mut diags = Diagnostics::new();
    typhoon_lexer::tokenize(FILE, src, &mut diags)
}

fn parse(src: &str) -> (Module, Vec<Diagnostic>) {
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(FILE, src, &mut diags);
    (module, diags.iter().cloned().collect())
}

/// The AST dump without spans, which the deletion shifts.
fn dump_without_spans(module: &Module) -> String {
    let dump = typhoon_ast::dump(module);
    let lines = dump
        .lines()
        .map(|line| line.rfind(" @").map_or(line, |at| &line[..at]));
    lines.collect::<Vec<_>>().join("\n")
}

fn without_open_ends(dump: &str) -> String {
    let lines = dump
        .lines()
        .map(|line| line.strip_suffix(" (open end)").unwrap_or(line));
    lines.collect::<Vec<_>>().join("\n")
}

/// The declarations of `module` that start at `from` or later, dumped.
fn declarations_from(module: &Module, from: u32) -> String {
    let after = Module {
        imports: module
            .imports
            .iter()
            .filter(|i| i.span.start >= from)
            .cloned()
            .collect(),
        items: module
            .items
            .iter()
            .filter(|i| i.span().start >= from)
            .cloned()
            .collect(),
        span: module.span,
    };
    dump_without_spans(&after)
}

/// What deleting each `;` that ends a statement of `module` must give, by
/// the offset of the `;`.
fn statement_semis(module: &Module, tokens: &[Token]) -> HashMap<u32, Expected> {
    let mut out = HashMap::new();
    for item in &module.items {
        let bodies: Vec<&Block> = match item {
            Item::Fn(decl) => vec![&decl.body],
            Item::Impl(decl) => decl.methods.iter().map(|m| &m.body).collect(),
            Item::Trait(decl) => decl
                .methods
                .iter()
                .filter(|m| m.has_body)
                .map(|m| &m.decl.body)
                .collect(),
            _ => Vec::new(),
        };
        for body in bodies {
            block_semis(body, tokens, &mut out);
        }
    }
    out
}

fn block_semis(block: &Block, tokens: &[Token], out: &mut HashMap<u32, Expected>) {
    let count = block.stmts.len();
    for (index, stmt) in block.stmts.iter().enumerate() {
        if let Some(semi) = stmt.semi {
            out.insert(
                semi.start,
                expected(stmt, index + 1 == count, block, tokens),
            );
        }
        for nested in nested_blocks(stmt) {
            block_semis(nested, tokens, out);
        }
    }
    for nested in block.tail.as_deref().map(value_blocks).unwrap_or_default() {
        block_semis(nested, tokens, out);
    }
}

/// What deleting the `;` of `stmt`, the last statement of `block` when
/// `last`, must give.
fn expected(stmt: &Stmt, last: bool, block: &Block, tokens: &[Token]) -> Expected {
    let final_item = last && block.tail.is_none();
    let signed_tail = block
        .tail
        .as_deref()
        .is_some_and(|tail| starts_with_sign(tail, tokens));
    match &stmt.kind {
        StmtKind::If { .. } | StmtKind::Match { .. } => Expected::Optional { opens: final_item },
        StmtKind::While { .. } | StmtKind::For { .. } => Expected::Optional { opens: false },
        // RFC-0016 §4.2 #2: like `if` and `match`, except `const for`.
        StmtKind::Reflect(reflect) => Expected::Optional {
            opens: final_item && !matches!(**reflect, ReflectStmt::ConstFor(_)),
        },
        StmtKind::Expr(_) if final_item || (last && signed_tail) => Expected::Tail,
        StmtKind::Expr(_) => Expected::Missing("an expression statement"),
        StmtKind::Let { .. } => Expected::Missing("a `let` declaration"),
        StmtKind::Assign { .. } | StmtKind::AugAssign { .. } => Expected::Missing("an assignment"),
        StmtKind::Return(_) => Expected::Missing("`return`"),
        StmtKind::Break => Expected::Missing("`break`"),
        StmtKind::Continue => Expected::Missing("`continue`"),
    }
}

fn starts_with_sign(expr: &Expr, tokens: &[Token]) -> bool {
    tokens
        .iter()
        .find(|t| t.span.start == expr.span.start)
        .is_some_and(|t| matches!(t.kind, TokenKind::Minus | TokenKind::Plus))
}

fn nested_blocks(stmt: &Stmt) -> Vec<&Block> {
    match &stmt.kind {
        StmtKind::If {
            then, elifs, else_, ..
        } => std::iter::once(then)
            .chain(elifs.iter().map(|elif| &elif.body))
            .chain(else_)
            .collect(),
        StmtKind::While { body, .. } | StmtKind::For { body, .. } => vec![body],
        StmtKind::Match { arms, .. } => arms.iter().map(|arm| &arm.body).collect(),
        StmtKind::Let {
            value: Some(value), ..
        }
        | StmtKind::Return(Some(value))
        | StmtKind::Assign { value, .. } => value_blocks(value),
        _ => Vec::new(),
    }
}

/// The blocks of an `if` or `match` expression.
fn value_blocks(expr: &Expr) -> Vec<&Block> {
    match &expr.kind {
        ExprKind::If {
            then, elifs, else_, ..
        } => std::iter::once(&**then)
            .chain(elifs.iter().map(|elif| &elif.body))
            .chain(else_.as_deref())
            .collect(),
        ExprKind::Match { arms, .. } => arms.iter().map(|arm| &arm.body).collect(),
        _ => Vec::new(),
    }
}

/// How `` expected `;` after <what> `` names the declaration whose `;` is at
/// `offset`: the last one that starts before it.
fn declaration_what(module: &Module, offset: u32) -> &'static str {
    let import = |i: &ImportDecl| (i.span.start, "an `import` declaration");
    let item = |i: &Item| {
        let what = match i {
            Item::Const(_) => "a constant declaration",
            Item::Trait(_) => "a required method signature",
            Item::Extern(_) => "an extern function signature",
            _ => "a declaration",
        };
        (i.span().start, what)
    };
    let decls = module
        .imports
        .iter()
        .map(import)
        .chain(module.items.iter().map(item));
    decls
        .filter(|(start, _)| *start < offset)
        .max_by_key(|(start, _)| *start)
        .map_or("a declaration", |(_, what)| what)
}

/// Runs the gate on every `;` of `src`, adding to `counts` and to
/// `failures`.
fn gate(name: &str, src: &str, counts: &mut Counts, failures: &mut Vec<String>) {
    let (old, diags) = parse(src);
    assert!(diags.is_empty(), "{name} must parse: {diags:#?}");
    let tokens = tokenize(src);
    let semis = statement_semis(&old, &tokens);
    counts.files += 1;
    for token in tokens.iter().filter(|t| t.kind == TokenKind::Semi) {
        let offset = token.span.start;
        let expected = semis
            .get(&offset)
            .copied()
            .unwrap_or_else(|| Expected::Missing(declaration_what(&old, offset)));
        match check_deletion(src, &old, offset, expected) {
            Ok(()) => counts.add(expected),
            Err(why) => {
                let line = src[..offset as usize].lines().count().max(1);
                failures.push(format!("{name}:{line}: {expected:?}: {why}"));
            }
        }
    }
}

/// Deletes the `;` at `offset` of `src`, whose AST is `old`, and checks the
/// result against `expected`.
fn check_deletion(src: &str, old: &Module, offset: u32, expected: Expected) -> Result<(), String> {
    let at = offset as usize;
    let edited = format!("{}{}", &src[..at], &src[at + 1..]);
    let (new, diags) = parse(&edited);
    // Past the deleted byte, every offset of `new` is one lower.
    if declarations_from(old, offset + 1) != declarations_from(&new, offset) {
        return Err("the declarations after it changed".to_string());
    }
    match expected {
        Expected::Optional { opens } => {
            no_diagnostic(&diags)?;
            let (before, after) = (dump_without_spans(old), dump_without_spans(&new));
            let gained = after.matches("(open end)").count() as isize
                - before.matches("(open end)").count() as isize;
            if without_open_ends(&before) != without_open_ends(&after) {
                return Err("the AST changed".to_string());
            }
            if gained != isize::from(opens) {
                return Err(format!("{gained} blocks became open-ended"));
            }
            Ok(())
        }
        Expected::Tail => {
            no_diagnostic(&diags)?;
            let tails = |module: &Module| dump_without_spans(module).matches(" tail ").count();
            if tails(&new) < tails(old) {
                return Err("a tail was lost".to_string());
            }
            Ok(())
        }
        Expected::Missing(what) => missing_semicolon(&edited, offset, what, &diags),
    }
}

fn no_diagnostic(diags: &[Diagnostic]) -> Result<(), String> {
    match diags {
        [] => Ok(()),
        _ => Err(format!("unexpected diagnostics: {:?}", messages(diags))),
    }
}

fn messages(diags: &[Diagnostic]) -> Vec<&str> {
    diags.iter().map(|d| d.message.as_str()).collect()
}

/// Checks the one diagnostic of a recognizable missing `;` in `edited`,
/// from which the `;` at `offset` was deleted.
fn missing_semicolon(
    edited: &str,
    offset: u32,
    what: &str,
    diags: &[Diagnostic],
) -> Result<(), String> {
    let [diag] = diags else {
        return Err(format!(
            "expected one diagnostic, got {:?}",
            messages(diags)
        ));
    };
    let tokens = tokenize(edited);
    let next = tokens
        .iter()
        .position(|t| t.span.start >= offset)
        .ok_or("no token after the `;`")?;
    let found = &tokens[next];
    let label = diag
        .labels
        .iter()
        .find(|l| l.primary)
        .ok_or("no primary label")?;
    let place = if found.line_start {
        let prev = next
            .checked_sub(1)
            .map(|i| tokens[i].span)
            .ok_or("no token before")?;
        (Span::new(FILE, prev.end, prev.end), "add `;` here")
    } else {
        (found.span, "expected `;`")
    };
    if (label.span, label.message.as_str()) != place {
        return Err(format!("the label {label:?} is not {place:?}"));
    }
    let message = format!("expected `;` after {what}, found {}", found.kind.describe());
    if diag.message != message {
        return Err(format!("{:?} is not {message:?}", diag.message));
    }
    Ok(())
}

#[test]
fn deleting_any_semicolon_of_the_corpus_gives_one_of_three_results() {
    let mut counts = Counts::default();
    let mut failures = Vec::new();
    let root = repo_root();
    for path in corpus() {
        let src = std::fs::read_to_string(&path).expect("a source file");
        let name = path
            .strip_prefix(&root)
            .unwrap_or(&path)
            .display()
            .to_string();
        gate(&name, &src, &mut counts, &mut failures);
    }
    println!(
        "recovery gate: {} files, {} `;`: {} optional ({} open a block), {} become a tail, \
         {} recognizable missing `;`",
        counts.files,
        counts.total(),
        counts.optional,
        counts.opens,
        counts.tail,
        counts.missing
    );
    assert!(counts.files >= 20, "only {} files found", counts.files);
    assert!(
        failures.is_empty(),
        "{} deletions fall outside the three classes:\n{}",
        failures.len(),
        failures
            .iter()
            .take(30)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

/// Runs the gate on hand-written sources, which must all pass.
#[track_caller]
fn gate_cases(sources: &[&str]) -> Counts {
    let mut counts = Counts::default();
    let mut failures = Vec::new();
    for (index, src) in sources.iter().enumerate() {
        gate(&format!("case {index}"), src, &mut counts, &mut failures);
    }
    assert!(failures.is_empty(), "{failures:#?}");
    counts
}

#[test]
fn nested_blocks_and_else_chains_give_one_of_three_results() {
    let counts = gate_cases(&[
        "fn f(c: bool, xs: list<int>) -> int {\n    if c {\n        while c {\n            g();\n            break;\n        };\n        for x in xs {\n            match x {\n                _ => {\n                    h();\n                }\n            };\n        }\n    };\n    1\n}\n",
        "fn f(a: bool, b: bool) {\n    let mut x = 0;\n    if a {\n        x = 1;\n    } else if b {\n        g();\n    } else {\n        return;\n    }\n    if a {\n        g();\n    };\n}\n",
    ]);
    assert!(
        counts.opens >= 1 && counts.tail >= 3 && counts.missing >= 4,
        "{counts:?}"
    );
}

#[test]
fn match_values_and_final_match_statements_give_one_of_three_results() {
    let counts = gate_cases(&[
        "fn f(x: int) -> int {\n    let n = match x {\n        0 => {\n            g();\n            1\n        }\n        _ => { 2 }\n    };\n    return match n {\n        _ => {\n            h();\n            n\n        }\n    };\n}\n",
        "fn f(x: int) {\n    match x {\n        _ => {\n            h();\n        }\n    };\n}\n",
    ]);
    assert_eq!(
        (counts.opens, counts.tail, counts.missing),
        (1, 1, 4),
        "{counts:?}"
    );
}

#[test]
fn multi_line_statements_and_declarations_give_one_of_three_results() {
    let counts = gate_cases(&[
        "fn f() -> int {\n    let x = g(\n        1,\n        2\n    );\n    let y = [\n        x,\n    ];\n    return x\n        + y[0];\n}\n",
        "import a.b;\nimport c;\n\nconst K: int = 1;\n\ntrait T {\n    fn f(self) -> int;\n    fn g(self) {\n        h();\n    }\n}\n\nextern libc {\n    fn abs(n: c_int) -> c_int;\n}\n",
    ]);
    assert_eq!(counts.missing, 8, "{counts:?}");
}

#[test]
fn a_deleted_semicolon_after_a_trailing_comma_ends_the_tuple() {
    let src = "fn f(xs: list<int>) {\n    let t = 1,;\n    xs.pop();\n}\n";
    gate_cases(&[src]);
    let at = src.find(",;").expect("the tuple") + 1;
    let edited = format!("{}{}", &src[..at], &src[at + 1..]);
    let (_, diags) = parse(&edited);
    assert_eq!(
        diags[0].notes,
        [
            "a tuple without parentheses ends at the end of its line; write `(...)` for a multi-line tuple"
        ]
    );
}

#[test]
fn a_deleted_semicolon_before_a_signed_tail_joins_the_two() {
    let src = "fn f(x: int) -> int {\n    total();\n    -x\n}\n";
    let counts = gate_cases(&[src]);
    assert_eq!(counts.tail, 1, "{counts:?}");
    let (module, _) = parse(&src.replacen("();", "()", 1));
    let Some(Item::Fn(decl)) = module.items.first() else {
        panic!("expected a function");
    };
    assert!(decl.body.stmts.is_empty());
    let tail = decl.body.tail.as_deref().expect("a tail");
    assert!(matches!(tail.kind, ExprKind::Binary { .. }), "{tail:?}");
}

#[test]
fn same_line_statements_join_as_documented() {
    // RFC-0015 §5 #6: on one line, a missing `;` still joins two statements:
    // `return; log();` returns `log()`, and `a = b; [0].pop();` indexes `b`.
    for (src, joined) in [
        (
            "fn f() {\n    return; log();\n}\n",
            "fn f() {\n    return log();\n}\n",
        ),
        (
            "fn f(b: list<list<int>>) {\n    a = b; [0].pop();\n}\n",
            "fn f(b: list<list<int>>) {\n    a = b[0].pop();\n}\n",
        ),
    ] {
        let at = src.find(';').expect("a `;`");
        let (module, diags) = parse(&format!("{}{}", &src[..at], &src[at + 1..]));
        assert!(diags.is_empty(), "{src:?}: {:?}", messages(&diags));
        assert_eq!(
            dump_without_spans(&module),
            dump_without_spans(&parse(joined).0)
        );
    }
}
