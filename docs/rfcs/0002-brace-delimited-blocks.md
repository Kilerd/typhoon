# RFC-0002: Brace-Delimited Blocks

- **RFC Number**: 0002
- **Title**: Brace-Delimited Blocks
- **Status**: Draft
- **Start Date**: 2026-12-11
- **Implementation Order**: Lands before RFC-0001 (`struct` replaces `class`)
- **Tracking**: TBD

## 1. Summary

This RFC replaces Typhoon's colon-and-indentation block syntax with uniform brace-delimited `{ ... }` blocks across the entire language while retaining Typhoon's Python-like semicolon-free expression and statement ergonomics:

1. **Uniform `{ ... }` blocks**: Every block-bearing construct—`fn`, `if` / `else if` / `else`, `while`, `for`, `trait`, transitional `class`, and future `struct` / `impl`—opens with `{` and closes with `}`, removing block-header `:` and significant indentation (`INDENT`/`DEDENT`).
2. **Preserve Pythonic ergonomics**: Statements remain newline-terminated with **no semicolons**; `if` / `while` / `for` headers require no outer parentheses; colons stay wherever they carry non-block meaning (type annotations `x: float`, generic bounds `T: Shape`, dict literals/comprehensions `{"a": 1}`, string slices `s[a:b]`, and f-string format specs `f"{x:.2f}"`); f-strings, comprehensions, local type inference, and `#` line comments remain unchanged.
3. **Clean parser-driven newline handling**: The lexer drops its indentation stack and bracket counter, emitting at most one `Newline` per non-blank physical line; the parser ignores newlines inside `()`, `[]`, and expression `{}` via a delimiter depth counter (`expr_delim_depth`), continues expressions across trailing infix/`=`/`->`/`.` tokens and leading `.` method chains, and parses control-flow headers containing `{}` set/dict literals in `LL(1)` without extra parentheses.
4. **Companion syntax cleanups (recommended, see §6–§7)**: Replace `elif` with `else if`, replace `pass` with empty `{}` blocks, allow single-statement single-line blocks and newline-or-`,` field separators while keeping `;` forbidden, forbid standalone `{ ... }` block statements, and accept `\t` as ordinary whitespace.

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

Newlines are ignored anywhere inside `(...)`, `[...]`, and expression `{...}` (including multi-line comprehensions), after trailing binary/comparison/boolean operators, `=`, `->`, or `.`, and before a leading `.` method call. Newlines **do** terminate statements after `return` and before leading `(`, `[`, `+`, `-`, `~`, or `not`:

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

In a non-unit function (`-> int`), writing `return` followed by a newline and an expression on the next line parses `return` as an empty return (`None`), producing a type error rather than silently returning the next line.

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

Once RFC-0001 lands, `class` is replaced by `struct` + `impl` + `@derive(...)` using the exact same brace rules—supporting empty marker types (`{}`), compact single-line comma-separated fields, and multi-line newline-separated fields with no commas required:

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

> This section specifies the **recommended** option for each design choice in §6: parser-driven `expr_delim_depth`, natural `LL(1)` control-flow headers, `else if` replacing `elif`, `{}` replacing `pass`, single-statement single-line blocks with newline-or-`,` field separators and no `;`, no standalone `{ ... }` block statements, and `\t` accepted as ordinary whitespace.

### 4.1 Lexical changes (`crates/lexer`)

1. **Removed tokens**: Delete `TokenKind::Indent` and `TokenKind::Dedent`. Under recommended §6.3–§6.4, also remove `TokenKind::Elif` and `TokenKind::Pass` from `TokenKind::keyword` (so `elif` and `pass` lex as `Ident` and are diagnosed contextually by the parser when misused, freeing `pass` as an ordinary identifier).
2. **Simplified `Scanner` state**: Delete `indents`, `pending_indent`, `flush_indent`, `scan_indentation`, and `brackets`. Retain only cursor `pos` and `line_has_tokens: bool`.
3. **`Newline` emission invariant**:
   - Blank lines (whitespace only) and comment-only lines (`# ...`) emit **zero** tokens.
   - Any physical line that emits at least one non-layout token emits **at most one** `TokenKind::Newline` at `\n` or `\r\n` (and one final `Newline` before `Eof` if `line_has_tokens` is true, or `Eof` directly—either satisfies `expect_stmt_end`).
   - Consequence: between any two non-layout tokens on different lines—regardless of intervening blank lines or `#` comments—there is **at most one** `TokenKind::Newline` token in the stream.
