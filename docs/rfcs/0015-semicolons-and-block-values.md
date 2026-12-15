# RFC-0015: Semicolon-Terminated Statements and Block Values

- **RFC Number**: 0015
- **Title**: Semicolon-Terminated Statements and Block Values
- **Status**: Draft
- **Start Date**: 2026-12-15
- **Depends on**: RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0008 (Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0011 (Accepted, [#78](https://github.com/Kilerd/typhoon/pull/78))
- **Supersedes**: `RFC-0002` §4.1 #3 and #5, §4.2 #1 and #3, §4.3 #1–#2, and §6.6c; adopts `RFC-0002` §6.1 Option D, which that RFC rejected (§4.1 lists every affected decision)
- **Related**: RFC-0001 (Struct Replaces Class, Accepted, [#55](https://github.com/Kilerd/typhoon/pull/55)), RFC-0005 (Modules and Imports, Accepted, [#60](https://github.com/Kilerd/typhoon/pull/60)), RFC-0007 (C Foreign Function Interface, Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70))
- **Implementation Order**: The repository switch (§4.13, PRs 1–3) lands after `RFC-0008` part 3a ([#116](https://github.com/Kilerd/typhoon/pull/116)) and part 3b (decision-tree lowering of `match`); block values and `if` expressions (PR 4) follow, and `match` expressions (step 2, §4.7) build on part 3b. Everything lands before milestone `B2` (front-end port) of `docs/DESIGN.md` §8 starts (§7 question 6).
- **Tracking**: [#119](https://github.com/Kilerd/typhoon/pull/119)

## 1. Summary

This RFC makes Typhoon statements end with `;` and gives blocks a value, following the Rust model as a strict subset:

1. **`;` ends every statement**: `let`, assignment, compound assignment, expression statements, `return`, `break`, `continue`, `import`, `const`, and bodiless signatures in `trait` and `extern` blocks end with `;`. Statement-position `if`, `while`, `for`, and `match` end at their closing `}` and take an optional `;`. Declarations with a body (`fn`, `struct`, `enum`, `impl`, `trait`, `extern`) take none (§4.3).
2. **Line breaks become whitespace**: The lexer stops emitting `Newline` tokens and instead marks each token that starts a new line. The continuation rules of `RFC-0002` §4.3 disappear: one line may hold several statements, and an operator may start a line. Besides error recovery, only four layout rules read the line-break flag: the value of `return` starts on its line; `struct` fields, `enum` variants, and `match` arms are separated by line breaks (or commas for fields and variants); the opening `{` of a block header stays on the header's line; and `?` never starts a line (§4.4).
3. **Blocks have values**: The last expression of a block without a `;` (its *tail*) is the value of the block. The tail of a function body is the function's result, and `return` stays available. A block without a tail has **no value**: it never becomes `None` implicitly, even where a `T | None` is expected, so every program that reports `missing return` today keeps reporting it (§4.5).
4. **`if` is an expression**: `let x = if c { a } else { b };`, `return if ...;`, an `if` as a function's tail, and an `if` nested inside any expression are valid. A value-producing `if` must have an `else`; branch types follow the expected type when there is one and must match exactly when there is none; diverging branches (`return`, `break`, `continue`, `panic(...)`, `process.exit(...)`) are allowed. An `if` expression inside a control-flow header must be parenthesized, keeping `RFC-0002` §4.4 #1's `LL(1)` invariant (§4.6).
5. **`match` becomes an expression in a second step** (§4.7), on top of the `RFC-0008` lowering; bare block expressions `{ ... }` are not added, because `{` in expression position stays a `dict` or `set` literal (§4.8).
6. **A one-time, tool-driven migration with zero codegen diff**: A repeatable tool adds the `;` across the repository in three PRs that keep CI green (accept both forms, migrate, accept only `;`). The migration changes no HIR, LLVM IR, or user WebAssembly byte, and programs that do not use block values or `if` expressions compile to byte-identical output after the language change (§4.12–§4.13).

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
| Strong typing, no silent `None` | A block without a tail has no value and never widens to `T \| None` (§4.5 #4). |
| Fast, simple front end | The parser loses its newline-skipping state; control-flow headers stay `LL(1)`. |
| Two backends, one behavior | Block values lower to existing HIR (`Stmt::If`, `Stmt::Return`, `ExprKind::Seq`); neither backend needs new lowering forms. |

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

The same program after the migration (§4.13). Only `;` is added: every simple statement ends with `;`, while `if`, `else`, `for`, and the function bodies end at their `}`:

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

With block values, `classify` can return the value of its `if` directly. Both versions are valid and compile to the same code:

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

The last expression of a block, written without `;`, is the value of the block. A function returns the value of its body; an `if` with an `else` is an expression wherever a value is expected:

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
    print(if len(accounts) % 2 == 0 { "even" } else { "odd" });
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

`first_negative` ends with an explicit `None`. Without it the body has no tail and can reach its end, so the compiler reports `missing return` exactly as it does today; a missing value is never read as `None` (§4.5 #4). `return` keeps working for early exits, and a final `return x;` stays valid next to a tail `x`.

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

Four layout rules keep reading the line break (§4.4): the value of `return` starts on the same line as `return`; `struct` fields, `enum` variants, and `match` arms are still separated by a line break (or a `,` for fields and variants); the `{` of a block header stays on the header's line; and `?` never starts a line.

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
fn first_negative(xs: list<int>) -> int | None {
    for x in xs {
        if x < 0 {
            return x;
        }
    }
}   # 1. error: missing return in function `first_negative` returning `int | None`

fn add(a: int, b: int) -> int {
    a + b;   # 2. error: missing return ... (help: remove this `;` to return the value)
}

fn bad_examples(c: bool, xs: list<int>) {
    let x = 1   # 3. error: expected `;` after a `let` declaration, found `print`
    print(x);

    let y = if c { 1 };              # 4. error: an `if` used as a value must have an `else` branch
    let z = if c { 1 } else { "1" }; # 5. error: `if` and `else` have incompatible types
    if c { xs.pop() }                # 6. error: the value of this `if` is not used (help: add `;`)
    if c { xs.append(1) } + 1;       # 7. error: an `if` statement cannot be continued with `+`
    if if c { True } else { False } { print(1); }  # 8. error: parenthesize the `if` expression
    let v = { let t = 1; t + 1 };    # 9. error: block expressions are not supported
    { print(1); }                    # 10. error: standalone blocks are not supported
}

fn sum(xs: list<int>) -> int {
    let mut s = 0;
    for x in xs { s += x; }
    return
        s;   # 11. error: expected `;` after `return`, found `s`
}
```

Until the second step, `let n = match c { ... };` keeps reporting `` `match` is a statement and cannot be used as an expression ``.

## 4. Reference-level design

> This section specifies the **recommended** option for each design axis in §6–§7. Each rule is stated once.

### 4.1 Relationship to accepted RFCs

| Accepted decision | Under this RFC |
|---|---|
| `RFC-0002` §4.1 #3: the lexer emits at most one `Newline` per non-blank line | **Superseded.** No `Newline` token; tokens carry a line-break flag (§4.2). |
| `RFC-0002` §4.1 #5: `;` is lexed only to report `semicolons are not used in typhoon` | **Superseded.** `;` is the statement terminator. |
| `RFC-0002` §4.2 #1: `expr_delim_depth`, `effective_pos()` | **Superseded.** Removed; nothing skips line breaks any more. |
| `RFC-0002` §4.2 #2: a block's `{` on the header's line | **Kept** (§4.4 #4). |
| `RFC-0002` §4.2 #3: `module` / `block` grammar, one statement per line | **Superseded** by §4.3: statements are `;`-terminated and may share a line. |
| `RFC-0002` §4.3 #1–#2: newline termination and the continuation table | **Superseded.** Line breaks are whitespace; only the rules of §4.4 read them. |
| `RFC-0002` §4.3 #3: discarded expression statements must be calls | **Kept**, applied to `;`-terminated statements, with a new help text (§4.9). |
| `RFC-0002` §4.4 #1: `LL(1)` headers, permanent invariant | **Kept.** `if` (and step-2 `match`) expressions are parenthesized inside headers (§4.6 #7). |
| `RFC-0002` §4.4 #2, §4.5: header recovery, Allman and `:` diagnostics | **Kept.** |
| `RFC-0002` §4.5 #2, §6.7a: standalone `{ ... }` blocks are rejected | **Kept** (§4.8). |
| `RFC-0002` §6.1 Option D: mandatory `;` (rejected) | **Adopted.** |
| `RFC-0002` §6.6a: single-statement single-line blocks | **Widened**: any number of statements may share a line. |
| `RFC-0002` §6.6b: fields separated by line break or `,` | **Kept** (§4.4 #3). |
| `RFC-0002` §6.6c: `;` forbidden | **Reversed**: `;` required (§4.3). |
| `RFC-0003` §3.3, §4.4: deferred `let x: T`, motivated by statement-only `if` | **Kept** as a feature; `if` expressions are the shorter form, and both lower to the same HIR (§4.11 #2). |
| `RFC-0004` §4.1 #4: `?` never starts a line | **Kept**, now enforced everywhere through the line-break flag (§4.4 #5). |
| `RFC-0004` §4.5: expression statements and must-use | **Kept** (§4.9). |
| `RFC-0004` §4.6 #2: `panic(...)` only as a statement, no `Never` type | **Extended**: `panic(...)` and `process.exit(...)` may also be a block's tail, where the block diverges; they stay invalid inside other expressions, and no `Never` type is added (§4.5 #3). |
| `RFC-0008` §4.1 #3: `match` layout and diagnostics | **Kept**; arms stay separated by line breaks (§4.4 #3). |
| `RFC-0008` §6.3 Option C1 and §4.12: statement-only `match`, expression form "later" | **Kept in step 1; superseded in step 2** (§4.7). |
| `RFC-0011` §4.1: compound assignment is a statement | **Kept**, with `;` (§4.3). |

The historical RFC texts are not edited by this RFC; §4.13 #6 lists the notes added on acceptance.

### 4.2 Lexical changes

1. **No `Newline` token**: `crates/lexer` no longer emits `TokenKind::Newline`. Line breaks (`\n`, `\r\n`), spaces, tabs, lone `\r`, blank lines, and `#` comments are all whitespace.
2. **Line-break flag**: Every token carries `line_start: bool`, `true` when at least one line break separates it from the previous token (or it is the first token of the file). Comments and blank lines between two tokens do not change the flag: it is `true` whenever the two tokens are on different lines. `Eof` carries the flag like any token. Only the rules of §4.4 read it.
3. **`;` (`TokenKind::Semi`)**: Scanned as today (`crates/lexer/src/scanner/operators.rs`); it becomes a terminator instead of a rejected token.
4. **Token dumps**: The lexer dump marks flagged tokens instead of printing `Newline` tokens. The lexer, parser, and AST snapshots that record byte offsets are regenerated (§4.12 #2).

### 4.3 Grammar and statement terminators

1. **Grammar (EBNF)** (changed productions only; all other productions are unchanged from `RFC-0001`–`RFC-0014`; `NEWLINE` disappears from every production):

```ebnf
module          ::= item* EOF
import_decl     ::= 'import' import_path ('as' IDENT)? ';'       # path syntax from RFC-0005
const_decl      ::= 'pub'? 'const' IDENT ':' type_expr '=' expr ';'
trait_method    ::= 'fn' IDENT generic_params? '(' param_list? ')' ('->' type_expr)? (block | ';')
extern_fn       ::= extern_signature ';'                         # signature syntax from RFC-0007

block           ::= '{' stmt* tail? '}'
stmt            ::= simple_stmt ';'
                  | block_stmt ';'?
simple_stmt     ::= let_stmt | assign_stmt | aug_assign_stmt | expr_stmt
                  | 'return' expr_or_bare_tuple?
                  | 'break' | 'continue'
block_stmt      ::= if_chain | while_stmt | for_stmt | match_stmt
tail            ::= expr                                         # never a bare tuple (§4.5 #1)
                  | if_chain                                     # step 2 adds match_stmt

if_chain        ::= 'if' header_expr block ('else' 'if' header_expr block)* ('else' block)?
primary         ::= ... | if_chain                               # §4.6; step 2 adds match_stmt
```

   - **Statement or tail**: Inside a block, a statement that starts with `if` (step 2: `match`) and is the last item before `}` with no `;` after it is the block's `tail`. An expression followed by `}` is the `tail`; followed by `;` it is an `expr_stmt`. `while` and `for` are never tails.
   - **`;` after a block statement**: One `;` directly after the final `}` of a statement-position `if` chain, `while`, `for`, or `match` is accepted and has no effect (the statement stays a statement; its branches stay unit context, §4.5 #3). Any other `;` that does not end a statement—`;;`, a `;` at the start of a block, a `;` after a top-level declaration's `}`—is an error (§4.10 #2).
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
| `if` / `else if` / `else` in statement position | none; one optional `;` | Ends at the final `}`; the tail of a block when last (§4.6). |
| `while`, `for` | none; one optional `;` | Bodies are always unit context. |
| `match` statement (`RFC-0008`) | none; one optional `;` | Step 2: the tail of a block when last (§4.7). |
| `import`, `const` | `;` | |
| `fn` with a body, `struct`, `enum`, `impl`, `trait`, `extern` block | none | A `;` after the closing `}` is an error (§4.10 #2). |
| Required `trait` method signature (no default body) | `;` | Replaces "signature followed by a line break". |
| `extern` function signature (`RFC-0007`) | `;` | |
| `@derive(...)`, `@link(...)` attributes | none | Unchanged. |
| `struct` fields, `enum` variants | `,` or line break | Unchanged (§4.4 #3). |
| `match` arms | line break | Unchanged (§4.4 #3). |

   This is a strict subset of Rust: Rust also accepts an assignment, `return`, `break`, or `continue` without `;` before `}`, and requires `,` between fields and variants. Relaxing the first group later accepts only programs this RFC rejects (§4.15).

3. **Where blocks begin and end**: A line break no longer ends anything, so a statement or declaration may span any number of lines and several may share a line (`let a = 1; let b = 2;`, `fn f() {} fn g() {}`). An `else` may follow `}` on the next line, as today.

4. **`}` followed by an operator**: A statement-position `if`, `while`, `for`, or `match` ends at its final `}`. If the next token cannot start a statement—`.`, `?`, `=`, a compound assignment operator, or a binary operator that has no prefix form (`+`, `*`, `/`, `//`, `%`, `**`, `==`, `!=`, `<`, `<=`, `>`, `>=`, `and`, `or`, `in`, `is`, `|`, `&`, `^`, `<<`, `>>`)—the parser reports §4.10 #13 and skips to the end of the statement. A token that can start an expression (`-`, `(`, `[`, `{`, `not`, `~`, a name or literal) starts the next statement. *Rationale*: continuing the expression would make the statement-position `if` a value and its branches value context, so `if c { f() } else { g() }.len()` would type differently from `if c { f() } else { g() }`; parentheses (`(if c { a } else { b }).len()`) or a `let` say the same thing explicitly, and accepting the continuation later is additive.

### 4.4 Where line breaks still matter

| # | Rule | Origin | Why it stays |
|---|---|---|---|
| 1 | **Missing `;` recovery**: when a statement needs `;` and the current token has `line_start`, the parser reports one error at the end of the previous token and continues with the current token as the next statement, consuming nothing. On the same line it reports and synchronizes to the next `;` (consumed), the next `line_start` token, or `}` (not consumed), skipping balanced `{ ... }`. | New | One missing `;` reports one error (§4.10 #1). |
| 2 | **`return` value on the same line**: a `return` whose next token has `line_start` and is not `;` or `}` reports §4.10 #12, and the parser skips to the next `;` (consumed) or `}`, so the mistake reports one error. | `RFC-0002` §4.3 #2 (`return` row) | A forgotten `;` after `return` must not turn the next line into the returned value: `return` + line break + `log(x);` would otherwise parse as `return log(x);`, which is valid in a function without a return type (`crates/sema/src/check.rs`, unit operands of `return`) and would silently run `log(x)`. No existing program has a `return` value on the next line (today that is an empty `return`). |
| 3 | **Field, variant, and arm separators**: `struct` fields and `enum` variants are separated by `,` or a line break (optional trailing `,`); `match` arms by a line break. | `RFC-0001`, `RFC-0002` §6.6b, `RFC-0008` §4.1 #3 | Unchanged layout. None of the 589 field and variant declarations in the corpus end with `,`; requiring commas is a separate decision (§6.4). |
| 4 | **`{` on the header's line**: the opening `{` of every block header follows the header's last token on the same line; the Allman diagnostic `` opening `{` must be on the same line as the header `` is kept. | `RFC-0002` §4.2 #2, §6.3 | `RFC-0002` §7 question 1 chose this layout; `;` removes its original reason (telling required `trait` methods from default bodies) but not the style decision, which this RFC does not reopen. |
| 5 | **No leading `?`**: a `?` with `line_start` reports `` a `?` must be on the same line as the expression it applies to ``. | `RFC-0004` §4.1 #4 | Unchanged rule; it now needs no bracket special case. |

Item recovery (`sync_to_item`) also uses the flag in place of "first token after a `Newline`". Nothing else reads it: trailing operators, a leading `.` or binary operator, `}` followed by `else` on the next line, multi-line literals and comprehensions, and generic-call speculation (`a<b>(c)`, `docs/DESIGN.md` §3.9) behave the same whether or not a line break appears between their tokens.

### 4.5 Block values and tail expressions

1. **Tail**: A block's tail is its last item when that item is an expression not followed by `;`, or an `if` (step 2: `match`) statement not followed by `;` (§4.3 #1). A bare tuple cannot be a tail (`{ a, b }` reads as a `set`); writing one reports §4.10 #15 with help `` write `(a, b)` ``.

2. **Result of a block**: Every block has exactly one result:
   - **Value of type `T`**: it has a tail of type `T` (including a tail of type `None`, the unit type) and can reach the tail.
   - **Diverges**: every path leaves the block through `return`, `break`, `continue`, `panic(...)`, or `process.exit(...)` (`Flow::Diverges`, `crates/sema/src/check.rs`), including a tail that itself diverges. A tail after a diverging statement is type-checked but not lowered, as statements after `return` are today.
   - **No value**: it has no tail and can reach its end.

3. **Contexts**: Each block is checked in one of two contexts.
   - **Unit context**: the body of a function without a return type (or `-> None`), every `while` and `for` body, the branches of an `if` used as a statement, and (step 1) every `match` arm. A *value of type `None`*, *diverges*, and *no value* are accepted. A value of any other type is an error (§4.10 #4) whose help depends on the tail: for a call, `` add `;` to discard the result ``; for a `Result`, the `RFC-0004` §4.5 #2 must-use help; otherwise, use the `if` as a value or remove the expression. In a function body the existing `` cannot return a value from function `f`, which returns no value `` is reported, with the `;` help added for calls.
   - **Value context with expected type `E`** (`E` is not `None`): the body of a function returning `E`, and the branches of an `if` (step 2: arms of a `match`) used as a value. A *value* must be assignable to `E` (`crates/sema/src/check.rs` `assignable`, including `T -> T | None` widening) and is coerced to `E`; *diverges* is accepted; *no value* is an error (#4). `panic(...)` and `process.exit(...)` are accepted as a tail in either context and make the block diverge; elsewhere in an expression they keep the `RFC-0004` §4.6 #2 error.

4. **No value is never `None` (normative)**: A block whose result is *no value* has no value in every context. It does not produce `None`, does not take part in `T -> T | None` widening, and is reported even when `E` is `T | None`. In a function body the error is the existing `` missing return in function `f` returning `E` ``; in an `if` (or step-2 `match`) branch it is §4.10 #7. Only an explicit tail or `return` produces `None`. Counter-example—this function is rejected today and stays rejected:

   ```typhoon
   fn find(xs: list<int>, target: int) -> int | None {
       for i in range(len(xs)) {
           if xs[i] == target {
               return i;
           }
       }
   }   # error: missing return in function `find` returning `int | None`
   ```

   Rust treats a block without a tail as `()`; Typhoon's unit value is `None`, and `assignable` lets `None` flow into `T | None` (`crates/sema/src/check.rs`). Copying the Rust rule literally would make `find` compile and return `None` whenever the loop finds nothing—turning today's compile error into a silent result. The *no value* result exists to prevent exactly that. A tail of type `None` written explicitly (`None`, or a call of a function without a return type) is a value, so `fn f() -> int | None { log(x) }` behaves as `return log(x);` does today.

5. **Function bodies and `return`**: The tail of a function body is the function's result. `return` keeps working anywhere, including before the end of a body that also has a tail. `missing return` becomes a three-way check: a body whose result is a value or diverges is accepted; *no value* in a function with a return type reports `missing return` with the existing label and help. When the body's last statement is an expression statement `e;` whose type is assignable to the return type, the error adds a label on the `;` with help `` remove this `;` to return the value `` and the `value is not used` error for that statement is not reported (§4.10 #3).

6. **Methods and `trait` default bodies** follow #5. `fn main()` follows #5 with its declared return type (`RFC-0004` §3.7: a body ending in `Ok(None)` returns it).

### 4.6 `if` expressions

1. **Syntax**: `if` may appear wherever an expression may, as a primary expression (§4.3 #1): `let` initializers, assignment and `return` operands, call and constructor arguments, operands of operators, container and comprehension elements, f-string holes (whose brace matching already nests, `crates/lexer/src/scanner/strings.rs`), and block tails. `else if` chains are allowed. Each branch is a block with optional statements and an optional tail.

2. **`else` is required for a value**: An `if` used as a value needs a final `else`; otherwise §4.10 #5 is reported. An `if` without `else` is still accepted as a statement and as the tail of a block in unit context. As the tail of a block in value context it is treated as a statement when every branch ends in *no value*, *diverges*, or a `None` value, so `missing_return.ty`-style programs keep reporting `missing return`; when any branch has a tail of another type, §4.10 #5 is reported instead.

3. **Typing**:
   - **With an expected type `E`** (the checking contexts of `RFC-0004` §4.2 #2: an annotation, an assignment to an existing local, field, or element, a parameter or method argument, a `return` operand and therefore a function body's tail, a container element, and the other operand of `==` / `!=`; plus the expected type of an enclosing branch): each branch is a value context with expected type `E` (§4.5 #3), and the `if` has type `E`.
   - **Without an expected type** (`let x = if ...` without annotation, operands, `print(...)` arguments): the first branch that does not diverge fixes the type `T`; every other non-diverging branch must have exactly type `T` (no widening and no least-upper-bound computation). A mismatch reports §4.10 #6; when one side is `None`, the help suggests an annotation (`` let x: int | None = if ... ``). If every branch diverges and there is no expected type, §4.10 #8 is reported.
   - A branch whose result is *no value* reports §4.10 #7, including under an expected `T | None` (§4.5 #4).

4. **Evaluation order**: The condition is evaluated, then exactly one branch. Inside a larger expression, operands to the left of the `if` are evaluated before it and operands to the right after it, as for any operand.

5. **Divergence and flow**: An `if` expression diverges iff all branches (including a required `else`) diverge; the statement that contains it then has `Flow::Diverges`. A diverging branch inside a larger expression is allowed: in `f(a, if c { b } else { return 0; })`, `a` is evaluated, and on the `return` path `f` is never called.

6. **Narrowing and definite initialization**: Branches are checked with the machinery of `check_if` (`crates/sema/src/check.rs`): the condition narrows the `then` branch and its negation the `else` branch (`RFC-0004` §4.3); after the `if`, narrowing (`narrow::join`) and definite-assignment states (`Assigned::join`, `RFC-0003` §4.4) are joined across non-diverging branches exactly as for an `if` statement. Example: `let n = if r is None { 0 } else { r };` types `r` as `int` in the `else` branch.

7. **Control-flow headers**: An `if` expression that appears in an `if`, `else if`, or `while` condition, a `for` iterable, or a `match` subject outside any `(...)`, `[...]`, or expression `{...}` reports §4.10 #14 and is parsed as if parenthesized. The parser tracks this with a header flag that delimiters reset (no lookahead), preserving `RFC-0002` §4.4 #1's `LL(1)` invariant: inside a header, `{` after a complete expression always opens the body.

8. **Not constant**: `if` expressions are not constant expressions (`const` initializers), like other non-literal expressions today.

### 4.7 `match` expressions (second step)

1. **Step 1**: `match` stays a statement (`RFC-0008` §4.4). A `match` at the end of a block is a statement, not a tail, and every arm body is unit context: an arm body ending in a non-`None` value reports §4.10 #4 with the note `` `match` cannot produce a value yet ``. `match` in expression position keeps `RFC-0008`'s diagnostic `` `match` is a statement and cannot be used as an expression `` (§4.10 #9).

2. **Step 2 syntax**: `match` becomes a primary expression and may be a block's tail (§4.3 #1). Arms keep the `RFC-0008` form `Pattern => block`; the arm block's tail is the arm's value.

3. **Step 2 typing**: A `match` used as a value types like an `if` with one branch per arm (§4.6 #3): each arm body is a value context with the expected type, or must match the first non-diverging arm without one. Exhaustiveness is checked as today (`RFC-0008` §4.4 #3), so there is no counterpart to the missing `else`. A `match` diverges iff every arm diverges. Narrowing and definite initialization join across non-diverging arms (`RFC-0008` §4.4 #4). Using a `Result` as the subject consumes it (`RFC-0008` §4.4 #1).

4. **Step 2 lowering**: `RFC-0008` §4.8 #2 compiles a `match` into a decision tree of `Stmt::Switch` and `Stmt::If` around the arm bodies, with arm-body deduplication through a hidden `arm_idx` and a trailing `Stmt::Switch`. A `match` expression uses the same tree; only each arm body's tail is lowered with the target of §4.11 #2 (assign, return, or hidden local). Because the target lives inside the arm body, deduplication and the `MAX_DECISION_NODES` fallback are unchanged.

5. **Headers**: A `match` expression inside a control-flow header is parenthesized, as in §4.6 #7.

6. **Not in this RFC**: the `Pat => expr,` arm shorthand (§4.15).

### 4.8 No bare block expressions

1. **Rule**: A block value exists only where the grammar already requires a block: function bodies, `if` / `else` branches, loop bodies, and `match` arms. In expression position, `{` keeps meaning a `dict`, `set`, or comprehension literal (`crates/parser/src/exprs.rs`); `{}` is an empty `dict`. At the start of a statement, `{` is still parsed as such a literal, and a statement that is not one reports `standalone blocks are not supported` (`RFC-0002` §4.5 #2, §6.7a, unchanged). An expression-position `{` that fails to parse as a literal reports §4.10 #10 instead of the literal's parse errors.
2. **Why not**: `{}`, `{ x }`, and `{ f() }` are valid `dict` / `set` literals today. A block expression would give each two meanings, resolvable only by changing what an existing literal means or by unbounded lookahead. It would also put a brace-bodied expression in header position, which `RFC-0002` §4.4 #1 forbids unparenthesized. `RFC-0002` §6.7a rejected standalone blocks for two reasons—the literal conflict and function-level scoping—and `RFC-0003` removed only the second.
3. **What a later RFC needs**: a spelling that cannot be a literal (for example a keyword-introduced block), or a change to the `dict` / `set` literal syntax with its own migration; parenthesization in headers; and, if wanted, `loop` with `break value`. Each is additive to this RFC.

### 4.9 Unused values and must-use

1. **`value is not used`** applies to expression statements terminated by `;`. The accepted forms are unchanged (`RFC-0002` §4.3 #3, `RFC-0004` §4.5 #1: calls, `?` on calls, plus `panic(...)` and `process.exit(...)`; `crates/sema/src/must_use.rs`). The rule no longer guards against line breaks, so its help changes from the continuation advice to `` this expression has no effect; remove it, or write `let _ = ...` to discard a value on purpose ``. It stays an error, keeping `sema`'s zero-warning convention (Rust only warns).
2. **Tails are values, not statements**: A tail is never checked by `value is not used`; its value is the block's result and is checked by §4.5 #3.
3. **`Result` must-use is unchanged**: `f();` with a `Result` type reports `` unused `Result` value `` (`RFC-0004` §4.5 #2). A `Result` tail in value context is used; in unit context it reports §4.10 #4 with the must-use help.
4. **One error per mistake**: When §4.5 #5 reports `missing return` with the "remove this `;`" help, or §4.10 #7 reports a branch whose last statement is `e;` with an assignable type, `value is not used` is not also reported for that statement.

### 4.10 Diagnostics and recovery

Messages follow the existing renderer (`crates/diag`); labels and help texts are listed where they are new.

1. **Missing `;`** (parser): `` expected `;` after <what>, found <token> ``, where `<what>` is the existing `expect_stmt_end` label (``a `let` declaration``, `an assignment`, `an expression statement`, `` `return` ``, `` `break` ``, `` `continue` ``, ``an `import` declaration``, `a constant declaration`, `a required method signature`, `an extern function signature`). When the found token has `line_start`, the primary label sits at the end of the previous token (``add `;` here``); otherwise on the found token. When the found token is `}` after an assignment, `let`, `return`, `break`, or `continue`, help: ``assignments, `let`, `return`, `break` and `continue` always end with `;` ``. Recovery follows §4.4 #1, so each missing `;` reports one error:

   ```text
   error: expected `;` after a `let` declaration, found `print`
    --> main.ty:2:14
     |
   2 |     let x = 1
     |              ^ add `;` here
   ```

2. **Unnecessary `;`**: `` unnecessary `;` `` (label: ``this `;` does not end a statement``; help: `remove it`) for `;;`, a `;` at the start of a block, and a `;` after a top-level declaration's `}` (§4.3 #1). One `;` after a statement-position block statement is accepted silently.

3. **A `;` that removes the result**:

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

4. **Unused block value** (unit context, §4.5 #3): `` the value of this `if` is not used `` (or ``this `while` body``, ``this `for` body``, `this match arm`, `this block`); label on the tail: `` this `int` value ends the block ``; help: `` add `;` to discard the result `` for calls, the `RFC-0004` must-use help for `Result`, and otherwise `` use the `if` as a value (`let x = if ...;`) or remove this expression ``. In a step-1 `match` arm, note: `` `match` cannot produce a value yet ``.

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

6. **Branch types**: `` `if` and `else` have incompatible types `` (labels: `` this branch is `int` `` on the first tail, `` expected `int`, found `str` `` on the offending tail); with an expected type, the existing `` mismatched types: expected `E`, found `T` `` is reported on the tail instead. When one side is `None` and there is no expected type, help: `` annotate the type, e.g. `let x: int | None = if ...` ``.

7. **Branch without a value**: `` this `else` branch has no value `` (or `if branch`, `match arm`); label at the branch's `}`: `the branch can reach its end without a value`; help: `` end the branch with an expression of type `E` ``, plus `` write `None` explicitly `` when `E` is `T | None`, or `` remove this `;` `` per §4.9 #4.

8. **All branches exit, no expected type**: `` cannot infer the type of this `if`: every branch exits `` (help: `` use an `if` statement, or annotate the type ``).

9. **`match` as a value in step 1**: unchanged message `` `match` is a statement and cannot be used as an expression `` (`crates/parser/src/match_stmt.rs`); help: `` declare `let x: T` before the `match` and assign it in each arm; `match` expressions are not supported yet ``. Removed in step 2.

10. **Block expression**: `block expressions are not supported` (label: `` this `{` starts a `dict` or `set` literal ``; help: `` move the statements before this expression, or use `if c { a } else { b }` for a conditional value ``); the balanced `{ ... }` is skipped.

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

13. **Block statement followed by an operator**: `` an `if` statement cannot be continued with `+` `` (or `while`, `for`, `match`; or `.`, `?`, `=` ...); label on the token: `` the `if` statement ended at the `}` before this ``; help for `if` and step-2 `match`: `` wrap it in parentheses to use its value: `(if ... { ... } else { ... }) + ...` ``.

14. **Unparenthesized `if` in a header**: `` an `if` expression in a condition must be in parentheses `` (or ``in a `for` iterable``, ``in a `match` subject``); label: `` this `if` is part of the condition ``; help: `` write `if (if a { b } else { c }) { ... }` ``.

15. **Bare tuple tail**: `a tuple at the end of a block must be in parentheses` (label on the first `,`; help: `` write `(a, b)` ``).

16. **`value is not used`**: unchanged message, new help (§4.9 #1).

The diagnostics `` opening `{` must be on the same line as the header ``, `` a `?` must be on the same line as the expression it applies to ``, `missing return ...` (default help unchanged), and ``unused `Result` value`` keep their texts. `semicolons are not used in typhoon` is removed.

### 4.11 Lowering, HIR, and backends

1. **AST (`crates/ast`)**: `Block` gains `tail: Option<Box<Expr>>`. `ExprKind::If { cond, then, elifs, else_ }` represents an `if` in expression or tail position; `StmtKind::If` remains for statement position. Step 2 adds `ExprKind::Match`. The AST dump prints both.

2. **Lowering targets**: `sema` lowers each block tail and each value-producing `if` (step 2: `match`) with one of four targets, chosen by position; diverging branches get no final store or return:
   - **Discard** (unit context): a tail `e` lowers to `hir::Stmt::Expr(e)`—identical to `e;`—or to nothing when `e` lowers to the unit constant (`hir::ExprKind::Unit`); a tail `if` lowers to `hir::Stmt::If` whose branches use *discard*.
   - **Return** (function body with a return type): a tail `e` is checked and lowered by the same path as `return e;` (`check_return`), producing `hir::Stmt::Return(Some(coerce(e, ret)))`; a tail `if` lowers to `hir::Stmt::If` whose branches use *return*. A trailing `return x;` and a tail `x` therefore produce identical HIR.
   - **Assign(local)**: `let x [: T] = if ...;` declares `x` as a deferred `let x: T` does and lowers the `if` to `hir::Stmt::If` whose branches end in `hir::Stmt::Assign { local: x, value }`—the HIR of the hand-written deferred-initialization form (`RFC-0003` §4.4). The branches are checked before `x` is declared, as for every `let` initializer (`RFC-0003` §4.2). `x = if ...;` with a plain local target uses the same target.
   - **Temp** (every other position, including tuple-pattern `let`s): a hidden local `t` (the existing `declare_hidden` mechanism used by `RFC-0011`), the `if` lowered with *assign(t)*, wrapped as `hir::ExprKind::Seq { stmts: [If ...], value: Local(t) }`.

3. **HIR invariant**: `ExprKind::Seq` is documented as never containing `return`, `break`, or `continue` (`crates/sema/src/hir.rs`). The *temp* target relaxes this: a `Seq` may contain them inside the `Stmt::If` (step 2: `Stmt::Switch`) produced by lowering an `if` or `match` expression. No other producer of `Seq` changes.

4. **Native backend**: `emit_if` always opens a fresh `if.end` block after both branches (`crates/codegen/src/emit.rs`), so a `ret` or loop `br` inside a branch leaves the emitter in a valid block, and code after the `Seq` is emitted into `if.end`. Operands evaluated before the `Seq` are SSA values that dominate `if.end`. `and` / `or` already carry their result through a stack slot rather than a phi node (`crates/codegen/src/emit/exprs.rs`), so a `Seq` on their right-hand side needs no predecessor bookkeeping—the same reason comprehensions inside `and` work today. No change is expected.

5. **WebAssembly backend**: `emit_if` opens an `if` with an empty block type (`crates/codegen-wasm/src/emit.rs`). `return` and `br` are stack-polymorphic in the WebAssembly validation rules, so they are valid inside that `if` even while operands of the enclosing expression sit on the operand stack; leaving the function or loop discards them. Loop labels are tracked by the same label stack as for `if` statements. No change is expected; the `wasmtime` golden cases of §4.14 #4 confirm it (§7).

6. **Garbage collection**: Hidden locals hold the same kinds of values as user locals. Natively every local is an entry-block `alloca` (`crates/codegen/src/emit.rs`), promoted by `mem2reg` and scanned conservatively by Boehm on the stack and in registers, as comprehension temporaries and `RFC-0011` hidden locals already are. WebAssembly v1 has no collector. No GC-specific work is needed.

7. **Spans**: Neither backend reads source spans except to report a wasm import diagnostic (`crates/codegen-wasm/src/lib.rs`), and the HIR dump prints none. The one span-derived order in `sema`—native-only uses sorted by `(module, span.start, span.end)` (`crates/sema/src/lib.rs`)—keeps its order under the migration, which only inserts bytes. This is why adding `;` cannot change any HIR, IR, or wasm byte (§4.12).

### 4.12 Zero-diff invariants

1. **PR 1 (accept both forms)**: Every existing program (none contains `;`) compiles to byte-identical HIR dumps, LLVM IR (`typhoon emit-ir`), and user WebAssembly modules. Golden outputs and `tests/fail` messages and `# errors: N` counts are unchanged, except that `tests/fail/semicolon_rejected.ty` is removed and its program moves to `tests/run`.

2. **PR 2 (repository migration)**: For every `.ty` file and every migrated embedded source, the HIR dump, LLVM IR, and user WebAssembly module are byte-identical before and after (checked by the tool's `--verify` mode, §4.13 #1); `typhoon_rt.wasm` and the native runtime are untouched; golden standard output and exit codes are unchanged on both backends; `tests/fail` messages and counts are unchanged (the parser still accepts the newline form, so recovery is the same). The 7 HIR, 26 IR, and 20 WAT snapshots are unchanged. The lexer (17), parser (25), and AST (1) snapshots, which record byte offsets and token streams, are regenerated where their sources were migrated; rendered-diagnostic snapshots in `sema` (39) and `diag` (11) change only where a quoted source line gained a `;`. Exceptions: none expected; any found is listed in the PR with its reason.

3. **PR 3 (only `;`)**: HIR, IR, and WAT stay byte-identical. Expected `tests/fail` exceptions, each listed in the PR: `aug_assign_syntax_expr_pos` and `aug_assign_syntax_trailing_comma` (`expected end of line after an assignment` becomes `` expected `;` after an assignment ``), `unused_value_leading_minus` (its expected help text is the old continuation advice, §4.9 #1). Cases whose comments describe line-break behavior (`unused_value_leading_*`, `unused_value_return_newline`) keep their messages and get updated comments; `crates/lexer/tests/layout.rs` and the parser's continuation tests are rewritten for the line-break flag.

4. **PR 4 (block values and `if` expressions)**: Programs that use neither tails nor `if` expressions compile to byte-identical HIR, IR, and WAT. Replacing a final `return e;` with a tail `e`, and replacing `let x: T;` plus one assignment per branch with `let x: T = if ...;`, also produce byte-identical output (§4.11 #2); IR and WAT snapshots pin both equivalences. `tests/fail` is unchanged.

5. **PR 5 (`match` expressions)**: Programs without `match` expressions compile to byte-identical output.

### 4.13 Migration

1. **Tool**: A workspace binary `typhoon-migrate` (`crates/migrate`, `publish = false`) lands with PR 1: `cargo run -p typhoon-migrate -- semicolons [--check | --verify] [PATH...]`, defaulting to the whole repository (`*.ty`, Typhoon sources embedded in `crates/**/*.rs`, and `typhoon` code blocks in `README.md` and `docs/DESIGN.md`).
   - **Algorithm**: Parse each source with the in-tree parser. For every simple statement, `import`, `const`, and bodiless signature that does not end with `;`, insert `;` at the statement's `span.end` (`Stmt.span` excludes the line break, `crates/ast/src/nodes.rs`), applying edits from the end of the file backwards. Statements that already end with `;` are skipped, so the tool is idempotent: a second run changes nothing, and `--check` exits non-zero when any edit would be made. A file the parser reports errors for is not rewritten and is listed for manual migration (expected: only `tests/fail` cases with deliberate syntax errors).
   - **Embedded sources**: In Rust files, the tool rewrites a string literal (raw or escaped) only when its decoded text parses without errors as a module, or as a function body passed to a known fragment helper (such as the `ok_main` test helpers of `crates/sema/tests`); offsets in the decoded text are mapped back through escapes, and the rewritten literal must parse again. `format!` templates, concatenated pieces, and deliberately broken sources are listed for manual migration (estimated 20–30% of embedded sources).
   - **`--verify`**: For each rewritten file, compile the original and the rewritten text with the in-tree compiler and compare the HIR dump (`typhoon_sema::dump::dump_program`), the LLVM IR, and the user WebAssembly module byte for byte; any difference fails.

2. **Repository PRs** (CI green after each):
   1. **Accept both**: `expect_stmt_end` accepts `;` as well as a line break; required `trait` methods and `extern` signatures accept a trailing `;`; one `;` after a block statement is accepted. The tool lands. (§4.12 #1)
   2. **Migrate**: Run the tool over the repository and hand-migrate the files it lists. CI adds `typhoon-migrate semicolons --check`. (§4.12 #2)
   3. **Only `;`**: The lexer drops `Newline` and sets `line_start`; the parser requires `;` (§4.3), applies §4.4, and deletes `expr_delim_depth`, `effective_pos`, and the continuation special cases. The tool and the `--check` step are removed; the PR description names its parent commit as the last one where the tool runs. (§4.12 #3)

3. **One switch for users, no transition period**: Users see one change, at PR 3. There are no tags or GitHub releases; the playground stores no user code (`web/main.js` has no local storage or share links); the website's compiler and examples ship in one image. Keeping both forms accepted means keeping two termination rules, the newline machinery, doubled parser tests, and two rules for the self-hosted port to implement; a long-lived "both" is Approach III (§6.1).

4. **Reviewing PR 2**: The diff (about 8,573 insertions in `.ty` files and about 3,200 in embedded sources) is not reviewed line by line. The evidence is: re-running the tool from the base commit reproduces the PR head byte for byte; `--check` is clean; `--verify` passes; CI shows the snapshot changes of §4.12 #2 and nothing else; and the hand-migrated files are listed in the PR description and reviewed individually.

5. **Branches in flight**: Between PR 2 and PR 3, the `--check` step fails any branch that adds old-syntax sources until its author runs `cargo run -p typhoon-migrate -- semicolons`. PR 3 lands after `RFC-0008` parts 3a and 3b and the other open compiler PRs have merged and `--check` passes on `master`. A branch that is still open after PR 3 merges PR 3's parent commit, runs the tool there, and then merges `master`.

6. **Documents**: Historical RFCs keep their text and examples, as before (`RFC-0002`'s examples predate `let`). On acceptance, `RFC-0002` gets a note under its header naming the sections superseded by this RFC (§4.1), the README index marks `RFC-0002` as partly superseded, and notes are added to `RFC-0003` §3.3, `RFC-0004` §4.6 #2, and `RFC-0008` §6.3 / §4.12. Other documents follow §4.16.

7. **Corpus size** (at `ed88d4d`): 780 `.ty` files (26,688 lines), of which 761 change: 2,369 `let`, 3,349 expression statements, 1,245 `return`, 989 assignments, 75 `break` / `continue`, 280 `import`, 159 `const`, and 108 bodiless signatures (8,573 insertions; one statement in `tests/fail/semicolon_rejected.ty` already has its `;`). Only 63 of these statements span lines; 28 sit in single-line blocks (25 of them `{ return x }`). Embedded sources: about 76 Rust files, about 735 complete programs (2,488 statements) and 384 function-body fragments (699 statements). Documentation: 27 insertions in 5 `README.md` blocks and 85 in 13 `docs/DESIGN.md` blocks. In the whole corpus, 7 statements start with `(`, `[`, `{`, or `-`, all in `tests/fail`.

### 4.14 Implementation plan, performance, and tests

1. **PRs and what users can write after each**:

| PR | Content | After it lands |
|---|---|---|
| 1 | Parser accepts `;`; migration tool | `;` is optional. |
| 2 | Repository migration | Same language; all repository code uses `;`. |
| 3 | `;` required, line-break flag, newline machinery removed | Several statements per line, leading operators, multi-line expressions anywhere; `return x;` everywhere. |
| 4 | Block tails, `if` expressions, §4.9–§4.10 diagnostics | `fn add(a: int, b: int) -> int { a + b }`, `let x = if c { 1 } else { 2 };`, `fn sign(n: int) -> str { if n < 0 { "neg" } else { "pos" } }`. Step 1 is complete. |
| 5 | `match` expressions (step 2) | `let n = match c { Color.Red => { 1 } _ => { 0 } };`; a `match` as a function's tail. |
| 6 | Documentation (§4.16) | — |

   PRs 1–3 are mechanical; PR 4 carries the type rules. Estimated non-test code: lexer about ±60 lines; parser about −250 / +350; AST about +80; `sema` about +400–600 for step 1 and +150–250 for step 2; backends 0–20; migration tool 300–500. Tests add about 1.5k lines. Total effort: about 5–7 working days (±50%).

2. **Compile time**: The front end stops scanning past `Newline` tokens in `effective_pos()`, and the token count stays roughly constant (one `Newline` per line is replaced by one `;` per statement). HIR and IR are unchanged by PRs 1–3, so the `clang` stage is unchanged. PR 3 and PR 4 confirm with `bench/compile_time.py --check`.

3. **Run time**: Unchanged for programs that do not use the new forms (§4.12). `if` expressions in `let`, `return`, and tail positions lower to the same HIR as the hand-written form; nested ones add one entry-block slot that `mem2reg` promotes.

4. **Golden tests** (every case runs natively and on `wasmtime`, tagged with the milestone `CURRENT_MILESTONE` names when the PR lands, as `RFC-0008` §4.11 explains):
   - `tests/run`: several statements per line; leading binary operators and `.` chains; `}` and `else` on separate lines; tails in functions, methods, `trait` default bodies, and `fn main() -> Result<None, E>`; `if` expressions in every position of §4.6 #1, including `else if` chains, nested `if` expressions, and f-string holes; diverging branches (`return`, `break`, `continue`, `panic`) inside `if` expressions nested in call arguments and binary operands, inside loops, on both backends; narrowing and definite initialization through `if` expressions; a `T | None` function ending in an explicit `None` tail; step 2: `match` expressions in the same positions, with `|` arms that exercise arm deduplication.
   - `tests/fail`: one case per diagnostic of §4.10, plus the counter-example of §4.5 #4 under `-> int | None`.
   - Snapshots: IR and WAT snapshots for `return x;` versus a tail `x`, deferred initialization versus `let x = if ...`, and a nested `if` expression with `return` in one branch.
   - **Recovery gate**: a test deletes each `;` of `examples/` and the `std` sources in turn and asserts at most one parser diagnostic (none when the `;` ended an expression statement directly before `}`, which turns it into a tail).

### 4.15 Future possibilities

Each item is additive and not blocked by this RFC:

- **Bare block expressions** (`let v = do { ... }`-style), under the conditions of §4.8 #3, together with `loop` and `break value`.
- **`Pat => expr,` arm shorthand** for `match` expressions.
- **Rust's remaining leniencies**: assignments, `return`, `break`, and `continue` without `;` before `}`; continuing a statement-position `if` or `match` with `.` or `?` (§4.3 #4).
- **A `Never` type** that would let `panic(...)` appear anywhere in an expression (`RFC-0004` §4.6 #2).
- **A formatter** (milestone `M5`) that removes the optional `;` after block statements and can rewrite a final `return x;` as a tail.

### 4.16 Superseded decisions and documentation updates

Upon acceptance, the implementation PRs update (each PR updates what it makes stale; PR 6 rewrites examples to show block values):

- **`docs/DESIGN.md`**: §1.2 and §1.3 (no longer "semicolon-free"), §3.1 (statement terminators, the line-break rules of §4.4, unused values), §3.2 (function results by tail), §3.4 (deferred initialization next to `if` expressions), §3.5 (`if` expressions; `classify` example), §3.10 (staged `match` expressions), §6.1 (the parser rationale no longer mentions newline termination), and every code example.
- **`README.md`**: the "semicolon-free statements" line of the overview and all code examples.
- **`site/`, `examples/`, and `web/main.js`**: migrated by PR 2 (the playground's fallback program is updated by hand); the highlighter needs no change, as `;` is not a highlighted operator.
- **RFC notes**: as listed in §4.13 #6.

## 5. Drawbacks

1. **Reverses an accepted decision**: `RFC-0002` chose semicolon-free statements; this RFC adds about 8,573 `;` to the `.ty` corpus and about 3,200 to embedded sources, and changes every snippet in `README.md` and `docs/DESIGN.md`.
2. **More punctuation**: Typhoon looks less like Python and more like Rust; the line break no longer ends a statement by itself.
3. **Two ways to return**: A final `return x;` and a tail `x` mean the same thing. Without a formatter, both styles coexist (§7 question 5).
4. **Stricter than Rust**: Rust code that ends a block with an assignment or `return` without `;`, or chains `.method()` after a statement-position `match`, is rejected here (§4.3 #2, #4).
5. **Uneven between steps**: Between PR 4 and PR 5, `if` can produce a value and `match` cannot.
6. **Gluing across lines**: As in Rust, a missing `;` before a line that starts with `(`, `[`, or `-` joins the two lines into one expression. In practice the result does not compile—a statement starting with `-` or `[` is rejected by `value is not used` unless it is a call (§4.9), and a tuple assignment `(a, b) = t;` glued to the previous line becomes an assignment to a call or gains a second `=`—but the error then points at the second line.
7. **Control flow inside expressions**: A `return` inside an `if` expression nested in a call argument makes evaluation order observable, and relaxes a documented HIR invariant (§4.11 #3).
8. **Migration cost**: About a week of work, one large mechanical PR, and a short window in which open branches must run the tool.

## 6. Alternatives

§6.1 compares the overall approaches. §6.2–§6.7 correspond to the six review questions in §7 (option codes `A1`–`F3`). §6.8 records choices settled by this RFC (marked *Chosen*); they are not open questions unless reopened during review.

### 6.1 Overall approach

- **Approach I (Recommended): A strict subset of Rust's rules, in two steps.** Step 1: `;` required, line breaks are whitespace, function bodies and `if` / `else` branches produce values, `if` expressions. Step 2: `match` expressions on the `RFC-0008` lowering. No bare block expressions, `Pat => expr,`, `loop` values, or `return` as an expression. *Strengths*: Implements the rule of §2—a `;` makes a statement, and the expression without `;` is the value; every omission is "Rust accepts, Typhoon rejects for now", so relaxing later breaks nothing; codegen is untouched. *Trade-offs*: The costs in §5.
- **Approach II: All of Rust at once**: `match` expressions, bare block expressions, `loop` with `break value`, and a user-visible `Never` type in one change. *Strengths*: One switch, Rust parity. *Trade-offs*: Must first solve `{ x }` (block or `set`, §4.8), waits for all of `RFC-0008` to land, and is two to three times the scope of Approach I.
- **Approach III: Optional `;`**: a line break or `;` ends a statement, plus block tails (as in Kotlin and Scala 3). *Strengths*: No migration. *Trade-offs*: Does not implement the rule of §2—with optional `;`, the presence of `;` no longer distinguishes a statement from a value, so the tail must be recognized by position alone; the continuation rules and `effective_pos()` all remain; and whether a final `x` is the value or a discarded expression conflicts with `value is not used`.
- **Approach IV: Automatic semicolon insertion** (Go). The lexer inserts `;` at line ends after certain tokens. *Strengths*: The parser sees explicit `;`. *Trade-offs*: The source shows no `;`; `RFC-0002` §6.1 Option B already rejected this because it forbids `}` and `else` on separate lines, leading `.` chains, and multi-line literals without trailing commas. JavaScript's variant (insert `;` only when parsing fails) shows how hard the rules are to explain.

Other languages: Swift 5.9 makes `if` and `switch` expressions with single-expression branches in limited positions; Zig requires `;` but needs labeled `break` to give a block a value; Gleam has neither `;` nor `return`, and a block's value is its last expression. None of them combines `{}` dict / set literals with block values, which is why §4.8 keeps them apart.

### 6.2 Staging (Question 1)

- **Option A1 (Recommended): Two steps.** Step 1 (PRs 1–4) as in §4.3–§4.6; step 2 (PR 5) adds `match` expressions after `RFC-0008` part 3b. *Strengths*: Step 1 does not wait for `match` lowering and does not conflict with the `RFC-0008` PRs in flight; step 2 is a small change on top of both (§4.7 #4). *Trade-offs*: For a while `if` produces values and `match` does not (§5 #5).
- **Option A2: One change after all of `RFC-0008` has landed.** *Strengths*: No intermediate state. *Trade-offs*: Delays every part of this RFC behind the `match` work, and puts the largest change in one PR series.

### 6.3 Transition (Question 2)

- **Option B1 (Recommended): One switch, tool-driven** (§4.13 #3). *Strengths*: One parser rule; no project has users who would need a grace period (no releases, no stored playground code). *Trade-offs*: External code, if any exists, must run the tool at a known commit.
- **Option B2: Accept both forms for a period**, selected by a command-line flag or a per-file marker. *Strengths*: External code keeps compiling. *Trade-offs*: Two termination rules in the parser, `expr_delim_depth` cannot be deleted, tests double, and the self-hosted port would have to implement both; kept indefinitely, it is Approach III.

### 6.4 Where `;` is required (Question 3)

- **Option C1 (Recommended): The table of §4.3 #2.** `;` after `let`, assignments, compound assignments, expression statements, `return`, `break`, `continue`, `import`, `const`, and bodiless signatures; none after `fn` / `struct` / `enum` / `impl` / `trait` / `extern` bodies or after statement-position `if` / `while` / `for` / `match` (one optional `;` allowed there); fields and variants keep line breaks or commas. *Strengths*: One rule ("a statement that does not end in `}` ends in `;`"); a strict subset of Rust; no change to declarations with bodies or to `struct` / `enum` layout. *Trade-offs*: Slightly stricter than Rust.
- **Option C2: Rust's exact rules**, including assignment, `return`, `break`, or `continue` as the last item without `;`, and `,` required between fields and variants. *Strengths*: Rust code ports verbatim. *Trade-offs*: An assignment would become a unit-valued tail, although assignment is a statement and never an expression in Typhoon (`RFC-0011` §4.1 #3), and requiring commas changes 589 field and variant declarations for an unrelated reason.

### 6.5 Bare block expressions (Question 4)

- **Option D1 (Recommended): Not in this RFC** (§4.8). *Strengths*: `{}` and `{ x }` keep their meaning; headers stay `LL(1)` with no new parenthesization rule beyond `if` / `match`. *Trade-offs*: Scoped temporaries inside an expression need an `if`, a helper function, or a statement before the expression.
- **Option D2: Add `{ ... }` as an expression now**, disambiguated from literals by a rule (for example: a `{` whose contents parse as statements is a block). *Strengths*: Rust parity. *Trade-offs*: `{ x }` and `{ f() }` parse both ways; any rule either changes the meaning of existing literals or depends on content beyond bounded lookahead, and header position needs another restriction.

### 6.6 Existing `return x;` (Question 5)

- **Option E1 (Recommended): Leave them.** The migration only adds `;`; 865 of 1,695 function bodies end with `return <value>` and stay that way. New code, `README.md`, and the website's examples use tails where they read better. *Strengths*: Keeps the migration PR provably mechanical (§4.12 #2). *Trade-offs*: Two styles coexist until a formatter exists.
- **Option E2: Rewrite final `return x;` as tails during migration.** *Strengths*: One style from day one. *Trade-offs*: Can only land after PR 4; mixes a style rewrite into the mechanical migration, although the output stays byte-identical (§4.12 #4).

### 6.7 Scheduling (Question 6)

- **Option F1 (Recommended): Write the RFC now; implement PRs 2–3 after `RFC-0008` parts 3a and 3b and the other open compiler PRs land, and finish before milestone `B2` starts.** PR 1 can land at any time. *Strengths*: Avoids rebasing the `match` work over a repository-wide diff; the self-hosted front end is written once, in the new syntax. *Trade-offs*: The open `RFC-0008` work adds about 310 single-line arm blocks (mostly `Pat => { return x }`) in the old syntax, which the tool then migrates.
- **Option F2: Implement immediately**, before the `match` PRs land. *Strengths*: Earliest switch. *Trade-offs*: Every open branch conflicts with PR 2 and must run the tool.
- **Option F3: After self-hosting.** *Strengths*: No interference with the current roadmap. *Trade-offs*: The self-hosted lexer, parser, and every ported module are migrated afterwards, the newline handling is ported and then removed, the `B2` dump baselines are rebuilt, and every later syntax change is made in two compilers (§2).

### 6.8 Smaller fixed choices (Chosen)

- **The value of `return` starts on its line** (§4.4 #2): Prevents a forgotten `;` after `return` from silently returning (or evaluating) the next line, at no cost to existing code; a long value can still break after an operator or inside parentheses.
- **Block statements are not continued by `.`, `?`, or binary operators** (§4.3 #4): Keeps "a statement-position `if` is a statement" without exceptions; parentheses express the value form.
- **No type join without an expected type** (§4.6 #3): `if c { 1 } else { None }` needs an annotation, as `T | None` widening needs a target everywhere else in Typhoon; inference stays local.
- **`if` and `match` expressions are parenthesized in headers** (§4.6 #7): The `RFC-0002` §4.4 #1 invariant, applied as that RFC prescribes for brace-bodied expressions.
- **Bare tuples are not tails** (§4.5 #1): `{ a, b }` would read as a `set`; `return a, b;` and `a, b = t;` are unchanged.
- **Assignments are never tails** (§4.3 #2): Assignment is a statement in Typhoon (`RFC-0011` §4.1), so it always ends with `;`.
- **`panic(...)` and `process.exit(...)` as tails** (§4.5 #3): Lets `fn todo() -> int { panic("todo") }` and `else { panic("...") }` read naturally without a `Never` type.
- **`value is not used` stays an error** (§4.9 #1): Continues `sema`'s zero-warning convention.
- **`;;` and `;` after a declaration are errors; one `;` after a block statement is accepted** (§4.3 #1): The first two are typos; the third is a common Rust habit with no effect.
- **Several statements per line** (§4.3 #3): A direct consequence of `;`; `RFC-0002` §6.6a forbade it only because a line break was the terminator.
- **Tool-verified migration** (§4.13): Review by reproducibility and byte-identical output rather than by reading the diff.

## 7. Unresolved questions

The following questions are open for review (trade-offs in §6):

1. **Staging (§6.2)**: **A1 (Recommended)** `;` plus block values and `if` expressions first, `match` expressions second (after `RFC-0008` part 3b); bare block expressions and `loop` values later vs. **A2** everything at once after all of `RFC-0008` lands?
2. **Transition (§6.3)**: **B1 (Recommended)** one switch, with the repository migrated by the tool and no period that accepts both forms vs. **B2** accept both forms for a period (two termination rules in the parser)?
3. **Where `;` is required (§6.4)**: **C1 (Recommended)** after `let`, assignments, calls and other expression statements, `return` / `break` / `continue`, `import`, `const`, and bodiless signatures; not after `fn` / `struct` / `enum` / `impl` / `trait` bodies or after `if` / `while` / `for` / `match`; fields and variants keep line breaks or commas vs. **C2** Rust's exact rules (assignment and `return` may end a block without `;`, commas required between fields and variants)?
4. **Bare block expressions (§6.5)**: **D1 (Recommended)** not in this RFC; block values only in function bodies, `if` / `else` branches, and (step 2) `match` arms vs. **D2** add `{ ... }` as an expression now with a rule that separates it from `dict` / `set` literals?
5. **Existing `return x;` (§6.6)**: **E1 (Recommended)** leave the 865 trailing `return <value>` statements as they are; new code and documentation use tails vs. **E2** rewrite them as tails during the migration?
6. **Scheduling (§6.7)**: **F1 (Recommended)** RFC now; repository switch after the `match` PRs (`RFC-0008` parts 3a and 3b) land and before milestone `B2` starts vs. **F2** implement immediately vs. **F3** after self-hosting?

**To verify during implementation.** The following points have not been measured or run yet. The implementation PRs report them, and a result that contradicts this RFC reopens the corresponding detail:

- Byte-identical HIR, IR, and WebAssembly after adding `;` is inferred from the code (backends do not read spans, the HIR dump prints none, §4.11 #7); PR 2's `--verify` checks it on the whole corpus.
- The corpus counts of §4.13 #7 come from an approximate scanner that matched the parser's statement ends on 12 examples (160 statements); the `tests/fail` counts may be off for files with deliberate syntax errors, and the embedded-source counts are heuristic (±20%).
- Whether any `# errors: N` count in `tests/fail` changes under the PR 3 recovery rules (§4.12 #3), and whether the recovery gate of §4.14 #4 holds for every `;`.
- WebAssembly validity of `return` and `br` inside an `if` with operands of the enclosing expression on the stack follows from the specification (§4.11 #5) and is confirmed by the `wasmtime` golden cases of §4.14 #4; the native claim of §4.11 #4 is confirmed by the IR snapshots.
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
