# RFC-0002: Brace-Delimited Blocks

- **RFC Number**: 0002
- **Title**: Brace-Delimited Blocks
- **Status**: Accepted
- **Start Date**: 2026-12-11
- **Decision Date**: 2026-12-11
- **Implementation Order**: Lands before RFC-0001 (`struct` replaces `class`)
- **Tracking**: [#54](https://github.com/Kilerd/typhoon/pull/54)

> **Note**: Parts of this RFC are superseded by [RFC-0015](0015-semicolons-and-block-values.md) (§4.1 there): statements end with `;`, and line breaks are whitespace except where RFC-0015 §4.4 keeps them. Superseded: §4.1 #3 (one `Newline` per non-blank line; tokens now carry a line-start mark instead), §4.1 #5 (`;` lexed only to be rejected), §4.2 #1 (`expr_delim_depth` and `effective_pos()`), §4.2 #3 (one statement per line), §4.3 #1–#2 (newline termination and the continuation table; its rule that a leading `(` or `[` never continues the previous line survives as RFC-0015 §4.4 #5), and §6.6c (`;` forbidden, now required). §6.1 Option D (mandatory `;`) is adopted, and §6.6a (single-line blocks) is widened to any number of statements per line. Everything else, including `{` on the header's line (§4.2 #2), header parsing (§4.4), recovery (§4.5), and the rule that a discarded expression statement must be a call (§4.3 #3), is kept. The text and examples below are left as accepted.

## 1. Summary

This RFC replaces Typhoon's colon-and-indentation block syntax with uniform brace-delimited `{ ... }` blocks across the entire language while retaining Typhoon's Python-like semicolon-free expression and statement ergonomics:

1. **Uniform `{ ... }` blocks**: Every block-bearing construct—`fn`, `if` / `else if` / `else`, `while`, `for`, `trait`, transitional `class`, and future `struct` / `impl`—opens with `{` and closes with `}`, removing block-header `:` and significant indentation (`INDENT`/`DEDENT`).
2. **Preserve Pythonic ergonomics**: Statements remain newline-terminated with **no semicolons**; `if` / `while` / `for` headers require no outer parentheses; colons stay wherever they carry non-block meaning (type annotations `x: float`, generic bounds `T: Shape`, dict literals/comprehensions `{"a": 1}`, string slices `s[a:b]`, and f-string format specs `f"{x:.2f}"`); f-strings, comprehensions, local type inference, and `#` line comments remain unchanged.
3. **Safe parser-driven newline handling**: The lexer drops its indentation stack and bracket counter, emitting at most one `Newline` per non-blank physical line; the parser skips newlines inside `()`, `[]`, and expression `{}` via `expr_delim_depth`, parses control-flow headers containing `{}` set/dict literals in `LL(1)` without extra parentheses, and rejects non-call expression statements so broken multi-line expressions never silently discard values.
4. **Companion syntax decisions**: Companion rules—brace placement, `elif`/`pass` retirement, single-line blocks, field separators, `;`, standalone `{ ... }`, and `\t` whitespace—are evaluated in §6 and listed as orthogonal review items in §7.

## 2. Motivation

Typhoon aims for Python-like readability, Rust-like strong static typing, a `struct`-oriented data model, fast AOT compilation to a single native binary, and Go-competitive single-threaded performance.

As Typhoon's syntax evolved toward `fn`, `trait`, generics `<T: Bound>`, and `struct` + `impl` (RFC-0001), significant indentation with block-header `:` created three concrete sources of friction:

1. **Structural mismatch with `struct`/`impl` declarations**: Combining Rust-style top-level declarations (`fn`, `trait`, `struct`, `impl`, `<T: Eq + Hash>`) with colon-introduced indented bodies mixes two visual idioms. Using `:` both for type annotations/bounds and for block headers also crowds signatures like `fn total<T: Shape>(xs: list<T>) -> float:`.
2. **Whitespace fragility and boilerplate**: Indentation blocks require synthetic `INDENT`/`DEDENT` lexing, reject tabs outright, break easily on copy-paste or mechanical refactoring, and force placeholder `pass` statements for empty marker types (`struct Marker:`) and empty trait implementations.
3. **Coupled error recovery**: Because the lexer's bracket counter had to suppress `Newline`/`INDENT`/`DEDENT` across `()`, `[]`, and `{}` alike, a single unclosed `(` inside a function could swallow newlines across the rest of the file and cascade diagnostics into subsequent functions.

Switching all block constructs to `{ ... }` while keeping semicolon-free statements, unparenthesized control-flow headers, `for x in ...`, f-strings, comprehensions, keyword constructors, and local type inference resolves these issues without sacrificing readability. Because Typhoon has no struct-brace literal syntax (`Point { x: 1.0 }` does not exist; constructors use `Point(x=1.0)`), brace blocks coexist cleanly with `{1, 2}` sets and `{"a": 1}` dicts even inside `if` and `for` headers.

Landing RFC-0002 **before** RFC-0001 lets `struct`, `impl`, and `@derive` enter the compiler directly in final brace syntax instead of being implemented in indentation syntax and immediately rewritten.

## 3. Guide-level explanation

### 3.1 Functions and control flow

Every function and control-flow body is delimited by `{ ... }`. Conditions require no outer parentheses, `else if` chains branches, and `else` may appear on the same line as `}` or on the following line.

```typhoon
fn classify(n: int) -> str {
    if n < 0 {
        return "negative"
    } else if n == 0 {
        return "zero"
    } else {
        return "positive"
    }
}

fn sum_odd_below(limit: int) -> int {
    total = 0
    for i in range(limit) {
        if i % 2 == 0 {
            continue
        }
        if i > 6 {
            break
        }
        total = total + i
    }
    return total
}

fn main() {
    print(classify(-1), classify(0), classify(4))

    n = 0
    while n < 3 {
        n = n + 1
    }
    if n == 3 {
        print(n, sum_odd_below(10))
    }
    else {
        print("unexpected")
    }
}
```

Expected output:

```text
negative zero positive
3 9
```

### 3.2 Set and dict literals directly in control-flow headers

Because `{` is never a postfix or struct-literal operator in Typhoon, set literals, dict literals, and comprehensions work directly in `if`, `while`, and `for` headers with no extra parentheses:

```typhoon
fn main() {
    x = 2
    if x in {1, 2, 3} {
        print("hit")
    }

    if {"a": 1}["a"] == 1 {
        print("indexed")
    }

    for k in {"a": 1, "b": 2} {
        print(k)
    }

    xs = [-1, 2, 0, 4]
    if len({v for v in xs if v > 0}) == 2 {
        print("two positives")
    }
}
```

Expected output:

```text
hit
indexed
a
b
two positives
```

### 3.3 Multi-line expressions and line-break boundaries

Newlines are ignored anywhere inside `(...)`, `[...]`, and expression `{...}` (including multi-line comprehensions), after trailing binary/comparison/boolean operators, `=`, `:`, `->`, `.`, or `for ... in`, and before a leading `.` method call. Newlines **do** terminate statements after `return` and before leading `(`, `[`, `{`, `+`, `-`, `~`, or `not`:

```typhoon
fn compute(
    a: int,
    b: int,
    c: int,
) -> int {
    # Trailing `=` and `+` continue onto the next line
    total =
        a +
        b +
        c
    return total
}

fn early_exit(flag: bool) {
    if flag {
        return
        print("never reached")  # separate statement; `return` ended at newline
    }
    print("continued")
}

fn main() {
    # Multi-line dict literal and set comprehension ignore interior newlines
    scores: dict<str, int> = {
        "alice": compute(
            1,
            2,
            3,
        ),
        "bob": 10,
    }
    doubled = {
        v * 2
        for v in scores.values()
        if v > 5
    }

    # Leading-`.` method chain continues across lines
    label = "  Typhoon  "
        .strip()
        .lower()

    # Leading `(` (and `[`) starts a new statement, never continues the line above
    pair = (10, 20)
    first = scores["alice"]
    (u, v) = pair

    print(label, first, u + v, sorted(doubled))
    early_exit(True)
}
```

Expected output:

```text
typhoon 6 30 [12, 20]
```

Because non-call expression statements are compile errors (§4.3), accidentally breaking before a binary operator (`total = a\n    - b`), before a call/index (`x = f\n(y)`), or after `return` (`return\n42`) is caught at compile time instead of silently discarding a value.

### 3.4 Empty blocks and single-line blocks

Empty blocks are written `{}` (no `pass` needed). A block containing a single statement may be written on one line; multiple statements still require separate lines because `;` is forbidden.

```typhoon
fn noop() {}

fn clamp_zero(x: int) -> int {
    if x < 0 { return 0 }
    return x
}

fn pick(a: int, b: int) -> int {
    if a < b { return a } else { return b }
}

fn main() {
    noop()
    if False {}
    print(clamp_zero(-5), clamp_zero(7), pick(9, 4))
}
```

Expected output:

```text
0 7 4
```

### 3.5 Type declarations: transitional `class` and RFC-0001 alignment

Because RFC-0002 lands before RFC-0001, existing `class` declarations briefly transition to brace blocks alongside `trait`:

```typhoon
trait Shape {
    fn area(self) -> float
    fn describe(self) -> str {
        return f"area={self.area():.2f}"
    }
}

class Circle(Shape) {
    r: float

    fn area(self) -> float {
        return 3.14159 * self.r * self.r
    }
}

fn main() {
    c = Circle(r=2.0)
    print(c.describe())
}
```

Expected output:

```text
area=12.57
```

Once RFC-0001 lands, `class` is replaced by `struct` + `impl` + `@derive(...)` using the same brace rules—supporting empty marker types (`{}`), compact single-line comma-separated fields, and multi-line newline-separated fields with no commas required:

```typhoon
trait Shape {
    fn area(self) -> float
}

struct Marker {}

@derive(Repr)
struct Point { x: float, y: float }

@derive(Repr)
struct Circle {
    center: Point
    r: float
}

impl Shape for Circle {
    fn area(self) -> float {
        return 3.14159 * self.r * self.r
    }
}

fn main() {
    m = Marker()
    c = Circle(center=Point(x=0.0, y=0.0), r=2.0)
    print(c, f"{c.area():.2f}", m is Marker())
}
```

Expected output (with RFC-0001):

```text
Circle(center=Point(x=0.0, y=0.0), r=2.0) 12.57 False
```

### 3.6 Where colons remain

Colons are removed only from block headers. They remain in four syntactic positions: type annotations (constants, parameters, locals, fields, and generic bounds), dict literals/comprehensions, string slices, and f-string format specifications:

```typhoon
RATE: float = 0.25                           # constant type annotation

fn format_entry<T: Repr>(tag: str, val: T, price: float) -> str {
    prefix: str = tag[0:3]                   # local type annotation + string slice
    meta: dict<str, int> = {"len": len(tag)} # dict literal `{k: v}`
    total = price * (1.0 + RATE)
    return f"{prefix}:{val} @{total:.2f} (len={meta['len']})"  # format spec `:.2f`
}

fn main() {
    print(format_entry("typhoon", 42, 4.0))
}
```

Expected output:

```text
typ:42 @5.00 (len=7)
```

## 4. Reference-level design

> This section specifies the **recommended** option for each design axis in §6–§7.

### 4.1 Lexical changes (`crates/lexer`)

1. **Removed layout tokens and retired keywords**: Delete `TokenKind::Indent` and `TokenKind::Dedent`. Under recommended §6.4–§6.5, `TokenKind::Elif` and `TokenKind::Pass` remain lexed as rejected reserved tokens (mirroring `TokenKind::Semi` and reserved M4 keywords) so the parser unconditionally emits targeted migration diagnostics with zero false positives. *(If §7 elects to free `elif`/`pass` as identifiers instead, they are removed from `TokenKind::keyword` and handled contextually per §4.5 #4.)*
2. **Simplified `Scanner` state**: Delete `indents`, `pending_indent`, `flush_indent`, `scan_indentation`, and `brackets`. Retain only cursor `pos` and `line_has_tokens: bool`.
3. **`Newline` emission invariant**:
   - Blank lines (whitespace only) and comment-only lines (`# ...`) emit **zero** tokens.
   - Any physical line that emits at least one non-layout token emits **at most one** `TokenKind::Newline` at `\n` or `\r\n` (and `Eof` ends the stream; a final `Newline` before `Eof` is optional since `expect_stmt_end` accepts both).
   - Consequence: between any two non-layout tokens on different lines—regardless of intervening blank lines or `#` comments—there is **at most one** `TokenKind::Newline` token in the stream.
4. **Whitespace**: Spaces (`' '`), horizontal tabs (`'\t'`), and lone carriage returns (`'\r'` not followed by `'\n'`) are skipped uniformly as inline whitespace everywhere, including at line start. Remove the `"tabs are not allowed in indentation"` diagnostic.
5. **Retained lexical behavior**: `TokenKind::Semi` and compound assignment tokens (`+=`, `-=`, `*=`, `/=`) continue to be lexed for parser diagnostics. F-string lexing (`RawFStringPart`) is unchanged; expression holes `{expr}` / `{expr:spec}` are sub-lexed and sub-parsed as expressions.

### 4.2 Parser delimiter state (`expr_delim_depth`), `Checkpoint`, and block grammar

1. **Unified `effective_pos()` and `expr_delim_depth: u32`**:
   - Add `expr_delim_depth: u32` to `Parser` (initialized to `0`), incremented on entering every `(...)` delimiter list (`parse_params`, `parse_call_args`, `parse_paren_or_tuple`, transitional `parse_trait_list`, and `@derive(...)` once RFC-0001 lands, allowing multi-line `@derive(\n Eq,\n Repr,\n)`), `[...]` (`parse_list`, index/slice), and **expression `{...}`** (`parse_dict_or_set`), and saved/reset to `0` on entering any statement or declaration block `{ ... }`.
   - Define a single helper `effective_pos(&self) -> usize`: returns `self.pos` when `expr_delim_depth == 0`, or the index of the first non-`Newline` token at or after `self.pos` (clamping at `Eof`) when `expr_delim_depth > 0`.
   - **Every** token accessor and mutation routes through `effective_pos()`: `kind()`, `span()`, `bump()` (advances `self.pos` to `effective_pos() + 1`, never skipping trailing `Newline`s after the consumed token so a `Newline` right after `)`/`]`/`}` remains intact once `expr_delim_depth` returns to `0`), `patch()` (patches `tokens[effective_pos()]`, preventing `>>` splitting from overwriting a `Newline`), `expected()` / `error_span()` (both read `tokens[effective_pos()]` so message and label agree), `at_line_start()` (true iff `effective_pos() == 0` or the raw token immediately preceding `effective_pos()` is `Newline` or `RBrace`), and `kind_at(n)` (walks `n` non-`Newline` tokens forward from `effective_pos()` when `expr_delim_depth > 0`, or raw `pos + n` when `0`).
   - **Complete `Checkpoint` and f-string sub-parser isolation**: `Checkpoint` saves `{ pos, patches, expr_delim_depth, diag_count, silence, depth_exceeded }`. Rewinding restores all six fields and truncates `self.diags` to `diag_count`. During speculative parsing (such as §4.4 #2), `parse_fragment` for f-string holes inherits `silence` / routes diagnostics through the parent's `diags` buffer so sub-parser errors increment `self.diags.len()` during the trial parse and are cleanly truncated on rewind without leaking duplicate diagnostics.
   - **Unclosed delimiter recovery**: Loops inside `(...)` and `[...]` treat an unexpected `TokenKind::RBrace` as a stop token (reporting `expected ')'`/`']', found '}'` without consuming `}`, then exiting and decrementing `expr_delim_depth`), bounding recovery to the enclosing block.
2. **Block header placement and `Block.span`**:
   - Every block header (`fn`, `if`, `else if`, `else`, `while`, `for`, `trait`, transitional `class`, and future `struct` / `impl`) requires its opening `{` on the **same logical line** as the end of the header (`expect_lbrace` does not silently skip `Newline` before `{`). Multi-line headers (`fn f(\n a: int,\n) -> int {`, `if a and\n b {`) work because `{` follows the header's final token.
   - `Block.span` spans from `{` through `}` inclusive (`sema` and both codegen backends do not inspect internal `Block.span` boundaries).
3. **Top-level, block, and transitional type/trait EBNF**:
   In the grammar below, `stmt` denotes a statement body excluding its terminating line break; in the implementation, `expect_stmt_end` (§4.3) consumes the separating `Newline` (or stops non-destructively at `}`/`Eof`), so each line break is consumed once.

   ```ebnf
   module        ::= NEWLINE* (item (NEWLINE+ item)* NEWLINE*)? EOF
   block         ::= '{' NEWLINE* (stmt (NEWLINE+ stmt)* NEWLINE*)? '}'

   class_decl    ::= 'class' IDENT generic_params? ('(' ident_list ')')? '{' class_body '}'
   ident_list    ::= IDENT (',' IDENT)* ','?
   class_body    ::= NEWLINE* (class_elem (NEWLINE+ class_elem)* NEWLINE*)?
   class_elem    ::= field_group | fn_decl
   field_group   ::= field_decl (',' NEWLINE* field_decl)* ','?
   field_decl    ::= IDENT ':' type_expr ('=' expr)?

   trait_decl    ::= 'trait' IDENT '{' trait_body '}'
   trait_body    ::= NEWLINE* (trait_method (NEWLINE+ trait_method)* NEWLINE*)?
   trait_method  ::= 'fn' IDENT generic_params? '(' param_list? ')' ('->' type_expr)? block?
   ```

   - `module` and `block` reject multiple declarations or statements on one line (`fn a() {} fn b() {}`, `if a { x = 1 } y = 2`, `if a { x = 1; y = 2 }`), while allowing empty `{}` and single-statement single-line blocks (`if x < 0 { return 0 }`).
   - Inside transitional `class_body`, `,` separates consecutive `field_decl`s (with optional trailing `,`), and is forbidden before or after `fn_decl` (`class P { x: int, fn f(self) {} }` is a syntax error; methods must start on a new line).

### 4.3 Semicolon-free statement termination, continuation, and unused-value guard

1. **`expect_stmt_end(after)`** (replacing `expect_newline` in `crates/parser/src/parser.rs`, called by every simple and compound statement and top-level item):
   - `Newline`: consume and return.
   - `RBrace` or `Eof`: succeed **without consuming** (leaving `}` to the enclosing block).
   - `Semi`: report `"semicolons are not used in typhoon"` (help: `"write each statement on its own line"`), consume `;`, eat optional `Newline`, and return.
   - Otherwise: report `expected end of line after <after>, found <token>` and synchronize to `Newline` (stopping before `RBrace`/`Eof` and skipping balanced `{ ... }`).
2. **Multi-line continuation rules** (**precedence**: trailing-token continuation rules take precedence over leading-token break rules, so `x =\n    -1` continues across the newline even though `-` starts the next line):

   | Context | Rule | Example / Effect |
   |---|---|---|
   | Inside `()`, `[]`, expr `{}` | Interior `Newline` skipped via `effective_pos()` (`expr_delim_depth > 0`) | Multi-line calls, dicts, sets, comprehensions |
   | Trailing infix / assign / header token | After consuming `+` `-` `*` `/` `//` `%` `**` `\|` `^` `&` `<<` `>>` `==` `!=` `<` `<=` `>` `>=` `in` `not in` `is` `is not` `and` `or`, `=`, `+=`/`-=`/`*=`/`/=`, `:`, `->`, `.`, or `in` in `for x in`, call `skip_newlines()` (`is not` and `not in` keep both keywords on one line) | `total = a +\n b`, `x =\n -1`, `x:\n int = 1`, `for x in\n xs {`, `fn f() ->\n int {`, `s.\n strip()` continue |
   | Leading `.` method chain | In `parse_postfix`, if `at(Newline)` and `kind_at(1) == Dot`, consume `Newline` and parse `.attr` (`.5` lexes as error `Float`, never `Dot`, so `.` never starts a valid statement) | `s\n .strip()\n .lower()` continues (including across blank/comment lines) |
   | Leading `+`, `-`, `~`, `not`, `(`, `[`, `{` | Never cross `Newline` unless preceded by a trailing continuation token; always start a new statement. Likewise `a<b>\n(c)` does not cross `Newline` for generic call speculation (`docs/DESIGN.md` §3.9) and parses via trailing `>` as comparison chain `a < b > (c)` | `x = f\n(u, v) = pair` parses as two statements |
   | `return` and bare tuples | `return` followed by `Newline`, `RBrace`, or `Eof` always parses as `Return(None)`; `parse_expr_or_bare_tuple` stops before `Newline`, `RBrace`, `Eof`, or `Eq` (so a trailing `,` in `x = 1,\n` ends a 1-tuple rather than continuing) | `return\n42` is empty return + statement `42`; `if c { return a, b }` works |
   | `}` followed by `else` | In `parse_if`, after closing `}`, save `Checkpoint`, skip optional `Newline`, and check `Else`; if present, consume `Else` (and if immediately followed on the same line by `If`, parse an `ElifBranch`; else parse the `else` body); otherwise rewind to preserve `Newline` for `expect_stmt_end` | Both `} else {` and `}\nelse {` (and `else if`) work |
   | Statement-start `{` | Parsed as a dict/set expression (or diagnosed as a forbidden standalone block per §4.5 #2), never a lexical block statement | Prevents `{}` / `{1, 2}` ambiguity and matches function-level scope (`docs/DESIGN.md` §3.4) |

3. **Safety guard—expression statements must be calls (`crates/sema/src/check.rs`)**:
   Removing significant indentation removes the `unexpected indentation` error that previously caught broken multi-line continuations such as `total = a\n    - b`. To prevent silent semantic misparses, `sema` enforces that any `StmtKind::Expr(expr)` whose value is discarded must be a call expression (`ExprKind::Call`—covering both function calls `f(...)` and method calls `obj.m(...)`—plus `ExprKind::AssocCall` for explicitly instantiated associated calls such as `Registry<int>.reset()` once RFC-0001 lands) or `ExprKind::Error`. Any other expression statement—including `-b`, `(y)`, `[0]`, `42` after `return\n42`, or a bare `{1, 2}` literal—is rejected at compile time with `"value is not used"` and help `"to continue a multi-line expression, put the operator at the end of the previous line or wrap the expression in parentheses"`.

### 4.4 Control-flow headers: LL(1) disambiguation, permanent invariant, and recovery

1. **LL(1) proof and permanent grammar invariant**:
   Typhoon constructs user types via parenthesized keyword calls (`Point(x=1.0, y=2.0)`), never struct-brace literals. In `crates/parser/src/exprs.rs`, `TokenKind::LBrace` appears **only** in prefix primary position (`parse_primary` → `parse_dict_or_set`) and never in `parse_postfix` or any infix loop. Once an expression finishes (including a dict/set literal or comprehension whose closing `}` was consumed), an immediately following `{` cannot continue any expression production; `parse_expr()` returns with zero backtracking and `parse_body()` consumes `{ ... }`.
   - **Permanent invariant**: Unparenthesized control-flow headers remain `LL(1)` for as long as (a) `{` never appears in expression postfix/infix position (no `Type { field: val }` struct literals and no trailing-lambda `f(x) { ... }` calls), and (b) no brace-bodied expression construct (block expressions, `match` expressions, brace-bodied closures) is permitted unparenthesized in a control-flow header. Future RFCs that introduce any such construct must either preserve this invariant or require parentheses in header position (§4.8, §5).
2. **Targeted recovery when a header starts directly with `{`**:
   If the first token after `if`, `while`, `else if`, or `for <ident> in` is `{`, it may be either a valid leading dict/set expression (`if {"a": 1}["a"] == 1 { ... }`, `for k in {"a": 1} { ... }`) or a forgotten condition/iterable (`if { x = 1 }`, `for x in { print(x) }`). Only in this narrow case, the parser takes a `Checkpoint` (§4.2 #1), runs `parse_expr()` (with `silence == 0` so both parser and f-string sub-parser diagnostics increment `self.diags.len()`), and commits if `self.diags.len() == cp.diag_count` **and** the next token is `{` (or `:`, preserving the colon-migration diagnostic). Otherwise it rewinds `cp` (truncating trial diagnostics), emits `missing condition before '{'` (or `missing iterable before '{'`), synthesizes `ExprKind::Error`, and lets `parse_body()` parse `{ ... }` as the block body.

### 4.5 Error recovery and migration diagnostics

1. **Block-header `{` diagnostics (`expect_lbrace`)**:
   - **Colon `:` header**: Emit `expected '{' after <after>, found ':'` with help `"typhoon uses brace blocks '{ ... }', not ':' and indentation"` and consume `:`; for top-level declarations synchronize via `sync_to_item()`, while for nested control-flow headers eat the trailing `Newline` and yield an empty `Block` so enclosing braces stay balanced.
   - **Newline before `{` (Allman style)**: If `at(Newline)` and `kind_at(1) == LBrace`, emit `"opening `{` must be on the same line as the header"` (help: `"move `{` to the end of the previous line"`), consume `Newline`, and parse `{ ... }` as the block body so subsequent code does not cascade. Inside a `trait` body, `parse_trait_method` applies the same check when a method signature is followed by `Newline` and `{`, emitting the same diagnostic and recovering `{ ... }` as that method's default body rather than treating it as a required signature followed by a stray `{`.
   - **Missing `{`**: Otherwise emit `expected '{' after <after>, found <token>` and synchronize cleanly (`sync_to_item()` at top level; eat to `Newline` and return an empty `Block` when nested).
2. **Statement-start `{` recovery (standalone block)**: When `parse_stmt` starts on `{`, it takes a `Checkpoint` and tries parsing an expression starting with `{`; if trial parsing produces diagnostics (e.g., `{ x = 1 }`), it rewinds, emits `"standalone blocks are not supported"` (help: `"remove the surrounding `{` and `}`"`), and skips the balanced `{ ... }` region via `skip_block()`. Valid non-call dict/set expressions at statement start (e.g., `{1, 2}`) parse normally and are caught by §4.3 #3 (`"value is not used"`).
3. **Brace-depth synchronization**: `skip_block` and `sync_to_item` track `{` / `}` depth instead of `Indent` / `Dedent`. `sync_to_item` stops at depth `<= 0` and `at_line_start()` on `fn`, `class`, `struct`, `impl`, `trait`, `IDENT ':'`, and `@` *(once RFC-0001 introduces `@derive`)*.
4. **Retired-keyword diagnostics**: Under recommended §6.4–§6.5, `TokenKind::Elif` emits `unknown keyword 'elif'` (help: `"use 'else if' instead"`) and `TokenKind::Pass` emits `unknown keyword 'pass'` (help: `"use an empty block '{}' instead"`) wherever they appear, with zero false positives. *(If §7 selects freeing them as identifiers instead, `Ident("elif")` triggers only immediately after an `if` closing `}` on the same or next line when followed by a condition expression + `{`/`:`—never on `elif(x)`, `elif.x`, `elif[0]`, or `elif = 1`—and `Ident("pass")` triggers only when standing alone followed by `Newline`/`RBrace`/`Eof` or alone inside a type/trait body.)*
5. **Generic parameter recovery**: In `crates/parser/src/types.rs`, replace `TokenKind::Colon` with `TokenKind::LBrace` as a header recovery stop token inside `<...>`.

### 4.6 Toolchain, Playground, and corpus migration impact

- **Compiler crates**: Under B1a/B1b, remove `StmtKind::Pass` from `crates/ast/src/nodes.rs`, `crates/ast/src/dump.rs:265`, and `crates/sema/src/check.rs:612`. Add the §4.3 #3 non-call expression-statement check in `crates/sema/src/check.rs` and update the two `sema` diagnostic strings mentioning `fn main() {}`. `codegen`, `codegen-wasm`, `driver`, `runtime`, and `cli` production logic have zero dependency on indentation tokens.
- **Playground (`web/main.js`)**: Remove `CDN.python` (`mkPython` indents on trailing `:`, aligns `{}` as dict literals, and auto-dedents after `return`/`break`/`continue`; `clike` misparses `#` comments as preprocessor directives and expects `;`). Replace it with an inline ~65-line `language.StreamLanguage.define(...)` mode using the existing `@codemirror/language` import, supporting `#` line comments, `f"..."` strings, `@derive` attributes, keywords/builtins, 4-space brace indentation, `commentTokens: { line: "#" }`, and `indentOnInput: /^\s*[})\]]$/`. Verify with `web/build.sh`.
- **Corpus, inline tests, and snapshots**: Convert all `.ty` fixtures, examples, and benchmarks with a deterministic state-machine script tracking string/comment spans, delimiter depth, and indentation stack (rewriting header `:` to ` {` while preserving trailing `#` comments, emitting `}` on dedent, folding `elif`/`else` into `} else if ... {` / `} else {`, and removing placeholder `pass` lines). Migrate inline Typhoon snippets and doc-tests across workspace crates (~98 Rust source/test files), rewrite `crates/lexer/tests/layout.rs`, refresh snapshots, update `tests/fail/unsupported_try.ty`, and add `tests/fail` tests for rejected `:` headers, unclosed `{`, Allman newline `{`, standalone `{ ... }`, and unused non-call expression statements (`a\n- b`, `f\n(y)`, `return\n42`, `{1, 2}`). Validate via the native + wasmtime golden suite and Go benchmark suite.

### 4.7 Superseded decisions in `docs/DESIGN.md` and `README.md`

This RFC supersedes three prior decisions in `docs/DESIGN.md`: (1) §1.1/§1.3's positioning of Typhoon as using pure Python indentation syntax, (2) §3.1's choice of colon-and-indentation blocks, lexer-level tab rejection, and lexer-level bracket newline suppression, and (3) §3.4's rationale attributing the no-shadowing rule to indentation readability (the no-shadowing rule itself remains unchanged under function-level scoping).

Upon acceptance, the following documents and sections must be updated synchronously:

- **`docs/DESIGN.md` §1.1, §1.2, §1.3**: Update the one-sentence positioning, feature summary, and comparison table from Python indentation blocks to uniform `{}` brace blocks with Python-style semicolon-free expressions.
- **`docs/DESIGN.md` §3.1**: Replace significant indentation, `:` headers, lexer tab rejection, and lexical bracket continuation with `{}` blocks, semicolon-free termination, §4.3 continuation + unused-value rules, and `\t` whitespace.
- **`docs/DESIGN.md` §3.2–§3.11**: Update all code snippets and prose across functions (§3.2), `fn main() {}` entry (§3.3), local no-shadowing rationale (§3.4), control flow (§3.5), `if xs {}` example (§3.6), literals (§3.7), transitional `class` braces (§3.8), generics (§3.9), M3 examples/planned syntax (§3.10), and traits/`traits_design_example.ty` (§3.11).
- **`docs/DESIGN.md` §6.1, §6.3, §7.1**: Remove `INDENT`/`DEDENT` from the crate table, parser rationale (updating recovery from `DEDENT` to `{}` depth), pipeline diagram (`tokens + NEWLINE, spans`), and golden test example.
- **`README.md` & `web/`**: Update the tagline, opening `fib` snippet, repository layout description for `crates/lexer`, `web/index.html`, and `web/main.js` fallback source.

### 4.8 Interactions with future RFCs

- **RFC-0001 (`struct` / `impl` / `trait`, landing right after RFC-0002)**: Transitional `class` (§4.2) shares the same block and field-separator rules, then transitions to the exact RFC-0001 EBNF below (sharing `module`, `block`, `ident_list`, `field_decl`, and `trait_decl` verbatim with §4.2):

  ```ebnf
  module        ::= NEWLINE* (item (NEWLINE+ item)* NEWLINE*)? EOF
  derive_attr   ::= '@' 'derive' '(' ident_list ')' NEWLINE
  struct_decl   ::= derive_attr? 'struct' IDENT generic_params? '{' struct_body '}'
  struct_body   ::= NEWLINE* (field_decl (field_sep field_decl)* ','? NEWLINE*)?
  field_sep     ::= ',' NEWLINE* | NEWLINE+

  impl_decl     ::= 'impl' generic_params? (IDENT 'for')? impl_target '{' impl_body '}'
  impl_target   ::= IDENT ('<' type_arg_list '>')?
  impl_body     ::= NEWLINE* (fn_decl (NEWLINE+ fn_decl)* NEWLINE*)?
  ```

  Empty marker declarations (`struct Label {}`, `impl Printable for Label {}`, `trait Marker {}`) require no `pass`. Inside `trait`, a `trait_method` followed on the same line by `{` is a default implementation (`has_body = true`); followed by `Newline` or `}` it is a required signature (`has_body = false`). `struct Name:` and `impl Name:` reuse RFC-0002's `expect_lbrace` diagnostic. *(If §7 Q2 or Q3 retains `elif` or `pass`, RFC-0001's empty-body prose and grammar will be updated synchronously.)*
- **RFC-0003 (Explicit variable bindings: `let` / `let mut`)**: Local declarations use `let` / `let mut` statements terminated by `expect_stmt_end` (newline, `}`, or `Eof`), fitting directly into RFC-0002's semicolon-free block grammar without changing block-header parsing.
- **RFC-0004 (Error handling)**: Whether Typhoon chooses `try { ... } except E as e { ... } finally { ... }` or `Result<T, E>` + `?`, brace blocks support multi-clause chaining (`} except ... {`, `} finally {`) via the same optional-newline lookahead after `}` as `else`.
- **RFC-0005 (Modules & `import`) and future `match` / closures / block expressions**: `import` / `from ... import ...` remain newline-terminated top-level statements. *(Update: Accepted `RFC-0005`, [#60](https://github.com/Kilerd/typhoon/pull/60), keeps only newline-terminated `import` declarations; `from ... import ...` is rejected with a migration diagnostic, `RFC-0005` §4.1 #3.)* Any future RFC adding `match`, closures, struct literals, or block expressions must respect the §4.4 #1 permanent `LL(1)` invariant—either disallowing `{` in expression postfix/infix position and brace-bodied expressions in headers, or explicitly requiring parentheses around them in control-flow headers.

## 5. Drawbacks

1. **Less immediately Python-looking at first glance**: Readers expecting Python's visual silhouette encounter `{}` blocks immediately, shifting Typhoon's feel closer to Swift/Kotlin/Go with Python expressions.
2. **Added visual punctuation on nested blocks**: Closing `}` lines increase vertical length and brace noise compared to indentation-only blocks.
3. **Continuation asymmetry and restricted expression statements**: Method chains allow leading `.` (`s\n.strip()`), whereas binary operators must sit at line end (`a +\nb`). Preventing silent misparses (`total = a\n    - b`, `x = f\n(y)`) requires forbidding non-call expression statements (§4.3 #3), so bare string literals cannot serve as docstrings and standalone side-effect-free expressions are compile errors.
4. **Permanent grammar constraint on future syntax**: Keeping unparenthesized control-flow headers `LL(1)` (§4.4 #1) precludes unparenthesized Rust-style struct literals (`Point { x: 1.0 }`), Kotlin-style trailing lambdas (`f(x) { ... }`), or bare block expressions inside `if`/`while`/`for` headers unless parentheses are required there.
5. **No standalone `{ ... }` blocks and unchanged function scoping**: Developers arriving from Rust, Go, or C may expect `{ ... }` to create a lexical block scope; under `docs/DESIGN.md` §3.4 (unchanged here), locals remain function-scoped without shadowing and bare `{ ... }` statements are disallowed.
6. **One-time migration and editor-mode cost**: Migrating the `.ty` corpus, ~98 Rust files with inline fixtures, snapshots, documentation, and replacing CodeMirror's Python mode with a custom `StreamLanguage` mode is substantial upfront churn.

## 6. Alternatives

### 6.1 Line breaks and expression `{}` handling

- **Option A (Recommended): Parser-driven `expr_delim_depth` with single `Newline` tokens (§4.2–§4.3)**. *Strengths*: Cleanly separates expression `{}` from block `{}` via grammar context, handles multi-line comprehensions uniformly, supports `s\n.strip()` and `}\nelse {`, and bounds unclosed `(`/`[` recovery at `}`. *Trade-offs*: Parser token accessors route through `effective_pos()` and `Checkpoint` tracks `expr_delim_depth`.
- **Option B: Lexer-level automatic semicolon insertion (Go style)**. Insert synthetic `;` at line endings after statement-ending tokens (`Ident`, literals, `)`, `]`, `}`, `return`, `break`, `continue`). *Strengths*: Keeps the parser newline-agnostic once lexed and follows a compact, proven rule table. *Trade-offs*: Rejects `}\nelse {` (`}` inserts `;`), rejects leading-`.` chains (`s\n.strip()`), forces trailing commas on multi-line dict/set/list/argument literals, and makes multi-line comprehensions awkward because the element expression before `for` triggers semicolon insertion.
- **Option C (Hybrid): Lexer retains `()`/`[]` bracket counting; parser handles expression `{}` only**. *Strengths*: Minimal change to existing `()`/`[]` lexing while still using grammar context for `{}`. *Trade-offs*: Retains the §2 #3 coupled-recovery bug (an unclosed `(` still swallows newlines across subsequent functions before the parser sees `}`) and splits delimiter state across lexer and parser.
- **Option D: Mandatory semicolons `;` (C/Rust/Java style)**. *Strengths*: Makes newlines pure whitespace everywhere, eliminating every continuation corner case. *Trade-offs*: Directly gives up Typhoon's semicolon-free Python-like readability.

### 6.2 Control-flow header `{}` disambiguation

- **Option A (Recommended): Natural `LL(1)` unparenthesized headers + leading-`{` error recovery (§4.4)**. *Strengths*: Allows idiomatic `if x in {1, 2} { ... }` and `for k in {"a": 1} { ... }` with zero parentheses and zero backtracking on normal headers. *Trade-offs*: Requires a small speculative check when a header begins directly with `{` and commits Typhoon to the §4.4 #1 permanent grammar invariant.
- **Option B: Forbid bare `{}` literals in control-flow headers (requiring `if x in ({1, 2}) {`)**. *Strengths*: Eliminates the leading-`{` recovery edge case and avoids coupling future expression syntax to control-flow headers. *Trade-offs*: Penalizes high-frequency membership tests and dict iterations (`if x in {1, 2} {`) to guard against struct-brace literals that Typhoon does not have.

### 6.3 Opening brace placement

- **Option A (Recommended): Opening `{` must appear on the same logical line as the end of the header (Go style)**. *Strengths*: Unambiguously distinguishes required vs. default methods inside `trait` (`fn area(self) -> float\n` vs. `fn describe(self) -> str {`), pins missing-`{` errors to the end of the header line, and enforces one consistent brace layout (with a dedicated Allman recovery diagnostic in §4.5 #1). *Trade-offs*: Disallows Allman-style formatting (`if cond\n{ ... }`), unlike Rust, C#, Swift, and Kotlin.
- **Option B: Allow an optional `Newline` before `{` on block headers (Allman style)**. *Strengths*: Accommodates developers who prefer opening braces on a new line. *Trade-offs*: Relaxes `trait` default-method bodies to start on a subsequent line (weakening the same-line visual convention) and pushes missing-`{` diagnostics onto the first token of the following statement.

### 6.4 `elif` vs. `else if`

- **Option A1a (Recommended): Replace `elif` with `else if`, keeping `elif` as a rejected reserved keyword**. *Strengths*: Matches brace-language muscle memory (Rust, Go, Swift, Kotlin), leaves `sema` unchanged (`ElifBranch` stays intact), and gives zero false positives with trivial parser logic. *Trade-offs*: Differs from Python's `elif` and reserves `elif` from identifier use.
- **Option A1b: Replace `elif` with `else if` and free `elif` as an identifier** (contextual diagnostic only after an `if` closing `}` followed by a condition expression + `{`/`:`). *Strengths*: Frees `elif` as a variable/field name. *Trade-offs*: Adds contextual lookahead heuristics for an identifier name rarely used in practice.
- **Option A2: Retain `elif` (`} elif cond {`)**. *Strengths*: Familiar to Python developers and slightly shorter. *Trade-offs*: Clashes with brace-block muscle memory where authors instinctively type `} else if`.
- **Option A3: Accept both `elif` and `else if`**. *Strengths*: Zero transition friction. *Trade-offs*: Splits style across codebases, docs, and future formatters with two spellings for one construct.

### 6.5 Empty blocks `{}` vs. `pass`

- **Option B1a (Recommended): Empty `{}` replaces `pass`, keeping `pass` as a rejected reserved keyword**. *Strengths*: `pass` only existed because indentation blocks cannot be empty; `{}` is shorter and universal, and keeping `pass` rejected gives zero false positives with minimal parser complexity. *Trade-offs*: Prevents using `pass` as an ordinary variable or field name (`pass = True`).
- **Option B1b: Empty `{}` replaces `pass` and frees `pass` as an identifier** (diagnosing only standalone `pass` statements/body items). *Strengths*: Allows `pass` as a variable or field name (`pass = 1`, `pass: str`) while still catching Python-style placeholder `pass`. *Trade-offs*: Slightly more parser special-casing and asymmetric with `elif` unless A1b is also chosen.
- **Option B2: Allow `{}` while retaining `pass` as a no-op statement**. *Strengths*: Lets Python users keep writing `pass` as an explicit "intentionally empty" marker. *Trade-offs*: Retains a redundant keyword and `StmtKind::Pass` AST variant for something `{}` already expresses.

### 6.6 Single-line blocks, field separators, and semicolons (orthogonal)

- **6.6a Single-line blocks**: *Recommended*: Allow single-statement single-line blocks (`if x < 0 { return 0 }`) while keeping multi-statement lines forbidden. *Alternative*: Require multi-line blocks for every construct (uniform vertical layout, at the cost of verbose one-line guards).
- **6.6b Type field separators**: *Recommended*: Allow either newline or `,` (with optional trailing comma), enabling both comma-free multi-line field lists and compact single-line `struct Point { x: float, y: float }`. *Alternative*: Require `,` between fields like Rust (one uniform separator, at the cost of comma noise on vertical field declarations).
- **6.6c Semicolons `;`**: *Recommended*: Keep `;` forbidden everywhere (preserves Typhoon's semicolon-free style). *Alternative*: Allow `;` to separate multiple statements on one line (convenient for compact one-liners, at the cost of reintroducing semicolon style debates).

### 6.7 Standalone block statements and `\t` whitespace (orthogonal)

- **6.7a Standalone `{ ... }` block statements**: *Recommended*: Forbid standalone `{ ... }` block statements (eliminates statement-start ambiguity with `{}` / `{1, 2}` literals and accurately reflects function-level scoping in `docs/DESIGN.md` §3.4). *Alternative*: Allow standalone `{ ... }` blocks (familiar to C/Rust/Go users, but collides with dict/set expressions at statement start and is misleading unless a separate RFC changes Typhoon to lexical block scoping).
- **6.7b Horizontal tab `\t` whitespace**: *Recommended*: Accept `\t` as ordinary whitespace everywhere (simplifies the lexer and avoids paste failures once indentation is non-semantic; style belongs in a formatter). *Alternative*: Keep rejecting `\t` in the lexer (enforces 4-space consistency before a formatter exists, at the cost of lex-time friction on pasted code).

## 7. Unresolved questions

All companion syntax questions below were resolved on 2026-12-11 (see §8):

1. **Opening brace placement (§6.3)**: Option A (same line as header end, Recommended) vs. Option B (allow Allman newline before `{`)?
2. **`elif` vs. `else if` (§6.4)**: Option A1a (`else if`, keep `elif` rejected, Recommended) vs. Option A1b (`else if`, free `elif` as identifier) vs. Option A2 (retain `elif`) vs. Option A3 (accept both)?
3. **Empty `{}` vs. `pass` (§6.5)**: Option B1a (`{}` replaces `pass`, keep `pass` rejected, Recommended) vs. Option B1b (`{}` replaces `pass`, free `pass` as identifier) vs. Option B2 (keep `pass` alongside `{}`)?
4. **Block formatting, field separators, and semicolons (§6.6)**:
   - **4a. Single-line blocks**: allow single-statement single-line blocks (Recommended) vs. require multi-line blocks?
   - **4b. Type field separators**: allow newline or `,` with optional trailing comma (Recommended) vs. require `,` between fields?
   - **4c. Semicolons `;`**: keep `;` forbidden (Recommended) vs. allow `;` between statements on one line?
5. **Standalone blocks and `\t` whitespace (§6.7)**:
   - **5a. Standalone `{ ... }` block statements**: forbid (Recommended) vs. allow?
   - **5b. Horizontal tabs `\t`**: accept as ordinary whitespace (Recommended) vs. keep rejecting `\t` in the lexer?

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-11 |
| **Status** | Accepted |
| **Outcome** | Accepted with all five recommended options: (1) opening `{` on the same logical line as the header end (§6.3 Option A); (2) `else if` replacing `elif`, with `elif` kept as a rejected reserved keyword (§6.4 Option A1a); (3) empty `{}` replacing `pass`, with `pass` kept as a rejected reserved keyword (§6.5 Option B1a); (4) single-statement single-line blocks allowed, type fields separated by newline or `,` with optional trailing comma, and `;` forbidden (§6.6a–c); (5) standalone `{ ... }` block statements forbidden and `\t` accepted as ordinary whitespace (§6.7a–b). |
| **Decision rationale** | The project maintainer confirmed uniform brace-delimited blocks across `struct`, `impl`, `trait`, `fn`, `if`, `for`, and `while`—dropping block-header colons and significant indentation while keeping colons for type annotations, dicts, slices, and f-string format specs and retaining semicolon-free Python-style expressions—and approved all five recommended companion syntax choices specified in §4 and §6. |