4. **Whitespace**: Spaces (`' '`), horizontal tabs (`'\t'`), and lone carriage returns (`'\r'` not followed by `'\n'`) are skipped uniformly as inline whitespace everywhere, including at the start of a line. Remove the `"tabs are not allowed in indentation"` diagnostic.
5. **Retained lexical behavior**: `TokenKind::Semi` continues to be lexed so the parser emits a targeted diagnostic. F-string lexing (`RawFStringPart`) is unchanged; expression holes `{expr}` / `{expr:spec}` are sub-lexed and sub-parsed as expressions.

### 4.2 Parser delimiter state (`expr_delim_depth`) and block grammar

1. **`expr_delim_depth: u32` in `Parser` and `Checkpoint`**:
   - Add `expr_delim_depth: u32` to `Parser` (initialized to `0`) and save/restore it inside `Checkpoint` so speculative generic-argument parsing (`<...>`) and `else` lookahead rewind cleanly.
   - Increment `expr_delim_depth` upon entering expression-level delimiters: `(...)` (`parse_params`, `parse_call_args`, `parse_paren_or_tuple`, transitional `parse_trait_list`), `[...]` (`parse_list`, index/slice), and **expression `{...}`** (`parse_dict_or_set`). Restore on exit.
   - Save and reset `expr_delim_depth = 0` upon entering any statement/declaration block `{ ... }` (`parse_block`, type/trait/impl bodies), restoring on exit.
   - While `expr_delim_depth > 0`, token accessors (`kind`, `kind_at`, `span`, `bump`) skip leading `TokenKind::Newline` tokens before inspecting or consuming the target token, and `bump` never skips trailing `Newline`s after it—so once a closing `)`, `]`, or `}` decrements `expr_delim_depth` back to `0`, the immediately following `Newline` remains intact to terminate the enclosing statement. Multi-line calls, lists, tuples, dicts, sets, and multi-line comprehensions (`{\n elem\n for x in xs\n if cond\n}`) therefore require no per-site newline-skipping code.
   - **Unclosed delimiter recovery**: Loops inside `(...)` and `[...]` treat an unexpected `TokenKind::RBrace` as a stop token (emitting `expected ')'` / `expected ']'` without consuming `}`, then exiting the delimiter and decrementing `expr_delim_depth`). An unclosed `f(1\n}` thus terminates at `}` instead of swallowing newlines across subsequent functions.
2. **Block header placement and `Block.span`**:
   - Every block header (`fn`, `if`, `else if`, `else`, `while`, `for`, `trait`, transitional `class`, and future `struct` / `impl`) requires its opening `{` on the **same logical line** as the end of the header (`expect_lbrace` does not skip `Newline` before `{`). Multi-line headers such as `fn f(\n a: int,\n) -> int {` or `if a and\n b {` are valid because `{` immediately follows the final token of the header.
   - `Block.span` spans from `{` through `}` inclusive (`sema` and both codegen backends do not depend on the internal span boundaries of `Block`).
3. **Block and top-level structure**:
   - A block body accepts zero or more statements: `block ::= '{' NEWLINE* (stmt (NEWLINE+ stmt)* NEWLINE*)? '}'`, where every statement (both simple and compound `if`/`while`/`for`) ends via `expect_stmt_end`. This permits empty `{}` and single-statement single-line blocks (`if x < 0 { return 0 }`) while rejecting two statements on the same line (`if a { x = 1 } y = 2` or `if a { x = 1; y = 2 }`).
   - Top-level declarations (`fn`, `trait`, transitional `class`, `struct`, `impl`, constants) likewise end at `Newline` or `Eof`, rejecting multiple top-level items jammed onto one line (`fn a() {} fn b() {}`).

### 4.3 Semicolon-free statement termination and multi-line continuation

`expect_stmt_end(after)` (replacing `expect_newline` in `crates/parser/src/parser.rs`):

