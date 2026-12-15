# RFC-0015: Semicolon-Terminated Statements and Block Values

- **RFC Number**: 0015
- **Title**: Semicolon-Terminated Statements and Block Values
- **Status**: Draft
- **Start Date**: 2026-12-15
- **Depends on**: RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0008 (Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0011 (Accepted, [#78](https://github.com/Kilerd/typhoon/pull/78))
- **Supersedes**: `RFC-0002` §4.1 #3 and #5, §4.2 #1 and #3, §4.3 #1–#2, and §6.6c; adopts `RFC-0002` §6.1 Option D, which that RFC rejected (§4.1 lists every affected decision)
- **Related**: RFC-0001 (Struct Replaces Class, Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0005 (Modules and Imports, Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0007 (C Foreign Function Interface, Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), RFC-0010 (Standard Library Services, Accepted, [#75](https://github.com/Kilerd/typhoon/pull/75))
- **Implementation Order**: Technically, only PR 5 (`match` expressions, §4.7) depends on other work: `RFC-0008` part 3b (decision-tree lowering of `match`). As scheduled (§7 question 6), PR 1 may land at any time; PRs 2–3 (the repository switch, §4.13) land after `RFC-0008` part 3a ([#116](https://github.com/Kilerd/typhoon/pull/116)), part 3b, and the other open compiler PRs, to avoid conflicts; PR 4 and PR 5 follow; everything lands before milestone `B2` (front-end port) of `docs/DESIGN.md` §8 starts.
- **Tracking**: [#119](https://github.com/Kilerd/typhoon/pull/119)

## 1. Summary

This RFC makes Typhoon statements end with `;` and gives blocks a value. Statement termination and block values follow a strict subset of Rust's rules; Typhoon keeps its own declaration layout, literal syntax, and typing rules where they differ from Rust (§4.3 #2):

1. **`;` ends every statement**: `let`, assignment, compound assignment, expression statements, `return`, `break`, `continue`, `import`, `const`, and bodiless signatures in `trait` and `extern` blocks end with `;`. Statement-position `if`, `while`, `for`, and `match` end at their closing `}` and take an optional `;`. Declarations with a body (`fn`, `struct`, `enum`, `impl`, `trait`, `extern`) take none (§4.3).
2. **Line breaks become whitespace**: The lexer stops emitting `Newline` tokens and instead marks each token that starts a line. The continuation rules of `RFC-0002` §4.3 disappear: one line may hold several statements, and an operator may start a line. Besides error recovery, five layout rules read the line-break mark: the value of `return` starts on its line; `struct` fields, `enum` variants, and `match` arms are separated by line breaks (or commas for fields and variants); the opening `{` of a block header stays on the header's line; the postfix `?`, call `(`, and index `[` stay on the line where their operand ends; and attributes stand on lines of their own (§4.4).
3. **Blocks have values**: The last expression of a block without a `;` (its *tail*) is the value of the block. The tail of a function body is the function's result, and `return` stays available. A block without a tail has **no value**: it never becomes `None`, even where a `T | None` is expected, and a `None`-typed call such as `log()` cannot stand in for a `None` result either (§4.5). After the migration, every program reports exactly what it reports today.
4. **`if` is an expression, in whole-statement positions**: `let x = if c { a } else { b };`, `x = if ...;`, `return if ...;`, and an `if` as a block's tail are valid. A value-producing `if` must have an `else`; branch types follow the expected type when there is one and must match exactly when there is none; diverging branches (`return`, `break`, `continue`, `panic(...)`, `process.exit(...)`) are allowed. In this RFC an `if` expression is never nested inside another expression (an operand, an argument, a condition), which keeps control flow, evaluation order, and lowering statement-level; nesting is a later, additive step (§4.6, §4.15).
5. **`match` becomes an expression in a second step** (§4.7), on top of the `RFC-0008` lowering and with the same positions; bare block expressions `{ ... }` are not added, because `{` in expression position stays a `dict` or `set` literal (§4.8).
6. **A one-time, tool-driven migration with checked zero diff**: A tool adds the `;` across the repository in three PRs that keep CI green (accept both forms, migrate, accept only `;`). A per-entry manifest of AST, HIR, LLVM IR, WebAssembly, and diagnostics, built from the base and the head of each PR, shows the migration changes no compiled output; programs that do not use block values or `if` expressions compile to byte-identical output after the language change (§4.12–§4.13).

Design options are compared in §6; the questions left for review are in §7.

## 2. Motivation

`RFC-0002` kept Typhoon's statements newline-terminated and rejected `;` (§6.6c), and rejected mandatory semicolons as a way of handling line breaks (§6.1 Option D). That choice has three costs that grow with the language:

- **Line breaks carry hidden syntax.** The parser decides at every line break whether a statement ends. That takes the `expr_delim_depth` / `effective_pos` machinery (`crates/parser/src/parser.rs`), 39 `skip_newlines()` calls (after trailing operators, after separators, and between items), a special case for a leading `.` (`exprs.rs`) and one for `}` followed by `else` on the next line (`stmts.rs`), and the rule that `return` followed by a line break returns nothing. Because a line break can silently end an expression (`total = a` / `- b`), `RFC-0002` §4.3 #3 also has to reject every expression statement that is not a call (`value is not used`), with a help text that explains continuation rules rather than the error.
- **Statements cannot produce values.** `if` and `match` are statements (`RFC-0003` §3.3, `RFC-0008` §6.3), so a conditional value needs a deferred `let x: T` and one assignment per branch, and every function result needs `return`. `RFC-0008` §3.1 shows the pattern for `Shape.area`; `RFC-0008` §4.12 already anticipates expression `match`.
- **The cost of changing grows.** Milestone `B2` (`docs/DESIGN.md` §8) rewrites the lexer, parser, and AST in Typhoon, and later milestones port the rest of the compiler. Changing statement syntax after that point means migrating the self-hosted compiler, porting the newline handling twice, rebuilding the token and AST dump baselines of `B2`, and making every later syntax change in two compilers. The Rust implementation uses `match` as an expression throughout; a port without `if` and `match` expressions needs a temporary and per-branch assignments at each of those sites.

This RFC adopts Rust's rule: a `;` turns an expression into a statement, and an expression without `;` at the end of a block is the block's value.

| Goal | What this RFC does |
|---|---|
| Statement boundaries are visible | Every statement ends with `;` or a closing `}`; a line break never ends a statement. |
| Python-like readability stays | No parentheses around conditions, `for x in`, comprehensions, f-strings, local inference, `T \| None`, and `{}` dict / set literals are unchanged. |
| Rust-like expressions | Function bodies and `if` / `else` (later `match`) branches produce values; `return` stays for early exits. |
| Strong typing, no silent `None` | A block without a tail has no value and never widens to `T \| None`; a `None`-typed call is not a `None` result (§4.5 #4–#5). |
| Fast, simple front end | The parser loses its newline-skipping state; control-flow headers stay `LL(1)`. |
| Two backends, one behavior | Block values lower to existing HIR statements (`Stmt::If`, `Stmt::Assign`, `Stmt::Return`); neither backend changes. |

## 3. Guide-level explanation

The examples below use the accepted syntax of `RFC-0001`–`RFC-0014`; only the `;` terminators, block tails, and `if` / `match` expressions are new. Each program is self-contained and followed by its expected standard output.

### 3.1 Statements end with `;`

A program written today:

```typhoon
fn classify(n: int) -> str {
    let kind: str
    if n < 0 {
        kind = "negative"
    } else if n == 0 {
        kind = "zero"
    } else {
        kind = "positive"
    }
    return kind
}

fn main() {
    let xs = [3, -1, 0]
    let mut total = 0
    for x in xs {
        total += x
        print(f"{x} is {classify(x)}")
    }
    print(total)
}
```

The same program after the migration (§4.13). Only `;` is added: every simple statement ends with `;`, while `if`, `else`, `for`, and the function bodies end at their `}`. The migrated program compiles to the same code as the original:

```typhoon
fn classify(n: int) -> str {
    let kind: str;
    if n < 0 {
        kind = "negative";
    } else if n == 0 {
        kind = "zero";
    } else {
        kind = "positive";
    }
    return kind;
}

fn main() {
    let xs = [3, -1, 0];
    let mut total = 0;
    for x in xs {
        total += x;
        print(f"{x} is {classify(x)}");
    }
    print(total);
}
```

With block values, `classify` can return the value of its `if` directly. This version behaves the same; it returns from each branch instead of storing into `kind` first, so its code differs:

```typhoon
fn classify(n: int) -> str {
    if n < 0 {
        "negative"
    } else if n == 0 {
        "zero"
    } else {
        "positive"
    }
}
```

Expected output (all three versions):

```text
3 is positive
-1 is negative
0 is zero
2
```

### 3.2 Blocks have values

The last expression of a block, written without `;`, is the value of the block. A function returns the value of its body; an `if` with an `else` is an expression when it is the whole value of a `let`, an assignment, a `return`, or a block:

```typhoon
struct Account {
    owner: str
    balance: int
}

fn fee(balance: int) -> int {
    if balance < 100 { 5 } else { 0 }
}

fn label(a: Account) -> str {
    let status = if a.balance < 0 { "overdrawn" } else { "ok" };
    f"{a.owner}: {status}"
}

fn first_negative(xs: list<int>) -> int | None {
    for x in xs {
        if x < 0 {
            return x;
        }
    }
    None
}

fn main() {
    let accounts = [
        Account(owner="ana", balance=40),
        Account(owner="bo", balance=-7),
        Account(owner="cy", balance=250),
    ];
    for a in accounts {
        print(label(a), fee(a.balance));
    }
    print(first_negative([4, -2, 9]), first_negative([1, 2]));
    let parity = if len(accounts) % 2 == 0 { "even" } else { "odd" };
    print(parity);
}
```

Expected output:

```text
ana: ok 5
bo: overdrawn 5
cy: ok 0
-2 None
odd
```

`first_negative` ends with an explicit `None`. Without it the body has no tail and can reach its end, so the compiler reports `missing return` exactly as it does today; a missing value is never read as `None` (§4.5 #4). `return` keeps working for early exits, and a final `return x;` stays valid next to a tail `x`. An `if` expression is not written inside a larger expression in this RFC: `print(if c { "a" } else { "b" });` is rejected with a hint to bind the value with `let` first (§4.6 #1).

### 3.3 Line breaks are whitespace

Because `;` ends statements, a line break no longer does. Several statements may share a line, a binary operator may start a continuation line, and method chains and conditions may be split anywhere an expression continues:

```typhoon
fn main() {
    let a = 10; let b = 3;
    let total = a
        - b;
    let words = "  Hello Typhoon  "
        .strip()
        .lower();
    if total > 5
        and len(words) > 3 {
        print(total, words);
    }
    else {
        print("small");
    }
}
```

Expected output:

```text
7 hello typhoon
```

Five layout rules keep reading the line break (§4.4): the value of `return` starts on the same line as `return`; `struct` fields, `enum` variants, and `match` arms are still separated by a line break (or a `,` for fields and variants); the `{` of a block header stays on the header's line; `?`, a call's `(`, and an index's `[` stay on the line of the expression they apply to (a `.` may start a line, as above); and `@derive(...)` / `@link(...)` stand on lines of their own.

### 3.4 `match` as a value (second step)

The first step keeps `match` a statement, as `RFC-0008` §6.3 specifies. The second step lets a `match` produce a value through the tails of its arm blocks, with no new arm syntax:

```typhoon
enum Shape {
    Point
    Circle(float)
    Rect(w: float, h: float)
}

impl Shape {
    fn area(self) -> float {
        match self {
            Shape.Point => { 0.0 }
            Shape.Circle(r) => { 3.14159 * r * r }
            Shape.Rect(w=w, h=h) => { w * h }
        }
    }
}

fn main() {
    let shapes = [Shape.Point, Shape.Circle(2.0), Shape.Rect(w=3.0, h=3.0)];
    for s in shapes {
        let kind = match s {
            Shape.Point => { "point" }
            _ => { "solid" }
        };
        print(f"{kind} {s.area():.2f}");
    }
}
```

Expected output:

```text
point 0.00
solid 12.57
solid 9.00
```

Before the second step lands, `area` keeps the `RFC-0008` §3.1 form (`let out: float;`, one assignment per arm, `return out;`).

### 3.5 What the compiler rejects

Every error below is caught at compile time (diagnostic texts in §4.10):

```typhoon
fn log(msg: str) {
    print(msg);
}

fn first_negative(xs: list<int>) -> int | None {
    for x in xs {
        if x < 0 {
            return x;
        }
    }
}   # 1. error: missing return in function `first_negative` returning `int | None`

fn last_or_none(xs: list<int>) -> int | None {
    log("none")   # 2. error: `log(...)` returns no value, so it cannot be the value of this block
}

fn add(a: int, b: int) -> int {
    a + b;   # 3. error: missing return ... (help: remove this `;` to return the value)
}

fn bad_examples(c: bool, xs: list<int>) {
    let x = 1   # 4. error: expected `;` after a `let` declaration, found `print`
    print(x);

    let y = if c { 1 };              # 5. error: an `if` used as a value must have an `else` branch
    let z = if c { 1 } else { "1" }; # 6. error: `if` and `else` have incompatible types
    if c { xs.pop() }                # 7. error: the value of this `if` is not used (help: add `;`)
    if c { xs.append(1) } * 2;       # 8. error: an `if` statement cannot be continued with `*`
    print(if c { 1 } else { 2 });    # 9. error: an `if` expression cannot be used here
    let v = { let t = 1; t + 1 };    # 10. error: block expressions are not supported
    { print(1); }                    # 11. error: standalone blocks are not supported
}

fn sum(xs: list<int>) -> int {
    let mut s = 0;
    for x in xs { s += x; }
    return
        s;   # 12. error: expected `;` after `return`, found `s`
}
```

Until the second step, `let n = match c { ... };` keeps reporting `` `match` is a statement and cannot be used as an expression ``.

## 4. Reference-level design

> This section specifies the **recommended** option for each design axis in §6–§7. Each rule is stated once.

### 4.1 Relationship to accepted RFCs

| Accepted decision | Under this RFC |
|---|---|
| `RFC-0002` §4.1 #3: the lexer emits at most one `Newline` per non-blank line | **Superseded.** No `Newline` token; tokens carry a line-start mark (§4.2). |
| `RFC-0002` §4.1 #5: `;` is lexed only to report `semicolons are not used in typhoon` | **Superseded.** `;` is the statement terminator. |
| `RFC-0002` §4.2 #1: `expr_delim_depth`, `effective_pos()` | **Superseded.** Removed; nothing skips line breaks any more. |
| `RFC-0002` §4.2 #2: a block's `{` on the header's line | **Kept** (§4.4 #4). |
| `RFC-0002` §4.2 #3: `module` / `block` grammar, one statement per line | **Superseded** by §4.3: statements are `;`-terminated and may share a line. |
| `RFC-0002` §4.3 #1–#2: newline termination and the continuation table | **Superseded.** Line breaks are whitespace; only the rules of §4.4 read them. The table's rule that a leading `(` or `[` never continues the previous line survives as §4.4 #5. |
| `RFC-0002` §4.3 #3: discarded expression statements must be calls | **Kept**, applied to `;`-terminated statements, with a new help text (§4.9). |
| `RFC-0002` §4.4 #1: `LL(1)` headers, permanent invariant | **Kept.** `if` and `match` expressions cannot appear in headers in this RFC (§4.6 #1); a later RFC that allows them there must parenthesize them (§4.15). |
| `RFC-0002` §4.4 #2, §4.5: header recovery, Allman and `:` diagnostics | **Kept.** |
| `RFC-0002` §4.5 #2, §6.7a: standalone `{ ... }` blocks are rejected | **Kept** (§4.8). |
| `RFC-0002` §6.1 Option D: mandatory `;` (rejected) | **Adopted.** |
| `RFC-0002` §6.6a: single-statement single-line blocks | **Widened**: any number of statements may share a line. |
| `RFC-0002` §6.6b: fields separated by line break or `,` | **Kept** (§4.4 #3). |
| `RFC-0002` §6.6c: `;` forbidden | **Reversed**: `;` required (§4.3). |
| `RFC-0001` §4.1, `RFC-0007` §4.1: `@derive(...)` and `@link(...)` on lines of their own | **Kept** (§4.4 #6). |
| `RFC-0005` §4.1: imports first, one path per `import` | **Kept**; `import` ends with `;` (§4.3). |
| `RFC-0003` §3.3, §4.4: deferred `let x: T`, motivated by statement-only `if` | **Kept** as a feature; `let x = if ...;` is the shorter form and lowers to the same HIR statements (§4.11 #2). |
| `RFC-0004` §4.1 #4: `?` never starts a line | **Kept**, now enforced everywhere through the line-start mark, together with call `(` and index `[` (§4.4 #5). |
| `RFC-0004` §4.4 #5: `ExprKind::Seq` statements contain no `return`, `break`, or `continue` | **Kept.** Block values never lower to `Seq` in this RFC (§4.11 #3). |
| `RFC-0004` §4.5: expression statements and must-use | **Kept** (§4.9). |
| `RFC-0004` §4.6 #2, `RFC-0010` §4.3 #1: `panic(...)` and `process.exit(...)` only as statements, no `Never` type | **Extended**: they may also be a block's tail, where the block diverges; they stay invalid inside other expressions, and no `Never` type is added (§4.5 #3). |
| `RFC-0008` §4.1 #3: `match` layout and diagnostics | **Kept**; arms stay separated by line breaks (§4.4 #3). |
| `RFC-0008` §6.3 Option C1 and §4.12: statement-only `match`, expression form "later" | **Kept in step 1; superseded in step 2** (§4.7). |
| `RFC-0011` §4.1: compound assignment is a statement | **Kept**, with `;` (§4.3). |

The historical RFC texts are not edited by this RFC; §4.13 #6 lists the notes added on acceptance.

### 4.2 Lexical changes

1. **No `Newline` token**: `crates/lexer` no longer emits `TokenKind::Newline`. Line breaks (`\n`, `\r\n`), spaces, tabs, lone `\r`, blank lines, and `#` comments are all whitespace.
2. **Line-start mark**: Every token carries `line_start: bool`, `true` when at least one line break separates it from the previous token (or it is the first token of the file). Comments and blank lines between two tokens do not change the mark: it is `true` whenever the two tokens are on different lines. `Eof` carries the mark like any token. Only the rules of §4.4 read it.
3. **`;` (`TokenKind::Semi`)**: Scanned as today (`crates/lexer/src/scanner/operators.rs`); it becomes a terminator instead of a rejected token.
4. **Token dumps**: The lexer dump marks line-start tokens instead of printing `Newline` tokens. The lexer, parser, and AST snapshots that record byte offsets are regenerated (§4.12 #2).
5. **`-9223372036854775808`**: Today the lexer folds `-` and the literal `9223372036854775808` into `i64::MIN` unless the previous token ends an operand, and it counts every `}` as an operand end (`crates/lexer/src/scanner.rs`, `scanner/numbers.rs`). After a block statement's `}` the `-` now starts a new statement or tail (§4.3 #4), which only the parser can tell. The lexer therefore emits `-` and a literal marked as the magnitude 2^63 whenever the previous token is `}`, and the parser folds them into `i64::MIN` when the `-` is a prefix operator or reports the existing out-of-range error when it is binary. A folded token takes the `line_start` mark of its `-`.

### 4.3 Grammar and statement terminators

1. **Grammar (EBNF)** (changed productions only; every other production is unchanged from `RFC-0001`–`RFC-0014`, with `NEWLINE` removed; `LINE_BREAK` is not a token but the condition that the next token has `line_start`):

```ebnf
module          ::= import_decl* item* EOF          # a late import is reported and still processed (RFC-0005 §4.1 #3)
import_decl     ::= 'import' mod_path ('as' IDENT)? ';'
item            ::= derive_attr? 'pub'? (struct_decl | enum_decl)
                  | link_attr* 'pub'? extern_decl
                  | 'pub'? (fn_decl | trait_decl | const_decl)
                  | impl_decl
const_decl      ::= 'const' IDENT ':' type_expr '=' expr ';'
derive_attr     ::= '@' 'derive' '(' ident_list ')'  # alone on its line (§4.4 #6)
link_attr       ::= '@' 'link' '(' STRING ')'        # alone on its line (§4.4 #6)

struct_body     ::= (field_decl (field_sep field_decl)* ','?)?
enum_body       ::= (variant_decl (field_sep variant_decl)* ','?)?
field_sep       ::= ',' | LINE_BREAK
match_body      ::= (match_arm (LINE_BREAK match_arm)*)?
inherent_body   ::= ('pub'? fn_decl)*                # members follow each other; no separator
impl_body       ::= fn_decl*                         # trait impls (RFC-0005 §4.1 #2)
trait_body      ::= trait_method*
trait_method    ::= 'fn' IDENT generic_params? '(' param_list? ')' ('->' type_expr)? (block | ';')
extern_body     ::= extern_fn*
extern_fn       ::= 'fn' IDENT '(' (extern_param (',' extern_param)* ','?)? ')' ('->' type_expr)? ';'

block           ::= '{' stmt* tail? '}'
stmt            ::= simple_stmt ';'
                  | block_stmt ';'?
simple_stmt     ::= let_stmt | assign_stmt | aug_assign_stmt | expr_stmt
                  | 'return' return_value?
                  | 'break' | 'continue'
block_stmt      ::= if_chain | while_stmt | for_stmt | match_stmt
tail            ::= expr                             # never a bare tuple (§4.5 #1)
                  | if_value                         # step 2: also match_stmt
if_chain        ::= 'if' header_expr block ('else' 'if' header_expr block)* ('else' block)?
if_value        ::= if_chain | '(' if_value ')'      # step 2: also match_stmt

let_stmt        ::= 'let' let_target (':' type_expr)? ('=' (expr_or_bare_tuple | if_value))?
assign_stmt     ::= assign_target '=' expr_or_bare_tuple
                  | IDENT '=' if_value
return_value    ::= expr_or_bare_tuple | if_value
```

   - **Statement or tail**: Inside a block, a statement that starts with `if` (step 2: `match`) and is the last item before `}` with no `;` after it is the block's `tail`. An expression followed by `}` is the `tail`; followed by `;` it is an `expr_stmt`. `while` and `for` are never tails.
   - **`;` after a block statement**: One `;` directly after the final `}` of a statement-position `if` chain, `while`, `for`, or `match` marks it as a statement. In the middle of a block that changes nothing; as the last item of a block it keeps the `if` (step 2: `match`) from being the block's tail, so its branches are unit context (§4.5 #3). Any other `;` that does not end a statement—`;;`, a `;` at the start of a block, a `;` after a top-level declaration's `}`, a `;` after a field, variant, or arm—is an error (§4.10 #2).
   - **`if` positions**: Apart from statement position, an `if` chain appears only as an `if_value` (possibly parenthesized) in the positions listed in the productions above—the whole value of a `let`, of an assignment to a local name, or of a `return`, or a tail. Everywhere else an `if` in expression position is parsed and reported (§4.6 #1).
   - **Bare tuples**: `expr_or_bare_tuple` (`return a, b;`, `a, b = t;`, `let (a, b) = x, y;`) stops at `;`, `}`, `=`, or a compound assignment operator, instead of at a line break.

2. **Terminator table** (exhaustive):

| Construct | Terminator | Notes |
|---|---|---|
| `let` (initialized, deferred `let x: T`, tuple pattern) | `;` | |
| Assignment `a = b`, tuple assignment `a, b = t` | `;` | Never a tail, never an expression. |
| Compound assignment `a += b` (`RFC-0011`) | `;` | Never a tail, never an expression. |
| Expression statement | `;` | Must be a call, `?` on a call, `panic(...)`, or `process.exit(...)` (§4.9). |
| Tail expression | none (followed by `}`) | The block's value (§4.5). |
| `return`, `return value` | `;` | Also directly before `}`. The value starts on the line of `return` (§4.4 #2). |
| `break`, `continue` | `;` | Also directly before `}`. |
| `if` / `else if` / `else` in statement position | none; one optional `;` | Ends at the final `}`; the tail of a block when last without `;` (§4.6). |
| `while`, `for` | none; one optional `;` | Bodies are always unit context. |
| `match` statement (`RFC-0008`) | none; one optional `;` | Step 2: the tail of a block when last without `;` (§4.7). |
| `import`, `const` | `;` | |
| `fn` with a body, `struct`, `enum`, `impl`, `trait`, `extern` block | none | A `;` after the closing `}` is an error (§4.10 #2). |
| Required `trait` method signature (no default body) | `;` | Replaces "signature followed by a line break". |
| `extern` function signature (`RFC-0007`) | `;` | |
| `@derive(...)`, `@link(...)` attributes | none | Alone on their line (§4.4 #6). |
| `struct` fields, `enum` variants | `,` or line break | Unchanged (§4.4 #3). |
| `match` arms | line break | Unchanged (§4.4 #3). |

   **Relation to Rust**: For statement termination and block values, this is a strict subset of Rust: Rust also accepts an assignment, `return`, `break`, or `continue` without `;` before `}`, continues a statement-position `match` with `.` or `?`, and allows `if` and `match` expressions anywhere. Relaxing any of these later accepts only programs this RFC rejects (§4.15). Outside that scope Typhoon keeps rules Rust does not have—line-break separators for fields, variants, and arms, `{` on the header's line, postfix tokens on their operand's line, attributes on their own lines, `{}` `dict` / `set` literals, and its `T | None` typing—and they are not "relaxable" in the same sense.

3. **Where blocks begin and end**: A line break no longer ends anything, so a statement or declaration may span any number of lines and several may share a line (`let a = 1; let b = 2;`, `fn f() {} fn g() {}`). An `else` may follow `}` on the next line, as today.

4. **`}` followed by an operator**: A statement-position `if`, `while`, `for`, or `match` ends at its final `}`. The token after it decides what follows:
   - A token that can start an expression or statement—a name, literal, keyword, `(`, `[`, `{`, or a prefix operator (`-`, `+`, `not`, `~`)—starts the next statement (or tail). `not` always starts a new statement here; `} not in xs` is therefore a syntax error, not a membership test.
   - A `?` with `line_start` reports §4.4 #5's existing diagnostic.
   - Any other token—`.`, a same-line `?`, `=`, a compound assignment operator, or a binary operator with no prefix form (`*`, `/`, `//`, `%`, `**`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `and`, `or`, `in`, `is`, `|`, `&`, `^`, `<<`, `>>`)—reports §4.10 #13 and skips to the end of the statement.

   *Rationale*: continuing the expression would make the statement-position `if` a value and its branches value context, so `if c { f() } else { g() }.len()` would type differently from `if c { f() } else { g() }`; a `let` states the same thing explicitly, and accepting the continuation later is additive.

### 4.4 Where line breaks still matter

| # | Rule | Origin | Why it stays |
|---|---|---|---|
| 1 | **Missing `;` recovery**: when a statement needs `;` and the current token has `line_start`, the parser reports one error at the end of the previous token and continues with the current token as the next statement, consuming nothing. On the same line it reports and skips forward, keeping track of `(...)`, `[...]`, and `{...}` nesting, to the first of: a `;` at nesting depth 0 (consumed), a `line_start` token at depth 0, a `}` at depth 0, or `Eof` (not consumed). An `else` directly after a skipped `}` is skipped with its block, even on a new line. | New | One recognizable missing `;` reports one error (§4.10 #1, §4.14 #4). |
| 2 | **`return` value on the same line**: a `return` whose next token has `line_start` and is not `;` or `}` reports §4.10 #12 and recovers as #1: the next line is parsed as the next statement. | `RFC-0002` §4.3 #2 (`return` row) | A forgotten `;` after `return` must not turn the next line into the returned value: `return` + line break + `log(x);` would otherwise parse as `return log(x);`, which is valid in a function without a return type and would silently run `log(x)`. No existing program has a `return` value on the next line (today that is an empty `return`). |
| 3 | **Field, variant, and arm separators**: `struct` fields and `enum` variants are separated by `,` or a line break (optional trailing `,`); `match` arms by a line break (`field_sep`, `match_body` in §4.3 #1). | `RFC-0001`, `RFC-0002` §6.6b, `RFC-0008` §4.1 #3 | Unchanged layout. None of the 589 field and variant declarations in the corpus end with `,`; requiring commas is a separate decision (§6.4). |
| 4 | **`{` on the header's line**: the opening `{` of every block header follows the header's last token on the same line; the Allman diagnostic `` opening `{` must be on the same line as the header `` is kept. | `RFC-0002` §4.2 #2, §6.3 | `RFC-0002` §7 question 1 chose this layout; `;` removes its original reason (telling required `trait` methods from default bodies) but not the style decision, which this RFC does not reopen. |
| 5 | **Postfix tokens on their operand's line**: `?`, a call's `(`, and an index's `[` apply to the expression before them only when they do not have `line_start`. A `?` with `line_start` reports the existing `` a `?` must be on the same line as the expression it applies to ``; a `(` or `[` with `line_start` starts a new operand (a parenthesized expression, tuple, or list), never a call or index. Generic-argument speculation (`a<b>(c)`, `docs/DESIGN.md` §3.9) likewise needs the `(` on the line of `>`. A `.` may start a line. | `RFC-0004` §4.1 #4; `RFC-0002` §4.3 #2 (leading `(` / `[` row) | Keeps the rule Typhoon already has outside brackets, and closes the classic hazard of optional-semicolon languages: with it, deleting the `;` that ends a statement on its own line joins two lines only when the next line is a block's tail that starts with `-` or `+` (§4.14 #4, §5 #6). |
| 6 | **Attributes on their own lines**: `@derive(...)` and `@link(...)` have `line_start`, and so does the token after their `)` (another attribute, `pub`, or the item). The existing diagnostics `` `@derive(...)` must be on a line of its own `` and `` `@link(...)` must be on a line of its own `` are kept. | `RFC-0001` §4.1, `RFC-0007` §4.1 (`crates/parser/src/items.rs`, `extern_block.rs`) | Unchanged layout; an attribute is visibly attached to the declaration below it. |

Item recovery (`sync_to_item`) also uses the mark in place of "first token after a `Newline`". Nothing else reads it: trailing operators, a leading `.` or binary operator, `}` followed by `else` on the next line, and multi-line literals and comprehensions behave the same whether or not a line break appears between their tokens.

### 4.5 Block values and tail expressions

1. **Tail**: A block's tail is its last item when that item is an expression not followed by `;`, or an `if` (step 2: `match`) statement not followed by `;` (§4.3 #1). A bare tuple cannot be a tail (`{ a, b }` reads as a `set`); writing one reports §4.10 #15 with help `` write `(a, b)` ``.

2. **Result of a block**: Every block has exactly one result:
   - **Value of type `T`**: it has a tail of type `T` (including a tail of type `None`, the unit type) and can reach the tail.
   - **Diverges**: every path leaves the block through `return`, `break`, `continue`, `panic(...)`, or `process.exit(...)` (`Flow::Diverges`, `crates/sema/src/check.rs`), including a tail that itself diverges. A tail after a diverging statement is type-checked but not lowered, as statements after `return` are today.
   - **No value**: it has no tail and can reach its end.

3. **Contexts**: Each block is checked in one of two contexts.
   - **Unit context**: the body of a function without a return type (or `-> None`), every `while` and `for` body, the branches of an `if` used as a statement (including an `if` ended by `;`, the tail `if` of a unit-context block, and a tail `if` treated as a statement by §4.6 #2), and the arms of a `match` used as a statement—every `match` in step 1, and in step 2 every `match` that is not a tail. *Value of type `None`*, *diverges*, and *no value* are accepted. A value of any other type is an error, with exactly one diagnostic: a `Result` reports the `RFC-0004` `` unused `Result` value `` through the must-use path (§4.9 #3); any other type reports `` cannot return a value from function `f`, which returns no value `` in a function body and §4.10 #4 elsewhere. Help: for a call, `` add `;` to discard the result `` (never suggested for a `Result`, which `;` would not make usable); for any other expression, use the `if` as a value or remove the expression.
   - **Value context with expected type `E`** (`E` is not `None`): the body of a function returning `E`, and the branches of an `if` (step 2: arms of a `match`) used as a value with expected type `E` (§4.6 #3). A *value* must be assignable to `E` (`crates/sema/src/check.rs` `assignable`, including `T -> T | None` widening), subject to #5, and is coerced to `E`; *diverges* is accepted; *no value* is an error (#4). `panic(...)` and `process.exit(...)` are accepted as a tail in either context and make the block diverge; elsewhere in an expression they keep their existing errors (`RFC-0004` §4.6 #2, `RFC-0010` §4.3 #1).

4. **No value is never `None` (normative)**: A block whose result is *no value* has no value in every context. It does not produce `None`, does not take part in `T -> T | None` widening, and is reported even when `E` is `T | None`. In a function body the error is the existing `` missing return in function `f` returning `E` ``; in an `if` (or step-2 `match`) branch it is §4.10 #7. Rust treats a block without a tail as `()`; Typhoon's unit value is `None`, and `assignable` lets `None` flow into `T | None` (`crates/sema/src/check.rs`). Copying the Rust rule literally would make the function below compile and return `None` whenever the loop finds nothing—turning today's compile error into a silent result:

   ```typhoon
   fn find(xs: list<int>, target: int) -> int | None {
       for i in range(len(xs)) {
           if xs[i] == target {
               return i;
           }
       }
   }   # error: missing return in function `find` returning `int | None`
   ```

5. **A `None`-typed tail is not a `None` result (normative)**: Where a value of type `T | None` is expected, the only `None`-typed tail accepted is the literal `None`. Any other `None`-typed tail—a call of a function without a return type, `r.unwrap()` on a `Result<None, E>`, `validate()?`—reports §4.10 #17 with help `` add `;` and end the block with `None` ``. In unit context a `None`-typed tail stays a value of type `None` (#3). *Rationale*: under the old grammar the same text `log()` at the end of a body was a statement, and the function reported `missing return`; accepting it as a tail would silently turn that text into "run `log()`, then return `None`". The literal `None` cannot be misread that way. `return log();` keeps its current meaning: `assignable` lets any `None`-typed value widen into `T | None`, and an explicit `return` asks for its operand's value. The two forms are therefore not interchangeable in a `T | None` function (§4.12 #4).

6. **Function bodies and `return`**: The tail of a function body is the function's result. `return` keeps working anywhere, including before the end of a body that also has a tail. `missing return` becomes a three-way check: a body whose result is a value or diverges is accepted; *no value* in a function with a return type reports `missing return` with the existing label and help. When the body's last statement is an expression statement `e;` whose type is assignable to the return type, and `e` is not a `None`-typed expression other than the literal `None` (#5), the error adds a label on the `;` with help `` remove this `;` to return the value `` and reports nothing else for that statement (§4.9 #4). Methods and `trait` default bodies follow the same rules; `fn main()` follows them with its declared return type (`RFC-0004` §3.7: a body ending in `Ok(None)` returns it).

7. **What changes and what does not** (`log` returns no value, `xs: list<int>`, `c: bool`, `v` of an `enum` type):
   - **Migrated programs** report exactly what they report today. The migration ends every expression statement with `;` (§4.13 #1), so it leaves no tail expressions; a final `if` or `match` without `;` whose branches end without a tail is treated as a statement (§4.6 #2, §4.7 #3). Every body that reported `missing return` therefore still does, with the same message, and no branch error replaces it.
   - **New-syntax text** that can reach the end of a body or branch without a tail is always an error, and no `None`-typed call becomes a `None` result. Text that did not compile before compiles now only when its last expression becomes the value of its own type: `fn f() -> int { compute() }` was `missing return` and now returns `compute()`.
   - **Unmigrated sources** compiled by the new parser: every statement except the last item of a block lacks its `;` and is reported (§4.10 #1). The last expression of a block becomes its tail: in unit context, a `None`-typed tail means what the statement meant, and a tail of another type is reported (#3); in value context it is the result, if its type fits (the text reported `missing return` before) and it is not a `None`-typed non-literal (#5), or it is reported. No unmigrated text that compiled before compiles with a different meaning.

   | Body of `fn f() -> int \| None` | Result |
   |---|---|
   | `{}`, `{ log(); }`, `{ while c { return 1; } }`, `{ for i in xs { return i; } }` | `missing return` |
   | `{ xs.pop(); }` | `missing return`, help `` remove this `;` `` (the popped value would be returned) |
   | `{ None }`, `{ return None; }`, `{ return log(); }` | valid; returns `None` |
   | `{ return; }` | existing error: `return` with no value |
   | `{ log() }` | §4.10 #17 |
   | `{ xs.pop() }` | valid; returns the popped `int` |
   | `{ if c { return 1; } }`, `{ if c { log(); } else { log(); } }` | `missing return` (no branch produces a value, so the `if` is a statement, §4.6 #2) |
   | `{ if c { 1 } }`, `{ if c { None } }` | §4.10 #5 |
   | `{ if c { 1 } else {} }` | §4.10 #7 |
   | `{ if c { 1 } else { None } }`, `{ if c { None } else { None } }` | valid |
   | `{ if c { log() } else { None } }` | §4.10 #17 |
   | `{ if c { return 1; } else { panic("x") } }` | valid; diverges |
   | Step 1: `{ match v { _ => { 1 } } }` | §4.10 #4 with the step-1 note |
   | Steps 1 and 2: `{ match v { _ => {} } }` (exhaustive) | `missing return` |
   | Step 2: `{ match v { _ => { 1 } } }` | valid; returns 1 |

   In a function without a return type, `{}`, `{ log() }`, and `{ log(); }` are valid; `{ 1 }` reports `` cannot return a value from function ``; `{ xs.pop() }` reports the same with help `` add `;` ``; `{ int.parse(s) }` reports `` unused `Result` value ``.

### 4.6 `if` expressions

1. **Positions**: In this RFC an `if` expression appears only as one of:
   - the whole initializer of a `let` (`let x [: T] = if ...;`, including a tuple pattern);
   - the whole right-hand side of an assignment to a local name (`x = if ...;`);
   - the whole operand of `return` (`return if ...;`);
   - the tail of a block (§4.5 #1), including a branch of an `if` expression (and, in step 2, an arm of a `match` expression).

   Parentheses around the whole `if` are allowed. Everywhere else—operands of operators, call, constructor, and method arguments (including `Ok(...)` and `Err(...)`), method receivers, container and comprehension elements, f-string holes, `?` operands, conditions, iterables, and `match` subjects, compound assignment values, and assignments to fields, elements, or tuples—an `if` in expression position reports §4.10 #14 (help: `` bind it first: `let v = if ... { ... } else { ... };` ``). `else if` chains are allowed. Each branch is a block with optional statements and an optional tail.

   *Why only these positions*: in each of them the `if` is the entire value of its statement, so nothing else in the statement is evaluated before or after it. That gives #4–#7 their simple form and lets the lowering use only existing HIR statements (§4.11). Nesting an `if` inside an expression raises four separate problems—flow through short-circuit operators, evaluation order around local writes, unit-valued positions, and jumps inside comprehensions—which §4.15 lists as the prerequisites for allowing it later.

2. **`else` is required for a value**: An `if` used as a value needs a final `else`; otherwise §4.10 #5 is reported. An `if` without `else` is still accepted as a statement and as the tail of a block in unit context.

   **A tail `if` that produces no value is a statement**: A block *produces a value* when its tail is an expression other than `panic(...)` or `process.exit(...)`, or an `if` (step 2: `match`) one of whose branches produces a value; this is decided from the syntax, before type checking. As the tail of a block in value context, an `if`—with or without `else`—none of whose branches produces a value is treated as a statement, exactly as if it were followed by `;`, and its branches are unit context. The block's result is then that of the statement: it diverges when the `if` has an `else` and every branch diverges, and otherwise it has *no value*, so the function reports `missing return` as it does today (`tests/fail/missing_return.ty`). When a branch produces a value, the `if` is an expression: without `else` it reports §4.10 #5, and a branch whose result is *no value* reports §4.10 #7.

3. **Typing**:
   - **With an expected type `E`**: the expected type of an `if` comes only from its position: the annotation of the `let`; the type of the assigned local (as declared or inferred at its declaration, never its narrowed type); the function's return type, for `return` and for a function body's tail; or the expected type of the branch whose tail it is. No other source exists, because an `if` expression never appears inside another expression (#1). Each is a constraint: each branch is a value context with expected type `E` (§4.5 #3), and the `if` has type `E`.
   - **Without an expected type** (a `let` without annotation): the first branch that does not diverge fixes the type `T`; every other non-diverging branch must have exactly type `T` (no widening and no least-upper-bound computation). Each branch is checked without a hint, so an empty `[]` or `{}` needs an annotation as it does today. A mismatch reports §4.10 #6; when one side is `None`, the help suggests an annotation (`` let x: int | None = if ... ``). If every branch diverges, §4.10 #8 is reported.
   - A branch whose result is *no value* reports §4.10 #7, including under an expected `T | None` (§4.5 #4); a `None`-typed tail other than `None` under an expected `T | None` reports §4.10 #17 (§4.5 #5).
   - An `if` whose type is `None` cannot initialize a `let` or be assigned to a local, as for any `None`-typed value today (`` cannot declare `x` with type `None` ``); as a `return` operand or tail in a function without a return type, its branches are unit context.

4. **Evaluation and flow**: The condition is evaluated, then exactly one branch. Because the `if` is the whole value of its statement (#1), nothing else in the statement is evaluated before the condition, and only the store, the tuple unpacking, or the return happens after the branch, so no operand ordering, saved left operand, or skipped path exists. The statement's flow is the `if`'s flow: it diverges iff all branches (including a required `else`) diverge. A condition that leaves the function (through `?`) keeps `Flow::Falls`, as everywhere (`RFC-0004` §4.4 #5). Type checking visits the condition and then each branch in source order, as for an `if` statement, and commits the assignment or narrowing of the store only after all branches.

5. **Narrowing and definite initialization**: Branches are checked with the machinery of `check_if` (`crates/sema/src/check.rs`): the condition narrows the `then` branch and its negation the `else` branch (`RFC-0004` §4.3); after the `if`, narrowing (`narrow::join`) and definite-assignment states (`Assigned::join`, `RFC-0003` §4.4) are joined across non-diverging branches exactly as for an `if` statement. When the value is stored in a local (`let`, assignment), each branch's store is recorded with the branch value's own type before widening (`mark_assigned_ty`, `crates/sema/src/bindings.rs`), so `let x: int | None = if c { 1 } else { 2 };` leaves `x` narrowed to `int`, as `let x: int | None;` followed by `x = 1;` / `x = 2;` in each branch does.

6. **Loops**: An `if` expression inside a loop is checked like an `if` statement at the same place. Every analysis that scans a loop body ahead of checking it—today `assigned_names` (`crates/sema/src/narrow.rs`), which forgets the narrowing of locals the body may assign—visits `let` initializers (before the pattern's names are added to the shadowed set), assignment values, `return` operands, and block tails, descending into `if` expression branches and, in step 2, `match` expression arms with their pattern bindings shadowed. `break` and `continue` in a branch target the innermost enclosing `while` or `for`, as in an `if` statement; since an `if` expression never appears in a comprehension or a loop header (#1), no branch is inside a compiler-generated loop, and no branch runs zero or several times per evaluation of its statement.

7. **Not constant**: `if` expressions are not constant expressions (`const` initializers), like other non-literal expressions today.

### 4.7 `match` expressions (second step)

1. **Step 1**: `match` stays a statement (`RFC-0008` §4.4). A `match` at the end of a block is a statement, not a tail, and every arm body is unit context: an arm body ending in a value of a type other than `None` reports §4.10 #4 with the note `` `match` cannot produce a value yet ``. `match` in expression position keeps `RFC-0008`'s diagnostic `` `match` is a statement and cannot be used as an expression `` (§4.10 #9).

2. **Step 2 positions and syntax**: `match` may appear in the positions of §4.6 #1 and nowhere else (§4.10 #14). Arms keep the `RFC-0008` form `Pattern => block`, one arm per line; the arm block's tail is the arm's value. A `match` that is not the last item of its block, or that is followed by `;`, is a statement, and its arms are unit context (§4.5 #3); only the last, `;`-less `match` of a block is its tail.

3. **Step 2 typing and flow**: A `match` used as a value types like an `if` with one branch per arm (§4.6 #3): each arm body is a value context with the expected type, or must match the first non-diverging arm without one, and §4.10 #8 applies when every arm diverges and there is no expected type. Exhaustiveness is checked as today (`RFC-0008` §4.4 #3), so there is no counterpart to the missing `else`. As the tail of a value-context block, a `match` none of whose arms produces a value (in the syntactic sense of §4.6 #2) is treated as a statement, so `{ match v { _ => {} } }` keeps reporting `missing return`. A `match` diverges iff every arm diverges. Narrowing and definite initialization join across non-diverging arms (`RFC-0008` §4.4 #4), with stores recorded per arm as in §4.6 #5. Using a `Result` as the subject consumes it (`RFC-0008` §4.4 #1).

4. **Step 2 lowering**: `RFC-0008` §4.8 #2 compiles a `match` into a decision tree of `Stmt::Switch` and `Stmt::If` around the arm bodies, with arm-body deduplication through a hidden `arm_idx` and a trailing `Stmt::Switch`. A `match` expression uses the same tree; only each arm body's tail is lowered with the target of §4.11 #2 (assign, return, or discard). Because the target lives inside the arm body, deduplication and the `MAX_DECISION_NODES` fallback are unchanged.

5. **Not in this RFC**: the `Pat => expr,` arm shorthand and `match` expressions nested inside other expressions (§4.15).

### 4.8 No bare block expressions

1. **Rule**: A block value exists only where the grammar already requires a block: function bodies, `if` / `else` branches, loop bodies, and `match` arms. In expression position, `{` keeps meaning a `dict`, `set`, or comprehension literal (`crates/parser/src/exprs.rs`); `{}` is an empty `dict`. At the start of a statement, `{` is still parsed as such a literal, and a statement that is not one reports `standalone blocks are not supported` (`RFC-0002` §4.5 #2, §6.7a, unchanged). In expression position, a `{` whose contents fail to parse as a literal *and* show a statement—a `let`, `return`, `break`, `continue`, `if`, `while`, `for`, or `match` keyword, or a `;` at its nesting level—reports §4.10 #10 instead of the literal's parse errors; any other malformed literal (`{"k": }`) keeps today's diagnostics.
2. **Why not**: `{}`, `{ x }`, and `{ f() }` are valid `dict` / `set` literals today. A block expression would give each two meanings, resolvable only by changing what an existing literal means or by unbounded lookahead. It would also put a brace-bodied expression in header position, which `RFC-0002` §4.4 #1 forbids unparenthesized. `RFC-0002` §6.7a rejected standalone blocks for two reasons—the literal conflict and function-level scoping—and `RFC-0003` removed only the second.
3. **What a later RFC needs**: a spelling that cannot be a literal (for example a keyword-introduced block), or a change to the `dict` / `set` literal syntax with its own migration; parenthesization in headers; and, if wanted, `loop` with `break value`. Each is additive to this RFC.

### 4.9 Unused values and must-use

1. **`value is not used`** applies to expression statements terminated by `;`. The accepted forms are unchanged: `discardable` (`crates/sema/src/must_use.rs`) accepts a call—including `panic(...)` and `process.exit(...)`—and `?` applied to an accepted form, recursively (`f()?;` is accepted, `r?;` is not; `(if ...)?;` never reaches this check, because §4.6 #1 rejects the `if` first) (`RFC-0002` §4.3 #3, `RFC-0004` §4.5 #1). The rule no longer guards against line breaks, so its help changes from the continuation advice to `` this expression has no effect; remove it `` and, when the expression's type is not `None`, `` or write `let _ = ...;` to discard its value on purpose `` (a `None`-typed value cannot be bound, even to `_`). It stays an error, keeping `sema`'s zero-warning convention (Rust only warns).
2. **Tails are values, not statements**: A tail is never checked by `value is not used`; its value is the block's result and is checked by §4.5 #3.
3. **`Result` must-use**: `f();` with a `Result` type reports `` unused `Result` value `` (`RFC-0004` §4.5 #2), unchanged. A `Result` tail in value context is used. A `Result` tail in unit context reports the same `` unused `Result` value `` diagnostic through the same path (`check_must_use`), so the template rules of `RFC-0004` §4.5 #3 apply unchanged: a template generic item is judged once at its definition with opaque type parameters (where only this message is kept), instances re-judge only statements the template could not type, and each statement reports once.
4. **One error per mistake**: When §4.5 #6 reports `missing return` with the "remove this `;`" help, or §4.10 #7 reports a branch whose last statement is `e;` with an assignable type, neither `value is not used` nor `` unused `Result` value `` is also reported for that statement: the `missing return` (or #7) diagnostic with its "remove this `;`" label is the one diagnostic, and removing the `;` is the fix. In a template generic item, the definition-time pass (`must_use_pass`, `RFC-0004` §4.5 #3) applies the same replacement and keeps the replacing diagnostic in addition to `` unused `Result` value ``; instances skip a diagnostic already kept for the same span at the definition (as they already re-judge only statements the template could not type), so the mistake is reported once, at the definition, whether or not the item is instantiated.

### 4.10 Diagnostics and recovery

Messages follow the existing renderer (`crates/diag`); labels and help texts are listed where they are new.

1. **Missing `;`** (parser): `` expected `;` after <what>, found <token> ``, where `<what>` is the existing `expect_stmt_end` label (``a `let` declaration``, `an assignment`, `an expression statement`, `` `return` ``, `` `break` ``, `` `continue` ``, ``an `import` declaration``, `a constant declaration`, `a required method signature`, `an extern function signature`). When the found token has `line_start`, the primary label sits at the end of the previous token (``add `;` here``); otherwise on the found token. When the found token is `}` after an assignment, `let`, `return`, `break`, or `continue`, help: ``assignments, `let`, `return`, `break` and `continue` always end with `;` ``. When the found token is a `(` or `[` with `line_start`, note: ``a call's `(` and an index's `[` must be on the line of the expression they apply to``. Recovery follows §4.4 #1:

   ```text
   error: expected `;` after a `let` declaration, found `print`
    --> main.ty:2:14
     |
   2 |     let x = 1
     |              ^ add `;` here
   ```

2. **Unnecessary `;`**: `` unnecessary `;` `` (label: ``this `;` does not end a statement``; help: `remove it`) for `;;`, a `;` at the start of a block, and a `;` after a top-level declaration's `}`; after a field, variant, or arm, ``expected `,` or a line break between fields, found `;` `` (or variants), and `` expected a line break between match arms, found `;` ``. One `;` after a statement-position block statement is accepted silently (§4.3 #1).

3. **A `;` that removes the result** (§4.5 #6):

   ```text
   error: missing return in function `add` returning `int`
    --> main.ty:1:4
     |
   1 | fn add(a: int, b: int) -> int {
     |    ^^^ this function can reach its end without returning a value
   2 |     a + b;
     |          - help: remove this `;` to return the value
     |
     = help: add a `return <int>` on every path
   ```

4. **Unused block value** (unit context, §4.5 #3): `` the value of this `if` is not used `` (or ``the value of this `while` body is not used``, ``the value of this `for` body is not used``, `the value of this match arm is not used`); label on the tail: `` this `int` value ends the block ``; help per §4.5 #3. In a step-1 `match` arm, note: `` `match` cannot produce a value yet ``. A function body reports `` cannot return a value from function ``, and a `Result` tail `` unused `Result` value ``, instead.

5. **`if` without `else` used as a value**:

   ```text
   error: an `if` used as a value must have an `else` branch
    --> main.ty:2:13
     |
   2 |     let y = if c { 1 };
     |             ^^^^^^^^^^ this `if` has no `else`
     |
     = help: add `else { ... }` with a value of type `int`
   ```

6. **Branch types**: `` `if` and `else` have incompatible types `` (step 2: `` `match` arms have incompatible types ``); labels: `` this branch is `int` `` on the first tail, `` expected `int`, found `str` `` on the offending tail. With an expected type, the existing `` mismatched types: expected `E`, found `T` `` is reported on the tail instead. When one side is `None` and there is no expected type, help: `` annotate the type, e.g. `let x: int | None = if ...` ``.

7. **Branch without a value**: `` this `else` branch has no value `` (or ``this `if` branch``, `this match arm`); label at the branch's `}`: `the branch can reach its end without a value`; help: `` end the branch with an expression of type `E` ``, plus `` write `None` explicitly `` when `E` is `T | None`, or `` remove this `;` `` per §4.9 #4.

8. **All branches exit, no expected type**: `` cannot infer the type of this `if`: every branch exits `` (step 2: `` this `match` ``); help: `` use an `if` statement, or annotate the type ``.

9. **`match` as a value in step 1**: unchanged message `` `match` is a statement and cannot be used as an expression `` (`crates/parser/src/match_stmt.rs`); help: `` declare `let x: T` before the `match` and assign it in each arm; `match` expressions are not supported yet ``. Removed in step 2, where a misplaced `match` reports #14.

10. **Block expression** (§4.8 #1): `block expressions are not supported` (label: `` this `{` starts a `dict` or `set` literal ``; help: `` move the statements before this expression, or use `if c { a } else { b }` for a conditional value ``); the balanced `{ ... }` is skipped.

11. **Standalone block**: unchanged, `standalone blocks are not supported`.

12. **`return` value on the next line** (recovery per §4.4 #2):

    ```text
    error: expected `;` after `return`, found `s`
     --> main.ty:4:11
      |
    4 |     return
      |           ^ add `;` here
      |
      = note: the value of `return` must start on the same line as `return`
    ```

13. **Block statement followed by an operator** (§4.3 #4): `` an `if` statement cannot be continued with `*` `` (or `while`, `for`, `match`; or `.`, `?`, `=` ...); label on the token: `` the `if` statement ended at the `}` before this ``; help for `if` and step-2 `match`: `` to use its value, bind it first: `let v = if ... { ... } else { ... };` ``.

14. **`if` in an unsupported position** (§4.6 #1): `` an `if` expression cannot be used here `` (step 2: `` a `match` expression ``); label: ``only a whole `let` value, assignment value, `return` value, or block result can be an `if` expression``; help: `` bind it first: `let v = if ... { ... } else { ... };` ``. Parsing continues as if the `if` were allowed, so the rest of the expression is still checked.

15. **Bare tuple tail**: `a tuple at the end of a block must be in parentheses` (label on the first `,`; help: `` write `(a, b)` ``).

16. **`value is not used`**: unchanged message, new help (§4.9 #1).

17. **`None`-typed tail where `T | None` is expected** (§4.5 #5): `` `log(...)` returns no value, so it cannot be the value of this block `` (for other expressions: `` this expression has type `None`, so it cannot be the value of this block ``); label: `` a value of type `int | None` is expected here ``; help: `` add `;` and end the block with `None` ``.

These diagnostics keep their texts: `` opening `{` must be on the same line as the header ``, `` a `?` must be on the same line as the expression it applies to ``, `` `@derive(...)` must be on a line of its own ``, `` `@link(...)` must be on a line of its own ``, `missing return ...` (default help unchanged), ``unused `Result` value``, ``write one `import` per line`` and ``update each target on its own line`` (still valid advice), and `` expected end of line after the match arm `` (arms still need a line break). `semicolons are not used in typhoon` is removed. Help texts that show statement code gain the now-required `;` in PR 3: `` convert explicitly: `if r is Err { return Err(E(...)); }` ``, `` `if r is Err { return None; }` ``, `` `if x is None { return Err(...); }` `` (`crates/sema/src/result.rs`), `` wrap it: `return Ok(5);` ``, and the `panic(...)` help becomes `` call it as a statement, e.g. `if bad { panic("..."); }` `` (`crates/sema/src/result_api.rs`).

### 4.11 Lowering, HIR, and backends

1. **AST (`crates/ast`)**: `Block` gains `tail: Option<Box<Expr>>`. `ExprKind::If { cond, then, elifs, else_ }` represents an `if` in a value position; `StmtKind::If` remains for statement position. Step 2 adds `ExprKind::Match`. The AST dump prints both.

2. **Lowering targets**: `sema` lowers each block tail and each value-producing `if` (step 2: `match`) with one of three targets, chosen by position; diverging branches get no final store or return:
   - **Discard** (unit context): a tail `e` lowers to `hir::Stmt::Expr(e)`—identical to `e;`—or to nothing when `e` lowers to the unit constant (`hir::ExprKind::Unit`); a tail `if` lowers to `hir::Stmt::If` whose branches use *discard*. `return if ...;` in a function without a return type lowers to that `hir::Stmt::If` followed by `hir::Stmt::Return(None)`.
   - **Return** (function body with a return type, and `return if ...;`): a tail `e` is checked and lowered by the same path as `return e;` (`check_return`), producing `hir::Stmt::Return(Some(coerce(e, ret)))`; a tail `if` lowers to `hir::Stmt::If` whose branches use *return*.
   - **Assign(local)** (`let x [: T] = if ...;` and `x = if ...;`): `hir::Stmt::If` whose branches end in `hir::Stmt::Assign { local: x, value }`. A `let` declares `x` as a deferred `let x: T` does; the branches are checked before `x` becomes visible, as for every `let` initializer (`RFC-0003` §4.2 #2). For a tuple pattern, `x` is a hidden local (`declare_hidden`, as used by comprehensions and compound assignment) of the tuple type, followed by the existing tuple unpacking.

3. **No new HIR**: Every target produces existing statements (`Stmt::If`, `Stmt::Assign`, `Stmt::Return`, `Stmt::Expr`; step 2 adds the existing `Stmt::Switch` trees of `RFC-0008`). No `ExprKind::Seq` is produced, the `Seq` guarantee of `RFC-0004` §4.4 #5 stays as written, and no hidden local of type `None` exists.

4. **Backends**: Because the HIR is the same as for hand-written code using deferred initialization and `return` in each branch, neither `crates/codegen` nor `crates/codegen-wasm` changes. Hidden tuple locals are entry-block `alloca`s natively and typed locals on WebAssembly, like the temporaries of today's tuple unpacking; Boehm sees them as it sees every local, and WebAssembly v1 has no collector.

5. **Spans**: Neither backend reads source spans except to label a WebAssembly rejection diagnostic (`crates/codegen-wasm/src/lib.rs`), and the HIR dump prints none. The one span-derived order in `sema`—native-only uses sorted by `(module, span.start, span.end)` (`crates/sema/src/lib.rs`)—keeps its order under the migration, which only inserts bytes. This is why adding `;` is not expected to change any HIR, IR, or wasm byte; §4.12 checks it.

### 4.12 Zero-diff invariants

Each PR is checked by comparing a **manifest** built at its base commit (base compiler, base sources) with one built at its head (§4.13 #1 describes the manifest). Rows that differ must appear in the PR's locked exception list, each with a reason; any other difference fails the PR.

1. **PR 1 (accept both forms)**: Every manifest row is unchanged. `tests/fail/semicolon_rejected.ty` is removed (listed); its program moves to `tests/run`, and a `tests/fail` case for a `;` after a `struct` field (still rejected) replaces the rejection test.

2. **PR 2 (repository migration)**: For every entry, the normalized AST, HIR dump, LLVM IR, and WebAssembly module bytes are identical; expected failures report the same diagnostics (message, label texts, and positions mapped through the tool's edits); golden standard output and exit codes are unchanged on both backends; `typhoon_rt.wasm` and the native runtime library have identical SHA-256. Rust test snapshots: the 7 HIR, 26 IR, and 20 WAT snapshots are unchanged; the lexer (17), parser (25), and AST (1) snapshots, which record byte offsets and token streams, are regenerated where their sources were migrated; rendered-diagnostic snapshots in `sema` (39) and `diag` (11) change only in quoted source lines that gained a `;` and in the columns of labels after an inserted `;` on the same line (`crates/diag` renders labels against the source text), which the review compares by hand. Expected manifest exceptions: none.

3. **PR 3 (only `;`)**: Normalized AST, HIR, IR, and WebAssembly bytes are identical for every entry; this is also the check that no construct changed meaning when line breaks became whitespace. Diagnostics may differ only in `tests/fail` cases about statement termination and line layout (the deliberate syntax errors of the locked list); each is listed with its old and new diagnostics. Among them, these cases' expected texts change:
   - `aug_assign_syntax_expr_pos`, `aug_assign_syntax_trailing_comma`: `expected end of line after an assignment` becomes `` expected `;` after an assignment ``;
   - `unused_value_leading_minus`: its expected help is the old continuation advice (§4.9 #1);
   - `result_propagate_error_type`, `result_propagate_needs_result`, `result_no_implicit_wrap`: their expected help texts gain `;` (§4.10).

   Cases whose comments describe line-break behavior (`unused_value_leading_*`, `unused_value_return_newline`, `allman_brace`) keep their messages and get updated comments. `tests/run/brace_syntax.ty` keeps its output `True 42 7 10`: its `a<b>` followed by `(c)` on the next line stays a comparison chain (§4.4 #5), and its generic call split before `(42)` was joined by hand in PR 2 (§4.13 #1). `modules_syntax`, `aug_assign_syntax_paren_tuple`, `aug_assign_syntax_tuple`, and `match_layout` keep their expected texts (§4.10). `crates/lexer/tests/layout.rs` and the parser's continuation tests are rewritten for the line-start mark.

4. **PR 4 (block values and `if` expressions)**: Every existing manifest row is unchanged except `tests/fail` cases whose `missing return` gains the "remove this `;`" label (§4.5 #6) or whose `value is not used` / `` unused `Result` value `` is replaced by it (§4.9 #4); each is listed, with its `# errors: N` updated if the count changes. Byte-identical output for a rewrite is promised only in two cases, which IR and WAT snapshots pin:
   - in a function with a return type other than `None`, a final `return e;` replaced by the tail `e` (a bare tuple written `(a, b)`);
   - `let x: T;` followed by an `if` statement whose every branch ends in `x = v;`, and where no branch declares a local or otherwise mentions `x`, replaced by `let x: T = if ...;` with the same branches ending in `v`.

   Other rewrites behave the same but may compile differently: `classify` in §3.1 returns from each branch instead of storing first; in a function without a return type, `return log();` lowers with an explicit return while a tail `log()` falls off the end; branches that declare locals change local slot order. They are covered by golden tests, not byte comparison.

5. **PR 5 (`match` expressions)**: Every existing manifest row is unchanged except `tests/fail/match_statement_only.ty`, whose second error (`let n = match 1 { _ => { 1 } };`) disappears: that line moves to a `tests/run` case, and the file keeps only the top-level rejection (`# errors: 1`).

### 4.13 Migration

1. **Tool**: A workspace binary `typhoon-migrate` (`crates/migrate`, `publish = false`) lands with PR 1 and has two parts.
   - **Rewriter** (`cargo run -p typhoon-migrate -- semicolons [--check] [PATH...]`; default: the whole repository): parses each source with the in-tree parser and, for every simple statement, `import`, `const`, and bodiless signature that does not end with `;`, inserts `;` at the statement's `span.end` (`Stmt.span` excludes the line break, `crates/ast/src/nodes.rs`), applying edits from the end of the file backwards. It is idempotent—statements that already end with `;` are skipped—and `--check` exits non-zero when any edit would be made. Sources: `.ty` files; Typhoon string literals in Rust code and in doc comments (`///`, `//!`, such as the example in `crates/sema/src/lib.rs`), decoded through escapes, rewritten only when they parse without errors as a module or as the body passed to a known fragment helper (such as the `ok_main` helpers of `crates/sema/tests`), with offsets mapped back and the result parsed again; and `typhoon` code blocks in `README.md` and `docs/DESIGN.md`. It also reports, as items for hand migration, every call `(`, index `[`, or generic call `(` that starts a line in the old parse (§4.4 #5). Today that is only `tests/run/brace_syntax.ty:100`, where `(42))` continues the generic call `(id<int>` of the line before; joining the two lines keeps the old AST. The `(c)` of line 98 starts a line too, but as the right operand of a trailing `>`, which §4.4 #5 keeps.
   - **Locked exception list** (`crates/migrate/exceptions.toml`): every source the rewriter does not handle, each with a kind and a reason—files with deliberate syntax errors (`tests/fail`), `format!` templates and concatenated literals, `web/main.js`'s fallback program, and the hand items above. `--check` fails on any source that does not parse or still lacks a `;` unless it is listed, and on any listed entry that no longer exists, so a new old-syntax source cannot slip through as "unparseable".
   - **Manifest** (`cargo run -p typhoon-migrate -- manifest --out FILE`, and `compare BASE HEAD --exceptions FILE`): built from the entries the golden harness uses (`crates/driver/tests/golden.rs`: single-file and `dir/main.ty` cases in `tests/run` and `tests/fail`) plus `examples/`, `bench/`, and `site/`, each with its dependencies and the embedded `std` modules it imports, per target (native, wasm32), with the expected outcome (output, wasm rejection such as `tests/run/ffi_libc`, or diagnostics). For each compilable (entry, target): a span-free normalized AST dump of every module, `typhoon_sema::dump_program`, the LLVM IR text, and the SHA-256 of the user WebAssembly module (WAT snapshots are not a substitute). For each expected failure: every diagnostic's message, label texts and positions, help, and notes. Separately: the SHA-256 of `typhoon_rt.wasm` and of the native runtime library, built with the same toolchain. Fragments embedded in Rust tests are covered by their own test suites and snapshots, run with their original wrappers (§4.12 #2); sources the manifest cannot cover are listed in the PR. To build a commit's manifest, CI checks out that commit and builds the tool's source from the PR head against its crates; the tool uses only interfaces that exist at every commit involved (the parser, the AST dump, `typhoon_sema::dump_program`, the two code generators, and the golden directives), so PR 1's base can be measured although the tool is new there.

2. **Repository PRs** (CI green after each; each PR's CI builds the manifest at its base and its head and compares them, as the existing `wasm-runtime` job already does for `typhoon_rt.wasm`):
   1. **Accept both**: `return` followed by `;` returns no value, and the bare-tuple stop set gains `;` (`return;`, `return a,;`; `crates/parser/src/stmts.rs`). A new terminator check accepts `;` only at the 14 `expect_stmt_end` call sites that end a statement or a bodiless declaration (§4.3 #2), as the optional `;` after the four block statements, and after the retired `pass` (whose diagnostic is kept); the other 10 sites (declaration bodies, fields, variants, arms) keep rejecting `;` with today's message. The parser tests and the `rendered_two_errors` snapshot that assert the rejection of `;` in statements are rewritten. The tool lands. (§4.12 #1)
   2. **Migrate**, in three commits: (a) the rewriter's output only—re-running the rewriter on the base reproduces this commit's tree byte for byte; (b) hand migrations, each matching an entry of the locked list; (c) regenerated snapshots and the `--check` CI step. (§4.12 #2)
   3. **Only `;`**: Before it lands, every entry of the locked list is checked once more with the two-form parser of PR 1: it now parses with `;` and needs no further edit, or it is a deliberate error case whose expected diagnostics §4.12 #3 lists. The lexer drops `Newline` and sets `line_start`; the parser requires `;` (§4.3), applies §4.4, and deletes `expr_delim_depth`, `effective_pos`, and the continuation special cases; help texts made stale by the switch change (§4.10). The rewriter, the `--check` step, and the locked list are removed—they depend on the old parser—and the PR description names its parent commit as the last one where the rewriter runs. The manifest and compare commands stay until PR 5 has landed. (§4.12 #3)

3. **One switch for users, no transition period**: Users see one change, at PR 3. There are no tags or GitHub releases; the playground stores no user code (`web/main.js` has no local storage or share links); the website's compiler and examples ship in one image. Keeping both forms accepted means keeping two termination rules, the newline machinery, doubled parser tests, and two rules for the self-hosted port to implement; a long-lived "both" is Approach III (§6.1).

4. **Reviewing PR 2**: The diff (about 8,573 insertions in `.ty` files and about 3,200 in embedded sources) is not reviewed line by line. The evidence is: re-running the rewriter on the base reproduces commit (a) exactly, and `--check` is clean on the head; the hand migrations of commit (b) match the locked list and are reviewed individually; and the manifest comparison and CI show only the snapshot changes of §4.12 #2.

5. **Branches in flight**: Between PR 2 and PR 3, `--check` fails any branch that adds old-syntax sources until its author runs `cargo run -p typhoon-migrate -- semicolons` and lists any hand items. PR 3 lands after `RFC-0008` parts 3a and 3b and the other open compiler PRs have merged and `--check` passes on `master`. A branch still open after PR 3 first merges PR 3's parent commit, runs the rewriter there, reviews the items it reports, commits, and then merges `master`, where strict parsing and the manifest comparison check it.

6. **Documents**: Historical RFCs keep their text and examples, as before (`RFC-0002`'s examples predate `let`). On acceptance, `RFC-0002` gets a note under its header naming the sections superseded by this RFC (§4.1), the README index marks `RFC-0002` as partly superseded, and notes are added to `RFC-0003` §3.3, `RFC-0004` §4.6 #2, `RFC-0010` §4.3 #1, and `RFC-0008` §6.3 / §4.12. Other documents follow §4.16.

7. **Corpus size** (at `ed88d4d`): 780 `.ty` files (26,688 lines), of which 761 change: 2,369 `let`, 3,349 expression statements, 1,245 `return`, 989 assignments, 75 `break` / `continue`, 280 `import`, 159 `const`, and 108 bodiless signatures (8,573 insertions; one statement in `tests/fail/semicolon_rejected.ty` already has its `;`). Only 63 of these statements span lines; 28 sit in single-line blocks (25 of them `{ return x }`). Embedded sources: about 76 Rust files, about 735 complete programs (2,488 statements) and 384 function-body fragments (699 statements). Documentation: 27 insertions in 5 `README.md` blocks and 85 in 13 `docs/DESIGN.md` blocks. In the whole corpus, 7 statements start with `(`, `[`, `{`, or `-`, all in `tests/fail`, and one line starts with a postfix `(` (`tests/run/brace_syntax.ty:100`, #1).

### 4.14 Implementation plan, performance, and tests

1. **PRs and what users can write after each**:

| PR | Content | After it lands |
|---|---|---|
| 1 | Parser accepts `;` at statement sites; migration tool and manifest | `;` is optional after statements. |
| 2 | Repository migration | Same language; all repository code uses `;`. |
| 3 | `;` required, line-start mark, newline machinery removed, stale help texts | Several statements per line, leading operators, multi-line expressions anywhere; `return x;` everywhere. |
| 4 | Block tails, `if` expressions, the remaining §4.9–§4.10 diagnostics | `fn add(a: int, b: int) -> int { a + b }`, `let x = if c { 1 } else { 2 };`, `fn sign(n: int) -> str { if n < 0 { "neg" } else { "pos" } }`. Step 1 is complete. |
| 5 | `match` expressions (step 2) | `let n = match c {`, one arm per line, `};`; a `match` as a function's tail. |
| 6 | Documentation (§4.16) | — |

   PRs 1–3 are mechanical; PR 4 carries the type rules. Estimated non-test code: lexer about ±60 lines; parser about −250 / +350; AST about +80; `sema` about +350–500 for step 1 and +150–250 for step 2; backends none; migration tool 500–800 including the manifest. Tests add about 1.5k lines. Total effort: about 6–8 working days (±50%).

2. **Compile time**: The front end stops scanning past `Newline` tokens in `effective_pos()`, and the token count stays roughly constant (one `Newline` per line is replaced by one `;` per statement). HIR and IR are unchanged by PRs 1–3, so the `clang` stage is unchanged. PR 3 and PR 4 confirm with `bench/compile_time.py --check`.

3. **Run time**: Unchanged for programs that do not use the new forms (§4.12). `if` expressions lower to the same HIR statements as hand-written deferred initialization or per-branch `return`.

4. **Tests** (every golden case runs natively and on `wasmtime`, tagged with the milestone `CURRENT_MILESTONE` names when the PR lands, as `RFC-0008` §4.11 explains):
   - `tests/run`: several statements per line; leading binary operators and `.` chains; `}` and `else` on separate lines; `a<b>` followed by `(c)` on the next line as a comparison chain; `-9223372036854775808` after a block statement; tails in functions, methods, `trait` default bodies, and `fn main() -> Result<None, E>`; `if` expressions in each position of §4.6 #1, including tuple patterns, `else if` chains, and nested `if` tails; diverging branches (`return`, `break`, `continue`, `panic`, `process.exit`); narrowing after `let x: int | None = if ...`; an `if` expression inside a loop whose branch assigns a narrowed local (in a `let` initializer, an assignment value, a `return` operand, and a nested tail), with the narrowing forgotten after the loop, and one whose branch first shadows the local with `let`, where the narrowing is kept; a deferred local assigned in both branches of an `if` expression and read afterwards; a `T | None` function ending in an explicit `None`; step 2: `match` expressions in the same positions, with `|` arms that exercise arm deduplication.
   - `tests/fail`: one case per diagnostic of §4.10, every row of the table in §4.5 #7, an `if` expression in each rejected position of §4.6 #1 (including `c and p(if ...)` with diverging branches, which must not make the statement diverge), a deferred local assigned in only one branch of an `if` expression and read afterwards, and an immutable deferred local assigned by an `if` expression inside a loop.
   - Snapshots: IR and WAT snapshots for the two byte-identity cases of §4.12 #4.
   - **Recovery gate**: For every `;` token of `examples/` and the `std` sources (tokens, so a `;` inside a string or comment is never touched), a test deletes that token, parses, and classifies the result as exactly one of: *optional* (a `;` after a block statement: no diagnostic, same AST without the `;`); *becomes a tail* (the `;` ended an expression statement that is now the block's tail, alone or joined with a following tail that starts with `-` or `+`: no parser diagnostic; `sema` judges the new tail); *recognizable missing `;`* (exactly one parser diagnostic, at the end of the statement whose `;` was deleted—or at the block's `}` when the next line is a tail starting with `-` or `+` that the statement absorbed—and the items after it parse to the same AST as before). By §4.4 #2 and #5, no other class exists for a `;` that ends a statement on its own line; the test fails on anything else, including zero diagnostics where one is expected. Hand-written cases add nested blocks, `else` chains after the deleted `;`, multi-line statements, and same-line statements (`return; log();`, where deleting the `;` makes `log()` the returned value), documented in §5 #6.

### 4.15 Future possibilities

Each item is additive and not blocked by this RFC:

- **`if` and `match` expressions nested in other expressions** (`f(if c { a } else { b })`, `x + match ...`). Allowing them needs: path-sensitive flow, so that a diverging `if` on the skipped side of `and` / `or`, a comparison chain, or a conditional evaluation does not make the whole statement diverge; source-order evaluation where a branch writes a local that the enclosing expression also reads (today `in` checks its right operand first and treats local reads as free of side effects); explicit `None`-valued positions such as `Ok(if ...)` for `Result<None, E>`, without `None`-typed temporaries; the targets of `break` / `continue` and the zero-or-many evaluation of branches inside comprehensions and loop headers; lowering through `ExprKind::Seq` with `return`, `break`, or `continue` inside, checked on both backends; and parentheses in control-flow headers (`RFC-0002` §4.4 #1).
- **Bare block expressions** (`let v = do { ... }`-style), under the conditions of §4.8 #3, together with `loop` and `break value`.
- **`Pat => expr,` arm shorthand** for `match` expressions.
- **Rust's remaining leniencies**: assignments, `return`, `break`, and `continue` without `;` before `}`; continuing a statement-position `if` or `match` with `.` or `?` (§4.3 #4).
- **A `Never` type** that would let `panic(...)` appear anywhere in an expression (`RFC-0004` §4.6 #2).
- **A formatter** (milestone `M5`) that removes the optional `;` after block statements and can rewrite a final `return x;` as a tail.

### 4.16 Superseded decisions and documentation updates

Upon acceptance, the implementation PRs update (each PR updates what it makes stale; PR 6 rewrites examples to show block values):

- **`docs/DESIGN.md`**: §1.2 and §1.3 (no longer "semicolon-free"), §3.1 (statement terminators, the line-break rules of §4.4, unused values), §3.2 (function results by tail), §3.4 (deferred initialization next to `if` expressions), §3.5 (`if` expressions; `classify` example), §3.10 (staged `match` expressions), §6.1 (the parser rationale no longer mentions newline termination), and every code example.
- **`README.md`**: the "semicolon-free statements" line of the overview and all code examples.
- **`site/`, `examples/`, and `web/main.js`**: migrated by PR 2 (the playground's fallback program is a locked hand item); the highlighter needs no change, as `;` is not a highlighted operator.
- **RFC notes**: as listed in §4.13 #6.

## 5. Drawbacks

1. **Reverses an accepted decision**: `RFC-0002` chose semicolon-free statements; this RFC adds about 8,573 `;` to the `.ty` corpus and about 3,200 to embedded sources, and changes every snippet in `README.md` and `docs/DESIGN.md`.
2. **More punctuation**: Typhoon looks less like Python and more like Rust; the line break no longer ends a statement by itself.
3. **Two ways to return**: A final `return x;` and a tail `x` mean the same thing in a function with a return type (with the exception of §4.5 #5 for `None`-typed values). Without a formatter, both styles coexist (§7 question 5).
4. **Stricter than Rust**: Rust code that ends a block with an assignment or `return` without `;`, chains `.method()` after a statement-position `match`, passes an `if` directly as an argument, or ends a `-> Option<T>`-like function with a unit call is rejected here (§4.3 #2, #4; §4.5 #5; §4.6 #1).
5. **Uneven between steps**: Between PR 4 and PR 5, `if` can produce a value and `match` cannot; in both steps, a conditional value inside a larger expression needs a `let` first.
6. **Gluing**: §4.4 #2 and #5 make a deleted `;` between two statements on separate lines a single error or harmless (§4.14 #4), with one exception shared with Rust: when the next line is a block's tail that starts with `-` or `+`, the two lines join (`total();` followed by a tail `-x` becomes the tail `total() - x`, valid when `total()` returns a number). A valid program never has a statement that starts with `-` or `+` (it would be an unused value, §4.9 #1), so only tails are exposed. On a single line, a missing `;` before `(`, `[`, `-`, or `+` still joins two statements, as in Rust (`a = b; [0].pop();` without the `;` indexes `b`), and in a function without a return type `return; log();` without its `;` returns `log()` after running it.
7. **Migration cost**: About one and a half weeks of work, one large mechanical PR, a manifest tool kept for three PRs, and a short window in which open branches must run the rewriter.

## 6. Alternatives

§6.1 compares the overall approaches. §6.2–§6.7 correspond to the six review questions in §7 (option codes `A1`–`F3`). §6.8 records choices settled by this RFC (marked *Chosen*); they are not open questions unless reopened during review.

### 6.1 Overall approach

- **Approach I (Recommended): A strict subset of Rust's statement and block-value rules, in two steps.** Step 1: `;` required, line breaks are whitespace, function bodies and `if` / `else` branches produce values, `if` expressions in whole-statement positions. Step 2: `match` expressions on the `RFC-0008` lowering, in the same positions. No nested `if` / `match` expressions, bare block expressions, `Pat => expr,`, `loop` values, or `return` as an expression. *Strengths*: Implements the rule of §2—a `;` makes a statement, and the expression without `;` is the value; every omission is "Rust accepts, Typhoon rejects for now", so relaxing later breaks nothing; codegen is untouched. *Trade-offs*: The costs in §5.
- **Approach II: All of Rust at once**: `match` expressions, `if` / `match` anywhere in expressions, bare block expressions, `loop` with `break value`, and a user-visible `Never` type in one change. *Strengths*: One switch, Rust parity. *Trade-offs*: Must first solve `{ x }` (block or `set`, §4.8) and the nested-expression problems of §4.15, waits for all of `RFC-0008` to land, and is two to three times the scope of Approach I.
- **Approach III: Optional `;`**: a line break or `;` ends a statement, plus block tails (as in Kotlin and Scala 3). *Strengths*: No migration. *Trade-offs*: Does not implement the rule of §2—with optional `;`, the presence of `;` no longer distinguishes a statement from a value, so the tail must be recognized by position alone; the continuation rules and `effective_pos()` all remain; and whether a final `x` is the value or a discarded expression conflicts with `value is not used`.
- **Approach IV: Automatic semicolon insertion** (Go). The lexer inserts `;` at line ends after certain tokens. *Strengths*: The parser sees explicit `;`. *Trade-offs*: The source shows no `;`; `RFC-0002` §6.1 Option B already rejected this because it forbids `}` and `else` on separate lines, leading `.` chains, and multi-line literals without trailing commas. JavaScript's variant (insert `;` only when parsing fails) shows how hard the rules are to explain.

Other languages: Swift 5.9 makes `if` and `switch` expressions with single-expression branches in limited positions; Zig requires `;` but needs labeled `break` to give a block a value; Gleam has neither `;` nor `return`, and a block's value is its last expression. None of them combines `{}` dict / set literals with block values, which is why §4.8 keeps them apart.

### 6.2 Staging (Question 1)

- **Option A1 (Recommended): Two steps.** Step 1 (PRs 1–4) as in §4.3–§4.6; step 2 (PR 5) adds `match` expressions after `RFC-0008` part 3b. *Strengths*: Nothing in step 1 depends on `match` lowering; step 2 is a small change on top of both (§4.7 #4). *Trade-offs*: For a while `if` produces values and `match` does not (§5 #5).
- **Option A2: One change after all of `RFC-0008` has landed.** *Strengths*: No intermediate state. *Trade-offs*: Delays every part of this RFC behind the `match` work, and puts the largest change in one PR series.

### 6.3 Transition (Question 2)

- **Option B1 (Recommended): One switch, tool-driven** (§4.13 #3). *Strengths*: One parser rule; no project has users who would need a grace period (no releases, no stored playground code). *Trade-offs*: External code, if any exists, must run the rewriter at a known commit.
- **Option B2: Accept both forms for a period**, selected by a command-line flag or a per-file marker. *Strengths*: External code keeps compiling. *Trade-offs*: Two termination rules in the parser, `expr_delim_depth` cannot be deleted, tests double, and the self-hosted port would have to implement both; kept indefinitely, it is Approach III.

### 6.4 Where `;` is required (Question 3)

- **Option C1 (Recommended): The table of §4.3 #2.** `;` after `let`, assignments, compound assignments, expression statements, `return`, `break`, `continue`, `import`, `const`, and bodiless signatures; none after `fn` / `struct` / `enum` / `impl` / `trait` / `extern` bodies or after statement-position `if` / `while` / `for` / `match` (one optional `;` allowed there); fields and variants keep line breaks or commas. *Strengths*: One rule ("a statement that does not end in `}` ends in `;`"); a strict subset of Rust's termination rules; no change to declarations with bodies or to `struct` / `enum` layout. *Trade-offs*: Slightly stricter than Rust.
- **Option C2: Rust's exact rules**, including assignment, `return`, `break`, or `continue` as the last item without `;`, and `,` required between fields and variants. *Strengths*: Rust code ports verbatim. *Trade-offs*: An assignment would become a unit-valued tail, although assignments and compound assignments are statements and never expressions in Typhoon (`RFC-0002` §4.2 #3, `RFC-0011` §4.1 #3), and requiring commas changes 589 field and variant declarations for an unrelated reason.

### 6.5 Bare block expressions (Question 4)

- **Option D1 (Recommended): Not in this RFC** (§4.8). *Strengths*: `{}` and `{ x }` keep their meaning; headers stay `LL(1)`. *Trade-offs*: Scoped temporaries inside an expression need an `if`, a helper function, or a statement before the expression.
- **Option D2: Add `{ ... }` as an expression now**, disambiguated from literals by a rule (for example: a `{` whose contents parse as statements is a block). *Strengths*: Rust parity. *Trade-offs*: `{ x }` and `{ f() }` parse both ways; any rule either changes the meaning of existing literals or depends on content beyond bounded lookahead, and header position needs another restriction.

### 6.6 Existing `return x;` (Question 5)

- **Option E1 (Recommended): Leave them.** The migration only adds `;`; 865 of 1,695 function bodies end with `return <value>` and stay that way. New code, `README.md`, and the website's examples use tails where they read better. *Strengths*: Keeps the migration PR mechanical and checkable (§4.12 #2). *Trade-offs*: Two styles coexist until a formatter exists.
- **Option E2: Rewrite final `return x;` as tails during migration.** *Strengths*: One style from day one. *Trade-offs*: Can only land after PR 4; mixes a style rewrite into the mechanical migration. The output stays byte-identical only under the conditions of §4.12 #4 (non-`None` return types, tuples parenthesized), and `None`-typed operands in `T | None` functions cannot be rewritten (§4.5 #5).

### 6.7 Scheduling (Question 6)

- **Option F1 (Recommended): Write the RFC now; land PR 1 at any time; land PRs 2–3 after `RFC-0008` parts 3a and 3b and the other open compiler PRs; then PR 4 and PR 5; finish before milestone `B2` starts.** The wait before PR 2 is a scheduling choice to avoid conflicts, not a technical dependency (only PR 5 needs part 3b). *Strengths*: Avoids rebasing the `match` work over a repository-wide diff; the self-hosted front end is written once, in the new syntax. *Trade-offs*: The open `RFC-0008` work adds about 310 single-line arm blocks (mostly `Pat => { return x }`) in the old syntax, which the rewriter then migrates.
- **Option F2: Implement immediately**, before the `match` PRs land. *Strengths*: Earliest switch. *Trade-offs*: Every open branch conflicts with PR 2 and must run the rewriter.
- **Option F3: After self-hosting.** *Strengths*: No interference with the current roadmap. *Trade-offs*: The self-hosted lexer, parser, and every ported module are migrated afterwards, the newline handling is ported and then removed, the `B2` dump baselines are rebuilt, and every later syntax change is made in two compilers (§2).

### 6.8 Smaller fixed choices (Chosen)

- **`if` expressions only in whole-statement positions** (§4.6 #1): Covers `let x = if`, `return if`, assignments, and tails—the common uses—while keeping flow, evaluation order, `None`-valued positions, and loop targets exactly as for `if` statements. The alternative—allowing them anywhere now—needs path-sensitive flow through `and` / `or` and comparison chains (a diverging `if` on the skipped side must not make the statement diverge), source-order evaluation around local writes (`in` evaluates its right operand first today), `None`-valued positions such as `Ok(if ...)`, and jump targets inside comprehensions; §4.15 keeps these as the prerequisites for a later relaxation.
- **A `None`-typed tail must be the literal `None` where `T | None` is expected** (§4.5 #5): Keeps old-syntax text such as `{ log() }` an error instead of a silent `None` result, and matches Rust, where `()` never becomes `Option<T>`. The alternative—treating the tail like `return log();`, which `assignable` accepts—would align the two forms but turn that text into a valid function that returns `None` after logging.
- **Postfix `?`, `(`, and `[` stay on their operand's line** (§4.4 #5): Generalizes `RFC-0004`'s `?` rule and `RFC-0002`'s leading-`(` / `[` rule, so a missing `;` before a line starting with `(` or `[` is an error rather than a call or an index; only `tests/run/brace_syntax.ty` writes a postfix `(` on a new line today.
- **The value of `return` starts on its line** (§4.4 #2): Prevents a forgotten `;` after `return` from silently returning (or evaluating) the next line, at no cost to existing code; a long value can still break after an operator or inside parentheses.
- **Attributes keep their own lines** (§4.4 #6): Unchanged from `RFC-0001` and `RFC-0007`.
- **Block statements are not continued by `.`, `?`, or binary operators** (§4.3 #4): Keeps "a statement-position `if` is a statement" without exceptions; a `let` expresses the value form.
- **No type join without an expected type** (§4.6 #3): `if c { 1 } else { None }` needs an annotation, as `T | None` widening needs a target everywhere else in Typhoon; inference stays local.
- **Bare tuples are not tails** (§4.5 #1): `{ a, b }` would read as a `set`; `return a, b;` and `a, b = t;` are unchanged.
- **Assignments are never tails** (§4.3 #2): Assignment and compound assignment are statements in Typhoon (`RFC-0002` §4.2 #3, `RFC-0011` §4.1 #3), so they always end with `;`.
- **`panic(...)` and `process.exit(...)` as tails** (§4.5 #3): Lets `fn todo() -> int { panic("todo") }` and `else { panic("...") }` read naturally without a `Never` type.
- **`value is not used` stays an error** (§4.9 #1): Continues `sema`'s zero-warning convention.
- **`;;` and `;` after a declaration are errors; one `;` after a block statement is accepted** (§4.3 #1): The first two are typos; the third is a common Rust habit.
- **Several statements per line** (§4.3 #3): A direct consequence of `;`; `RFC-0002` §6.6a forbade it only because a line break was the terminator.
- **Manifest-verified migration** (§4.12–§4.13): Review by reproducibility and by comparing compiled output per entry and target, rather than by reading the diff.

## 7. Unresolved questions

The following questions are open for review (trade-offs in §6):

1. **Staging (§6.2)**: **A1 (Recommended)** `;` plus block values and `if` expressions (in whole-statement positions) first, `match` expressions second (after `RFC-0008` part 3b); nested `if` / `match` expressions, bare block expressions, and `loop` values later vs. **A2** everything at once after all of `RFC-0008` lands?
2. **Transition (§6.3)**: **B1 (Recommended)** one switch, with the repository migrated by the tool and no period that accepts both forms vs. **B2** accept both forms for a period (two termination rules in the parser)?
3. **Where `;` is required (§6.4)**: **C1 (Recommended)** after `let`, assignments, calls and other expression statements, `return` / `break` / `continue`, `import`, `const`, and bodiless signatures; not after `fn` / `struct` / `enum` / `impl` / `trait` bodies or after `if` / `while` / `for` / `match`; fields and variants keep line breaks or commas vs. **C2** Rust's exact rules (assignment and `return` may end a block without `;`, commas required between fields and variants)?
4. **Bare block expressions (§6.5)**: **D1 (Recommended)** not in this RFC; block values only in function bodies, `if` / `else` branches, and (step 2) `match` arms vs. **D2** add `{ ... }` as an expression now with a rule that separates it from `dict` / `set` literals?
5. **Existing `return x;` (§6.6)**: **E1 (Recommended)** leave the 865 trailing `return <value>` statements as they are; new code and documentation use tails vs. **E2** rewrite them as tails during the migration?
6. **Scheduling (§6.7)**: **F1 (Recommended)** RFC now; PR 1 at any time; the repository switch (PRs 2–3) after the `match` PRs (`RFC-0008` parts 3a and 3b) land; everything before milestone `B2` starts vs. **F2** implement immediately vs. **F3** after self-hosting?

**To verify during implementation.** The following points have not been measured or run yet. The implementation PRs report them, and a result that contradicts this RFC reopens the corresponding detail:

- Byte-identical HIR, IR, and WebAssembly after adding `;` is inferred from the code (backends do not read spans, the HIR dump prints none, §4.11 #5); the manifest comparison of PR 2 and PR 3 checks it on every entry and target.
- The corpus counts of §4.13 #7 come from an approximate scanner that matched the parser's statement ends on 12 examples (160 statements); the `tests/fail` counts may be off for files with deliberate syntax errors, and the embedded-source counts are heuristic (±20%).
- Whether any `# errors: N` count in `tests/fail` changes under the PR 3 recovery rules (§4.12 #3) or under §4.9 #4 in PR 4 (§4.12 #4), and whether the recovery gate of §4.14 #4 classifies every `;` of `examples/` and the `std` sources.
- That `tests/run/brace_syntax.ty` is the only source with a postfix `(` or `[` starting a line (§4.4 #5) is from a text search; the rewriter's report and PR 3's AST comparison confirm it.
- Compile time (§4.14 #2) has not been measured; the code-size and effort estimates of §4.14 #1 are rough (±50%).
- The comparison with other languages in §6.1 relies on their published documentation; for this RFC, only the Rust Reference (statements and block expressions), Swift's SE-0380, and the Gleam language tour were re-checked.
- Typhoon code outside this repository, including the two public forks, was not surveyed.
- The open PRs ([#116](https://github.com/Kilerd/typhoon/pull/116), [#117](https://github.com/Kilerd/typhoon/pull/117), and `RFC-0008` part 3b) are still moving; the conflict analysis behind §6.7 reflects their state on 2026-12-15.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | TBD |
| **Status** | Draft |
| **Outcome** | Pending review |
| **Decision rationale** | Pending review of the unresolved questions in §7. |