- If current token is `Newline`: consume it and return.
- If current token is `RBrace` or `Eof`: succeed **without consuming** (leaving `}` to the enclosing block).
- If current token is `Semi`: report `"semicolons are not used in typhoon"` (help: `"write each statement on its own line"`), consume `;`, consume an optional `Newline`, and return.
- Otherwise: report `expected end of line after <after>, found <token>` and synchronize to the end of the statement (`Newline`, stopping before `RBrace`/`Eof`, skipping any balanced `{ ... }`).

The complete newline-continuation rule set is:

| Context | Rule | Example / Effect |
|---|---|---|
| Inside `()`, `[]`, expr `{}` | All interior `Newline` skipped (`expr_delim_depth > 0`) | Multi-line calls, dicts, sets, comprehensions |
| Trailing infix operator | After consuming `+` `-` `*` `/` `//` `%` `**` `\|` `^` `&` `<<` `>>` `==` `!=` `<` `<=` `>` `>=` `in` `not in` `is` `is not` `and` `or`, call `skip_newlines()` (`is not` / `not in` keep both keywords on one line) | `total = a +\n    b` continues |
| Trailing `=`, `->`, `.` | After consuming `=`, `->`, or `.`, call `skip_newlines()` | `x =\n    1`, `fn f() ->\n    int {`, `s.\n    strip()` continue |
| Leading `.` method chain | In `parse_postfix`, if `at(Newline)` and `kind_at(1) == Dot`, consume `Newline` and parse `.attr` (safe because `.5` lexes as error `Float`, never `Dot`, so `.` never starts a valid statement) | `s\n    .strip()\n    .lower()` continues (including across comment/blank lines) |
| Leading `+`, `-`, `~`, `not`, `(`, `[`, `{` | Never cross `Newline`; always begin a new statement | `x = a\n-b` and `x = f\n(u, v) = pair` are two statements |
| `return` and bare tuples | `return` followed by `Newline`, `RBrace`, or `Eof` always parses as `Return(None)`; `parse_expr_or_bare_tuple` stops before `Newline`, `RBrace`, `Eof`, or `Eq` | `return\n42` is empty return + statement `42`; `if c { return a, b }` works |
| `}` followed by `else` | In `parse_if`, after closing `}`, save `Checkpoint`, skip optional `Newline`, and check `Else`; if present, consume `Else` (and if immediately followed on the same line by `If`, parse an `ElifBranch`; else parse the `else` body); otherwise rewind to preserve `Newline` for `expect_stmt_end` | Both `} else {` and `}\nelse {` (and `else if`) work |
| Statement-start `{` | Parsed as a dict/set expression, never a standalone block statement | Prevents `{}` / `{1, 2}` ambiguity and avoids implying nonexistent block scope (`docs/DESIGN.md` §3.4) |

### 4.4 Control-flow headers: LL(1) disambiguation of `{}` and error recovery

1. **LL(1) proof for valid code**:
   Typhoon constructs user types exclusively via keyword-argument calls (`Point(x=1.0, y=2.0)`), never struct-brace literals (`Point { x: 1.0 }`). In expression parsing (`crates/parser/src/exprs.rs`), `TokenKind::LBrace` is accepted **only** in prefix primary position (`parse_primary` → `parse_dict_or_set`) and never in `parse_postfix` or any infix loop. Consequently, once an expression finishes (including a set/dict literal or comprehension whose matching `}` has been consumed), an immediately following `{` cannot continue any expression production; `parse_expr()` returns cleanly with zero backtracking, and `parse_body()` consumes `{ ... }`. This handles `if x in {1, 2} { ... }`, `if k in {"a": 1} { ... }`, `for k in {"a": 1} { ... }`, and `if len({v for v in xs}) > 0 { ... }` directly.
2. **Targeted recovery when a header starts directly with `{`**:
   If the first token after `if`, `while`, `else if`, or `for <ident> in` is `{`, it may be either a valid leading dict/set expression (`if {"a": 1}["a"] == 1 { ... }`, `for k in {"a": 1} { ... }`) or a forgotten condition/iterable (`if { x = 1 }`, `for x in { print(x) }`). Only in this narrow case, the parser takes a `Checkpoint`, speculatively runs `parse_expr()` while tracking whether any diagnostic was emitted, and commits if zero diagnostics occurred **and** the next token is `{` (or `:`, so the colon-migration hint still triggers). Otherwise it rewinds, reports `missing condition before '{'` (or `missing iterable before '{'`), synthesizes `ExprKind::Error`, and lets `parse_body()` parse `{ ... }` as the block body without cascading errors.

### 4.5 Error recovery and migration diagnostics

1. **Colon block headers**: `expect_lbrace(after)` consumes `{`. If `:` is found instead, it emits `expected '{' after <after>, found ':'` with help `"typhoon uses brace blocks '{ ... }', not ':' and indentation"` and consumes `:`; for top-level declarations it synchronizes via `sync_to_item()`, while for nested control-flow headers it consumes the trailing `Newline` and yields an empty `Block` so the enclosing `{ ... }` remains balanced.
2. **Brace-depth synchronization**: `skip_block` and `sync_to_item` track `{` / `}` nesting depth instead of `Indent` / `Dedent`. `at_line_start()` checks `pos == 0` or previous token in `{Newline, RBrace}`. `sync_to_item` stops at depth `<= 0` and line start on `fn`, `class`, `struct`, `impl`, `trait`, `@`, or `IDENT ':'`.
3. **Removed-keyword migration hints**:
   - `Ident("elif")` immediately following an `if` closing `}` on the same line, or at statement start when not followed by `=` / `:` (keeping `elif` usable as an identifier if assigned or annotated), emits `unknown keyword 'elif'` with help `"use 'else if' instead"`.
   - `Ident("pass")` standing alone as a statement (followed immediately by `Newline`, `RBrace`, or `Eof`) or standing alone inside a `class`/`struct`/`trait` body (not followed by `:`) emits `unknown keyword 'pass'` with help `"use an empty block '{}' instead"`, while `pass = 1`, `pass: int`, and `print(pass)` remain valid identifier uses.
4. **Generic parameter recovery**: In `crates/parser/src/types.rs`, replace `TokenKind::Colon` with `TokenKind::LBrace` as a header recovery stop token inside `<...>`.

### 4.6 Toolchain, Playground, and corpus migration impact

- **Compiler crates**: Downstream `ast` (removing `StmtKind::Pass` under B1), `sema` (two diagnostic text updates mentioning `fn main() {}`), `codegen`, `codegen-wasm`, `driver`, `runtime`, and `cli` have zero algorithmic dependency on indentation tokens.
- **Playground (`web/main.js`)**: Remove `CDN.python` (`mkPython` indents on trailing `:`, aligns `{}` as dict literals, and auto-dedents after `return`/`break`/`continue`; `clike` misparses `#` comments as preprocessor directives and expects `;`). Replace it with an inline ~65-line `language.StreamLanguage.define(...)` mode using the existing `@codemirror/language` import, supporting `#` line comments, `f"..."` strings, `@derive` attributes, keywords/builtins, 4-space brace indentation, `commentTokens: { line: "#" }`, and `indentOnInput: /^\s*[})\]]$/`. Verify with `web/build.sh`.
- **Corpus and snapshot migration**: Convert all existing `.ty` fixtures, examples, and benchmarks with a deterministic state-machine script tracking string/comment spans, delimiter depth, and indentation stack (rewriting header `:` to ` {` while keeping trailing `#` comments, emitting `}` on dedent, folding `elif`/`else` into `} else if ... {` / `} else {`, and removing placeholder `pass` lines). Refresh lexer/parser/sema/codegen snapshots, convert `tests/fail/unsupported_try.ty` to brace form, add negative tests for rejected `:` headers and unclosed `{`, and validate via the native + wasmtime golden suite and Go benchmark suite.

### 4.7 Superseded decisions in `docs/DESIGN.md` and `README.md`

Upon acceptance, the following documents and sections must be updated synchronously:

- **`docs/DESIGN.md` §1.2**: Replace indentation/`:` block syntax in the language overview with uniform `{}` blocks while highlighting retained Python-style semicolon-free expressions.
- **`docs/DESIGN.md` §3.1**: Replace significant indentation, `:` headers, and tab rejection with `{}` block rules, semicolon-free statement termination, multi-line continuation (§4.3), and `\t` whitespace.
- **`docs/DESIGN.md` §3.2–§3.11**: Update all code snippets and syntax prose across functions (§3.2), `fn main() {}` entry (§3.3), local scope/no-shadowing rationale without citing indentation (§3.4), control flow `if`/`else if`/`else`/`while`/`for` (§3.5), `if xs {}` truthiness example (§3.6), literals (§3.7), transitional `class` braces (§3.8), generics (§3.9), M3 examples and planned syntax (§3.10), and traits/`traits_design_example.ty` (§3.11).
- **`docs/DESIGN.md` §6.1 & §6.3**: Remove `INDENT`/`DEDENT` from the crate table, hand-written parser rationale (updating recovery from `DEDENT` to `{}` depth), and pipeline diagram (`tokens + NEWLINE, spans`).
- **`docs/DESIGN.md` §7.1**: Update the golden test example (`examples/hello.ty`) to brace syntax.
- **`README.md` & `web/`**: Update the tagline, opening `fib` snippet, repository layout description for `crates/lexer`, `web/index.html`, and `web/main.js` fallback source.

### 4.8 Interactions with future RFCs

- **RFC-0001 (`struct` / `impl` / `trait`, landing right after RFC-0002)**: Transitional `class Name<T>(Traits) { ... }` in RFC-0002 shares the same block and field-separator rules, then transitions cleanly to the exact RFC-0001 EBNF below:

  ```ebnf
  derive_attr   ::= '@' 'derive' '(' ident_list ')' NEWLINE
  struct_decl   ::= derive_attr? 'struct' IDENT generic_params? '{' struct_body '}'
  struct_body   ::= NEWLINE* (field_decl (field_sep field_decl)* ','? NEWLINE*)?
  field_decl    ::= IDENT ':' type_expr ('=' expr)?
  field_sep     ::= ',' NEWLINE* | NEWLINE+

  impl_decl     ::= 'impl' generic_params? (IDENT 'for')? impl_target '{' impl_body '}'
  impl_target   ::= IDENT ('<' type_arg_list '>')?
  impl_body     ::= NEWLINE* (fn_decl (NEWLINE+ fn_decl)* NEWLINE*)?

  trait_decl    ::= 'trait' IDENT '{' trait_body '}'
  trait_body    ::= NEWLINE* (trait_method (NEWLINE+ trait_method)* NEWLINE*)?
  trait_method  ::= 'fn' IDENT generic_params? '(' param_list? ')' ('->' type_expr)? block?
  ```

  Empty marker declarations (`struct Label {}`, `impl Printable for Label {}`, `trait Marker {}`) require no `pass`. Inside `trait`, a `trait_method` followed on the same line by `{` is a default implementation (`has_body = true`); followed by `Newline` or `}` it is a required signature (`has_body = false`). `struct Name:` and `impl Name:` reuse RFC-0002's `expect_lbrace` colon diagnostic directly.
- **RFC-0003 (Error handling)**: Whether Typhoon chooses `try { ... } except E as e { ... } finally { ... }` or `Result<T, E>` + `?`, brace blocks support multi-clause chaining (`} except ... {`, `} finally {`) using the same optional-newline lookahead after `}` as `else`.
- **RFC-0004 (Modules & `import`) and future `match` / block expressions**: `import` / `from ... import ...` remain newline-terminated top-level statements; future `match` constructs (`match x { ... }`) fit `{}` blocks without indentation sensitivity; forbidding standalone `{ ... }` block statements today keeps expression `{}` unambiguous and leaves design space open if block expressions are ever evaluated in a future RFC.

## 5. Drawbacks

1. **Less immediately Python-looking at first glance**: Readers expecting Python's exact visual silhouette encounter `{}` blocks immediately, shifting Typhoon's visual feel closer to Swift/Kotlin/Go with Python expressions.
2. **Added visual punctuation on deeply nested blocks**: Closing `}` lines increase vertical length and brace noise compared to indentation-only blocks.
3. **Asymmetry between leading `.` and leading `+` / `-` / `(` / `[`**: Method chains may place `.` at the start of the continuation line (`s\n.strip()`), whereas binary operators must stay at the end of the previous line (`a +\nb`), which is a rule users must internalize.
4. **No standalone `{ ... }` blocks and unchanged function scoping**: Developers arriving from Rust, Go, or C may expect `{ ... }` to introduce a lexical block scope; under `docs/DESIGN.md` §3.4 (unchanged by this RFC), local variables remain function-scoped without shadowing and bare `{ ... }` statements are disallowed.
5. **One-time migration and editor-mode cost**: Migrating the entire `.ty` corpus, refreshing snapshots across frontend/backend crates, updating documentation, and replacing CodeMirror's stock Python mode with a custom `StreamLanguage` highlighter/indenter is non-trivial upfront churn.

## 6. Alternatives

### 6.1 Line breaks and expression `{}` handling

- **Option A (Recommended): Parser-driven `expr_delim_depth` with single `Newline` tokens (§4.2–§4.3)**. *Strengths*: Cleanly separates expression `{}` from block `{}` using grammar context, handles multi-line comprehensions uniformly, supports both `s\n.strip()` and `}\nelse {`, and bounds unclosed `(`/`[` recovery at `}`. *Trade-offs*: Parser token accessors carry one integer counter (`expr_delim_depth`) that must be saved in `Checkpoint` and reset on entering blocks.
- **Option B: Lexer-level automatic semicolon insertion (Go style)**. Emit synthetic `;` at line endings after statement-ending tokens (`Ident`, literals, `)`, `]`, `}`, `return`, `break`, `continue`). *Strengths*: Keeps the parser completely newline-agnostic once tokens are lexed and follows a well-known, compact rule table. *Trade-offs*: Rejects `}\nelse {` (because `}` inserts `;`), rejects leading-`.` method chains `s\n.strip()`, and still cannot distinguish multi-line dict `{}` from block `{}` inside a context-free lexer.
- **Option C: Mandatory semicolons `;` (C/Rust/Java style)**. *Strengths*: Makes newlines purely whitespace everywhere, eliminates every line-continuation edge case, and simplifies parsing and error recovery. *Trade-offs*: Directly gives up Typhoon's semicolon-free Python-like readability.

### 6.2 Control-flow header `{}` disambiguation

- **Option A (Recommended): Natural `LL(1)` unparenthesized headers + leading-`{` error recovery (§4.4)**. *Strengths*: Allows idiomatic `if x in {1, 2} { ... }` and `for k in {"a": 1} { ... }` with zero ceremony and zero backtracking on normal headers. *Trade-offs*: Requires a small speculative check when a header begins directly with `{` to separate `if {"a": 1}["a"] == 1 { ... }` from a missing condition `if { x = 1 }`.
- **Option B: Forbid bare `{}` literals in control-flow headers (requiring parentheses `if x in ({1, 2}) {`, analogous to Rust's struct-literal restriction)**. *Strengths*: Eliminates the leading-`{` recovery edge case altogether by making `{` always open the block body at top level of a header. *Trade-offs*: Rust needs that restriction because of `Type { field: val }` literals, which Typhoon does not have; porting it to Typhoon adds parenthetical noise to high-frequency membership tests and dict iterations (`if x in {1, 2} {`).

### 6.3 `elif` vs. `else if`

- **Option A1 (Recommended): Replace `elif` with `else if` (with a migration diagnostic on `elif`)**. *Strengths*: Matches brace-language muscle memory (Rust, Go, Swift, Kotlin), removes one reserved keyword, and leaves `sema` unchanged (`ElifBranch` AST node stays intact). *Trade-offs*: Differs from Python's `elif` keyword.
- **Option A2: Retain `elif` (`} elif cond {`)**. *Strengths*: Familiar to Python developers and slightly shorter (one token instead of two). *Trade-offs*: Frequently clashes with brace-block editing habits where users instinctively type `} else if`.
- **Option A3: Accept both `elif` and `else if`**. *Strengths*: Zero friction for either camp during transition. *Trade-offs*: Introduces two spellings for the exact same construct, fragmenting style across codebases, docs, and future formatters.

### 6.4 Empty blocks `{}` vs. `pass`

- **Option B1 (Recommended): Empty `{}` replaces and removes `pass` (with a migration diagnostic, freeing `pass` as an identifier)**. *Strengths*: `pass` only existed because indentation blocks cannot be syntactically empty; `{}` is shorter, universal across functions/control flow/types/traits, and avoids dual spellings. *Trade-offs*: Python users accustomed to writing `pass` hit a one-time migration diagnostic.
- **Option B2: Allow `{}` while keeping `pass` as a no-op statement**. *Strengths*: Lets Python users keep writing `pass` inside empty bodies as an explicit "intentionally empty" marker. *Trade-offs*: Retains a redundant keyword and AST statement variant (`StmtKind::Pass`) for an operation `{}` already expresses directly.

### 6.5 Single-line blocks, field separators, and semicolons

- **Option C1 (Recommended): Allow single-statement single-line blocks (`if x < 0 { return 0 }`), allow newline or `,` (with optional trailing comma) between type fields, and continue forbidding `;`**. *Strengths*: Preserves semicolon-free readability, keeps vertical field lists comma-free like Python while enabling compact single-line declarations (`struct Point { x: float, y: float }`), and makes short guard clauses concise. *Trade-offs*: Supports two field separators (newline and `,`), so a future formatter should canonicalize multi-line field lists.
- **Option C2: Allow `;` to separate multiple statements on one line (e.g., `if c { a = 1; b = 2 }`)**. *Strengths*: Convenient for compact one-liners and quick scripts. *Trade-offs*: Reopens semicolon style debates (`foo();` vs. `foo()`) and weakens Typhoon's explicit no-semicolon convention.
- **Option C3: Require multi-line blocks and mandatory commas between fields**. *Strengths*: Single uniform separator for fields (like Rust) and strictly vertical control-flow formatting. *Trade-offs*: Disallows concise one-line guards (`if n < 2 { return n }`) and forces trailing-comma punctuation onto every vertical field declaration.

### 6.6 Standalone block statements `{ ... }` and `\t` whitespace

- **Option D1 (Recommended): Forbid standalone block statements `{ ... }` and accept `\t` as ordinary whitespace**. *Strengths*: Completely avoids statement-start ambiguity with `{}` / `{1, 2}` dict/set literals, accurately reflects Typhoon's function-scoped locals (`docs/DESIGN.md` §3.4), simplifies the lexer, and eliminates tab-paste compile failures. *Trade-offs*: Users cannot group statements visually with bare `{ ... }`, and tab-vs-space consistency is deferred to editor config and a future formatter rather than enforced at lex time.
- **Option D2: Allow standalone block statements `{ ... }`**. *Strengths*: Familiar to C/Rust/Go programmers for grouping code or scoping temporary values. *Trade-offs*: Collides directly with dict/set expressions at statement start (`{1, 2}` vs. block) and is actively misleading unless Typhoon simultaneously replaces function-level non-shadowing scope (§3.4) with lexical block scope—a semantic change outside this RFC's scope.
- **Option D3: Continue rejecting `\t` in the lexer**. *Strengths*: Enforces 4-space indentation consistency even before a formatter exists. *Trade-offs*: Keeps a whitespace-policing rule in the lexer after indentation ceases to have syntactic meaning, causing avoidable friction when pasting code.

## 7. Unresolved questions

The overarching decision to adopt uniform `{}` brace blocks across the language is already confirmed. Four companion syntax details remain to be finalized during RFC review:

1. **`elif` vs. `else if` (§6.3)**: Option A1 (`else if` replacing `elif`, Recommended) vs. Option A2 (retain `elif`) vs. Option A3 (accept both)?
2. **Empty `{}` vs. `pass` (§6.4)**: Option B1 (`{}` replaces and removes `pass`, Recommended) vs. Option B2 (keep `pass` alongside `{}`)?
3. **Single-line blocks, field separators, and semicolons (§6.5)**: Option C1 (single-statement single-line blocks + newline-or-`,` field separators + forbid `;`, Recommended) vs. Option C2 (allow `;` between statements) vs. Option C3 (multi-line blocks and mandatory `,` between fields)?
4. **Standalone block statements and `\t` whitespace (§6.6)**: Option D1 (forbid standalone `{ ... }` + accept `\t` as whitespace, Recommended) vs. Option D2 (allow standalone `{ ... }`) vs. Option D3 (keep rejecting `\t` in the lexer)?

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | TBD |
| **Status** | Draft |
| **Outcome** | Pending review *(Direction confirmed 2026-12-11: uniform `{}` brace blocks across `struct`, `impl`, `trait`, `fn`, `if`, `for`, and `while`, retaining colons for type annotations, dicts, slices, and f-string specs and preserving semicolon-free Python-style expressions; §7 details awaiting final sign-off.)* |
| **Decision rationale** | *(To be completed once review concludes.)* |
