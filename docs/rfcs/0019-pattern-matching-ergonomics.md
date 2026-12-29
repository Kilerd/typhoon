# RFC-0019: Pattern Matching Ergonomics

- **RFC Number**: 0019
- **Title**: Pattern Matching Ergonomics
- **Status**: Accepted
- **Start Date**: 2026-12-29
- **Decision Date**: 2026-12-29
- **Depends on**: RFC-0002 (Accepted, [#54](https://github.com/Kilerd/typhoon/pull/54)), RFC-0003 (Accepted, [#57](https://github.com/Kilerd/typhoon/pull/57)), RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0008 (Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), RFC-0015 (Accepted, [#119](https://github.com/Kilerd/typhoon/pull/119)), RFC-0018 (Accepted, [#142](https://github.com/Kilerd/typhoon/pull/142))
- **Extends**: `RFC-0008` §4.1 #2 and §4.4 (`match_arm`, `match_body`); `RFC-0015` §4.3 #1, §4.4 #3, §4.6 and §4.7 (`if_chain`, arm separators, value positions). It takes up `RFC-0008` §4.12 (guards, `if let`, `while let`) and `RFC-0015` §4.15 (`Pat => expr,`). §4.1 lists every affected rule
- **Related**: RFC-0016 (Compile-Time Reflection, Accepted, [#129](https://github.com/Kilerd/typhoon/pull/129)), whose `const match` and `const if` do not change
- **Implementation Order**: Two steps, which may land as one or two PRs: guards and expression arms first, `if let` and `while let` on top (§4.13). `compiler/` itself may use the new syntax only once a release contains it and the bootstrap seed is that release (§4.12 #4)
- **Tracking**: [#200](https://github.com/Kilerd/typhoon/pull/200)

## 1. Summary

This RFC adds four forms to Typhoon's pattern matching. All of them reuse the patterns, the exhaustiveness checker and the lowering of `RFC-0008`, and the block values of `RFC-0015`:

1. **Guards**: `Pat if cond => ...`. The bindings of the pattern are visible in `cond`, which must be a `bool`. It runs only after the pattern has matched. When it is `False`, matching goes on with the next arm. A guarded arm never counts toward exhaustiveness, and is itself still an error when earlier unguarded arms cover its pattern (§4.4).
2. **Expression arms**: `Pat => expr,`. The expression is the arm's value, as the tail of a block would be. A `,` ends it, and only the last arm may leave the `,` out. After a block arm the `,` is optional. `=> {` always starts a block, never a `dict` or a `set` (§4.5).
3. **`if let` and `while let`**: `if let Pat = expr { ... } else { ... }` and `while let Pat = expr { ... }`. The bindings exist only in the block that follows. `if let` chains freely with `else if`, and is a statement or a value in exactly the positions where `if` is one today. A pattern that always matches is an error (§4.6–§4.7).
4. **Canonical formatting**: `typhoon fmt` spaces and indents the new forms and changes nothing else: it never adds a `,`, never joins or splits lines, and never rewrites one form into another (§4.9).

Every new form is a syntax error today, so no accepted program changes its meaning. Nothing is added to HIR, to code generation, to the runtime or to its ABI (§4.11–§4.12).

Alternatives are compared in §6. §7 lists the four questions that were decided, and §8 records the decision.

## 2. Motivation

`RFC-0008` shipped `match` as a statement with block arms, and put off guards, `if let` and a short arm form to keep the first version small. `RFC-0015` then made `match` a value, but kept `Pattern => { ... }` as its only arm. The compiler is now written in Typhoon, which shows what these gaps cost. A text scan of the 282 files under `compiler/` that are not self-test code (`master` at `623e47dc`) finds 923 `match`es with 4,162 arms:

| What the arms look like | Count | What this RFC offers |
|---|---:|---|
| The body is exactly `{ return e; }` | 2,216 (53%) | With expression arms, the whole `match` becomes the value: `K.A => e,` |
| The body is exactly one tail expression, `{ e }` | 182 | `K.A => e,` |
| The body is one other statement, `{ f(x); }` | 637 | `K.A => f(x),` where `f` returns no value |
| The body starts with an `if` | 193 | A guard, where the `else` repeats another arm |
| All arms of the `match` are `{ return e; }` | 293 `match`es | One tail `match` with expression arms |
| The `match` has two arms, and the second is `_` | 272 `match`es (29%), 87 of them with an empty `_ => {}` | `if let` |

The counts come from matching text, not from the parser. They show proportions, and are not a promise of how many lines go away.

Two of the gaps cost more than typing:

- **Without guards, fallback code is written twice.** "An identifier that is a keyword, or else any identifier" needs an `if` inside the arm. When that `if` fails, control cannot go on to the next arm, so the fallback is copied into the `else`.
- **`is` looks at one layer.** `if r is Ok` narrows a local (`RFC-0004` §4.3). It cannot test a `union` variant, look inside a payload, or work on a value that has no name. Each of these needs a full `match` with a `_ => {}` arm today.

| Goal | What this RFC does |
|---|---|
| Python-like readability | Value tables read as `Color.Red => "red",`. One interesting case is one `if let`. |
| Rust-like strong typing | One pattern language and one checker for all forms. Exhaustiveness stays sound with guards, and patterns that cannot fail are rejected. |
| Compiled, fast builds | Each new choice in the parser takes one token and adds no backtracking. Programs that do not use the new forms cause no extra work. |
| Performance close to Go | Guards run inside the existing decision tree. Every guard and every body is emitted once. |

## 3. Guide-level explanation

Each complete program is followed by its expected output.

### 3.1 Guards and expression arms

```typhoon
union Token {
    Int(int)
    Ident(str)
    Plus
    Minus
}

fn describe(tok: Token, keywords: list<str>) -> str {
    match tok {
        Token.Int(n) if n < 0 => "negative",
        Token.Int(0) => "zero",
        Token.Int(_) => "positive",
        Token.Ident(name) if name in keywords => f"keyword {name}",
        Token.Ident(name) => f"name {name}",
        Token.Plus | Token.Minus => "operator",
    }
}

fn main() {
    let keywords = ["if", "match"];
    let tokens = [Token.Int(-3), Token.Int(0), Token.Ident("if"), Token.Ident("x"), Token.Minus];
    for tok in tokens {
        print(describe(tok, keywords));
    }
}
```

```text
negative
zero
keyword if
name x
operator
```

The first `Token.Ident` arm runs only for a keyword. Any other name goes on to the second one. That second arm is required: without it the `match` is not exhaustive, because a guard may be `False`.

Expression arms and block arms mix freely. A block arm needs no `,`:

```typhoon
fn parse_port(text: str) -> Result<int, str> {
    match int.parse(text) {
        Ok(n) if n >= 1 and n <= 65535 => Ok(n),
        Ok(n) => Err(f"{n} is not a port"),
        Err(reason) => {
            eprint(f"bad port: {reason}");
            Err("not a number")
        }
    }
}
```

An arm that returns a `dict` or a `set` puts it in parentheses, because `=> {` starts a block:

```typhoon
let defaults: dict<str, int> = match mode {
    Mode.Fast => ({"level": 0}),
    Mode.Small => ({"level": 3, "strip": 1}),
};
```

### 3.2 `if let`

```typhoon
union Shape {
    Point
    Circle(float)
    Rect(w: float, h: float)
}

fn width(shape: Shape) -> float {
    if let Shape.Rect(w=w, ..) = shape {
        w
    } else if let Shape.Circle(r) = shape {
        2.0 * r
    } else {
        0.0
    }
}

fn main() {
    print(width(Shape.Rect(w=3.0, h=4.0)));
    print(width(Shape.Circle(1.5)));
    print(width(Shape.Point));
    if let Ok(n) = int.parse("42") {
        print(n + 1);
    }
}
```

```text
3.0
3.0
0.0
43
```

`w` exists only in the first block and `r` only in the second. As with `if`, the `else` is required exactly when the value is used.

### 3.3 `while let`

```typhoon
union Step {
    Next(int)
    Done
}

struct Countdown {
    left: int
}

impl Countdown {
    fn step(self) -> Step {
        if self.left == 0 {
            return Step.Done;
        }
        self.left -= 1;
        return Step.Next(self.left);
    }
}

fn main() {
    let c = Countdown(left=4);
    while let Step.Next(n) = c.step() {
        if n == 2 {
            continue;
        }
        print(n);
    }
}
```

```text
3
1
0
```

`c.step()` runs before every iteration, also after a `continue`. The loop ends the first time the pattern does not match.

### 3.4 `T | None` keeps `is not None`

A name in a pattern matches every value, `None` included (`RFC-0008` §4.4 #2). So `if let v = maybe` would always match, and is rejected. Narrowing already says it directly:

```typhoon
let hit = find(xs, 3);
if hit is not None {
    print(hit);         # `hit` is an `int` here
}
```

A pattern with structure does match only a value that is there, so `if let` helps as soon as there is something to take apart:

```typhoon
if let (key, value) = first_entry(table) {    # first_entry returns tuple<str, int> | None
    print(f"{key}={value}");
}
```

### 3.5 What the compiler rejects

```typhoon
match n {
    x if x > 0 => "positive",
    x if x <= 0 => "other",
}                              # error: non-exhaustive match (a guard may be `False`)

match c {
    _ => "any",
    Color.Red if loud => "RED",
}                              # error: unreachable match arm

match n {
    0 => "zero"
    _ => "many",
}                              # error: expected `,` after the match arm, found `_`

match n {
    0 => return "zero",        # error: `return` is a statement; a match arm takes an expression or a block
    _ => {}
}

match n {
    0 => {}
    _ => if loud { print(n); },    # error: an `if` used as a value must have an `else` branch
}

if let x = compute() { }       # error: this `if let` pattern always matches
if let v = maybe { }           # the same error; the help shows `is not None`
let y = if let Ok(v) = r { v };                # error: an `if` used as a value must have an `else` branch
if let Ok(v) = r and v > 0 { }                 # error: `and` cannot follow the value of `if let`
```

## 4. Reference-level design

> This section specifies the recommended option for each decision in §6–§7. Each rule is stated once. Code is named by path and function, as of `master` at `623e47dc`.

### 4.1 Relationship to accepted RFCs

| Accepted rule | Under this RFC |
|---|---|
| `RFC-0008` §4.1 #2: `match_arm ::= or_pattern '=>' block` | **Extended** with a guard and an expression body (§4.2) |
| `RFC-0008` §4.4 #2: patterns, bindings, `\|` without bindings, constants not shadowed, `None` narrowing | **Kept**, in all new forms |
| `RFC-0008` §4.4 #3: exhaustiveness, reachability, the limit of 10,000,000 steps | **Kept.** Guarded arms add no row to the matrix (§4.4 #5) |
| `RFC-0008` §4.4 #4: flow, definite assignment, narrowing across arms | **Kept**, with the guard as a condition (§4.4 #4) |
| `RFC-0008` §4.12: guards, `if let`, `while let` later | **Taken up.** `let ... else` and `\|` with bindings stay open (§4.14) |
| `RFC-0015` §4.4 #3 and §4.3 #2: arms are separated by a line break | **Extended**: `,` separates arms, and a line break still does after a block arm (§4.5 #2) |
| `RFC-0015` §4.4 #4: the `{` of a block is on the line of its header | **Kept**, for `=> {`, `if let ... {` and `while let ... {` |
| `RFC-0015` §4.5: block results, contexts, the rule for `None`-typed tails | **Kept.** An expression arm is a block whose only content is a tail expression (§4.5 #4) |
| `RFC-0015` §4.6 #1: value positions of `if` and `match` | **Kept**, for `if let` too. An arm's expression is such a position (§4.5 #1). A guard and the subject of a `let` condition are not (§4.11 #2) |
| `RFC-0015` §4.6 #2: a value needs a final `else`; a chain without a value tail is a statement | **Kept**, and decided once for a whole chain, `let` conditions included (§4.6 #1) |
| `RFC-0005` §4.3 #4: a local may not have the name of a module alias | **Kept**, for the bindings of all new forms (§4.4 #3) |
| `RFC-0015` §4.8: no bare block expressions; `{` in an expression is a literal | **Kept.** The token after `=>` is not in expression position (§4.5 #3) |
| `RFC-0004` §4.3: `is` narrowing | **Kept**, and not extended (§4.8) |
| `RFC-0016`: `const match`, `const if` | **Unchanged**: block arms on lines of their own, no guards, no `let` conditions (§4.14) |

### 4.2 Grammar

Changed and added productions only. The others are those of `RFC-0008` §4.1 #2 and `RFC-0015` §4.3 #1. `LINE_BREAK` is the condition that the next token starts a line, and is not a token.

```ebnf
match_stmt     ::= 'match' header_expr '{' match_body '}'
match_body     ::= (match_arm (arm_sep match_arm)* ','?)?
match_arm      ::= or_pattern guard? '=>' arm_body
guard          ::= 'if' expr
arm_body       ::= block                     # exactly when the token after '=>' is '{'
                 | arm_value                 # otherwise
arm_value      ::= expr | if_value           # always a value (§4.5 #1)
arm_sep        ::= ','
                 | LINE_BREAK                # only after an arm whose arm_body is a block

if_chain       ::= 'if' condition block ('else' 'if' condition block)* ('else' block)?
while_stmt     ::= 'while' condition block
condition      ::= header_expr
                 | 'let' or_pattern '=' let_subject
let_subject    ::= header_expr               # with no top-level 'and' or 'or' (§4.6 #2)
```

`if_value` is an `if_chain` or a `match_stmt`, possibly in parentheses (`RFC-0015` §4.3 #1). The compile-time values of `RFC-0016` are allowed wherever a block's tail may be one.

There are no new tokens and no new keywords. `if`, `let`, `=>` and `,` exist, so token dumps do not change.

### 4.3 Why the grammar is unambiguous

Each choice that this RFC adds is made from the next token, and none of them backtracks. The parser already looks two tokens ahead in some places (`Name.` and `field =` in patterns), and reads some code tentatively and undoes it (type arguments, a header or a statement that starts with `{`). That stays as it is. The list shows that the new forms do not disturb it.

1. **Guard or `=>`.** No pattern contains `if`, and no token that continues a pattern (`.`, `(`, `|`) is `if`. After a complete `or_pattern` the next token is `if` or `=>`. Anything else is an error.
2. **The end of a guard.** `=>` is not an operator, so `parse_expr` stops at the first `=>` outside braces. Inside an expression a `=>` can only stand within the braces of a `match`, which the parser reads as a whole and then rejects in this position (§4.11 #2). A guard is not a header: no `{` follows it, so a `dict` or `set` literal in it needs no parentheses (`Tok.Op(o) if o in {"+", "-"} => ...`).
3. **`|` belongs to the pattern.** A guard applies to the whole `or_pattern`: `A | B if c` is `(A | B) if c`. A `|` inside the guard is bitwise or, as in any expression.
4. **Block or expression.** If the token after `=>` is `{`, the body is a block. No other token starts a block.
5. **The end of an expression arm.** `parse_expr` stops at a top-level `,` or at `}`. A tuple in an arm needs its parentheses (`=> (a, b),`), as it does as the tail of a block.
6. **Type arguments do not cross into the next arm.** After `Pat => a < b,` the parser may try to read `<b, ...` as type arguments, as it does everywhere (`docs/DESIGN.md` §3.9). The attempt succeeds only at a `>`. After the arm's `,` come the tokens of a pattern, which never include `<` or `>`, and then `if` or `=>`, neither of which can be part of a type. So the attempt always fails before it leaves the pattern, and is undone, and the comparison stands.
7. **`if let`.** `let` starts no expression, so `if` or `while` followed by `let` has one reading. A pattern contains `=` only inside parentheses (`Shape.Rect(w=w)`), so the first `=` outside them ends the pattern.
8. **Headers keep their rule.** The subject of a `let` condition is a header expression that stops before a top-level `and` or `or` (§4.6 #2). A leading `{` is read as a literal and must be followed by the block, as in `if` and `while` conditions (`RFC-0002` §4.4, `parse_header_expr`).

### 4.4 Guards

1. **Meaning.** The arms are tried in source order. An arm is *chosen* when its pattern matches and it has no guard or its guard is `True`. The bindings are stored first, then the guard is evaluated. If it is `False`, matching continues with the arm after it, as if the pattern had not matched.

2. **When a guard runs.** A guard runs at most once per evaluation of the `match`: only if its pattern matches, and only if no earlier arm was chosen. Guards run in source order. This also holds for `|`: `(1, _) | (_, 2) if check()` calls `check()` once for `(1, 2)`, although both alternatives match. Whether a pattern test runs at all cannot be observed, so the compiler may reorder and share those tests.

3. **Scope.** The names bound by the pattern are in scope in the guard and in the body, in one scope that ends with the arm. Everything visible before the `match` is visible in the guard too, except a local that a binding hides. The rules for the bindings do not change: they are immutable unless written `mut x`, `|` binds nothing, and a name is bound once per pattern. A binding may hide a local. It may not have the name of a visible constant (`RFC-0008` §4.4 #2), of a module alias (`RFC-0005` §4.3 #4) or of an `extern` block (`RFC-0007` §4.2 #5). Each of these stays an error. A guard is an expression, so it assigns nothing, not even a `mut` binding. It may call functions with side effects, and these are not undone when the guard is `False`.

   A guard cannot change which later patterns match. The subject is evaluated once into a hidden local, and everything a pattern can test, tags, literals, tuple members and variant payloads, is immutable. A guard can change a `struct` or a `list` inside a payload, and a later guard or body then reads the changed contents, but no pattern looks inside one.

4. **Type, narrowing and flow.** The guard is checked like the condition of an `if`:
   - Its type must be `bool`. There is no truthiness.
   - What `narrowing_of` recognises (`x is None`, `x is Ok`, `x is Err`, `is not`, and `not` in front of them) narrows the body, for a binding and for an outer local: in `v if v is not None => ...` the body reads `v` as `T`. Later arms learn nothing from a guard that failed.
   - `and` and `or` evaluate their right side only when it is needed, as everywhere.
   - `?` in a guard leaves the function, as in any condition. The guard still counts as falling through.
   - The guard reads locals under the definite-assignment rules, in the state before the `match`.
   - The `match` diverges when every arm body does, as before. The last arm of an accepted `match` never has a guard (#5), so a failed guard always has an arm to go on to.
   - An `if` or a `match` cannot be the guard or a part of it, as in every condition (`RFC-0015` §4.6 #1).

5. **Exhaustiveness and reachability.** The checker does not evaluate guards. It assumes that each may be `False`, so a guarded arm *covers nothing*:
   - **Reachability**: every arm, guarded or not, is tested against the rows of the earlier **unguarded** arms. If those cover its pattern, it is an `unreachable match arm`. An alternative of a `|` is also tested against the alternatives before it in the same arm, as today, because they share one run of the guard: in `1 | 1 if a` the second `1` can never matter. Only an unguarded catch-all gets the label `this earlier arm already covers all values`.
   - **Coverage**: only an unguarded arm adds its row (`Usefulness.add_arm`). The search for missing patterns and the narrowing of a binding at a `T | None` position (`RFC-0008` §4.4 #2) read only those rows. After `None if quiet => ...` the binding in `v => ...` is still a `T | None`.
   - **Constant guards**: `if True` counts like any other guard, so whether a program is accepted never depends on evaluating an expression.
   - **Consequence**: the last arm of an accepted `match` has no guard. If the unguarded arms before a guarded last arm cover everything, that arm is unreachable. If they do not, the `match` is not exhaustive.
   - The rules apply at any depth of nesting. A guard is one condition on the whole arm. Nested patterns have none of their own.

   | Arms, on an `int` | Result |
   |---|---|
   | `n if n < 0`, `n if n >= 0` | not exhaustive: missing `_` |
   | `n if n < 0`, `n` | accepted |
   | `0 if a`, `0 if b`, `0`, `_` | accepted |
   | `0`, `0 if a`, `_` | second arm unreachable |
   | `_`, `n if a` | second arm unreachable |
   | `1 \| 1 if a`, `_` | second alternative unreachable |

### 4.5 Expression arms

1. **What may follow `=>`.** An expression, an `if` (an `if let` too), a `match`, or a compile-time value. An `if` or a `match` here is a value, never a statement: `=> if c { a } else { b },` means `=> { (if c { a } else { b }) }`, with the parentheses. So the `if` needs its `else`, also where the arm's value is dropped: `_ => { if c { print(1); } }` is accepted, because the `if` in it is a statement, and `_ => if c { print(1); },` is an error. `return`, `break`, `continue`, `let`, assignments and loops are statements, and stay inside `{ }` (§6.2).

2. **Separators.**

   | Arm body | What comes next | Result |
   |---|---|---|
   | expression | `,` | the arm ends; another arm may follow on the same line |
   | expression | `}` of the `match` | the arm ends; the last `,` may be left out |
   | expression | anything else, also on the next line | error: `,` missing |
   | block | `,` | the arm ends; another arm may follow on the same line |
   | block | a line break, or `}` of the `match` | the arm ends, as today |
   | block | anything else on the same line | error, as today |

   Only a body that starts with `{` counts as a block here. `Pat => if c { 1 } else { 2 }` is an expression arm, and needs its `,`. One `,` ends one arm: `,,` and a `,` before the first arm are errors, and so is a `;` after an arm.

   *Why the `,` is required.* An expression may go on over a line break (`RFC-0015` §4.4), so a line break cannot end it. `Pat => a` followed by a line that starts with `-1 => ...` would read as `a - 1`. One rule for every expression is also easier to remember than a list of tokens that are safe.

3. **`{` after `=>` is a block, always.** So `=> {}` is an arm without a value, `=> { x }` has the value `x`, and `=> {"a": 1}` is a syntax error. A `dict`, a `set` or a comprehension in braces is written in parentheses, `=> ({"a": 1}),`, or as the tail of a block, `=> { {"a": 1} }`. No program changes its meaning by this: `=> {` has always started a block (`RFC-0008` §4.1 #2). `=> { x }` is never a set with one element. If a `set` is expected there, the type error says so, with the help of §4.10 #4.

4. **Typing.** `Pat => e` is checked as a block without statements whose tail is the expression `e`. For an `if` or a `match`, the `const` forms included, that is `{ (e) }`. For everything else `{ e }` means the same. The context of the arm (`RFC-0015` §4.5 #3) decides:

   | Where the `match` stands | Context of the arms | What `e` may be |
   |---|---|---|
   | A statement: not last in its block, or followed by `;`, or last in a block whose value is dropped | discard | type `None`, or a call that never returns |
   | A `let` with a type, an assignment to a name, `return match`, the tail of a block with an expected type `E` | target `E` | assignable to `E`, with `T` widening to `T \| None`; a `None`-typed `e` must be the literal `None` where `E` is `T \| None` |
   | A `let` without a type | no target | every arm with a value has exactly the type of the first one |

   A call of the builtin `panic` or of `std.process.exit` that is the whole expression makes the arm diverge, as it does as a block's tail. In a `match` statement, `Pat => xs.append(1),` is fine, and `Pat => xs.pop(),` reports the unused value. To drop it, write `Pat => { xs.pop(); }`. An expression arm always counts as a value tail (`Block.has_value_tail`). So a `match` with one, last in the body of a function that returns a value, is that body's tail.

5. **Position of the expression.** It may start on the line after `=>`. A block's `{` may not, as today.

### 4.6 `if let`

1. **Statement and value.** An `if` is both today. At the start of a statement it is `StmtKind.If`. In the four whole-statement positions of `RFC-0015` §4.6 #1 (`let` initializer, assignment to a name, `return` operand, tail of a block) it is a value. A chain with `let` conditions follows the same rules. Two of them are about the chain as a whole, however its conditions mix:

   - **Whether it is a value is decided once, at its first `if`.** It is a value in those four positions and after `=>` (§4.5 #1). A chain that starts a statement ends at its last `}` and takes one optional `;`. As the last item of a block that needs a value, without a `;`, it is that block's tail when at least one of its branches has a value tail (`RFC-0015` §4.6 #2). In all other cases it is a statement.
   - **A chain that is a value needs a final `else` without a condition.** If it is missing, that is one error for the chain. Where an `int` is expected, `if c { 1 } else if let Ok(x) = r { return x; }` gets exactly this error, as `if c { 1 } else if d { return 2; }` does today. The second part does not count as a statement of its own because its branch has no value.

2. **The subject.** `let_subject` is evaluated once, before the pattern is tested. The new names are not in scope in it, so `if let Ok(r) = r { ... }` tests the outer `r`. A narrowed local is read with its narrowed type, as by `match`. A `Result` used as the subject counts as handled, as in `match` and in `r is Ok`.

   `and` and `or` at the top level of the subject are errors. `if let P = a and b` could later mean "the pattern matches, and `b` holds". Rejecting it now keeps that open, and today it would almost always be a mistake, since the pattern would be matched against a `bool`. A `bool` subject that needs them is written in parentheses. The parser reports an `and` or `or` that follows the subject (§4.11 #2). `not`, comparisons, and everything that binds tighter need no parentheses.

3. **Scope of the bindings.** The names are bound in a scope that holds the block after the condition and nothing else. They are not visible in the subject, in a later `else if` condition, in any other branch, or after the chain. The rules of §4.4 #3 apply to them: they are immutable unless written `mut x`, and may hide a local, but not have the name of a constant, a module alias or an `extern` block.

4. **Chains.** Plain and `let` conditions mix in any order. The conditions are evaluated from top to bottom until one holds. A plain condition narrows its own branch, and its negation narrows the rest of the chain, as today. A `let` condition narrows nothing: neither its branch nor the rest learns anything about a local used as the subject (§4.8).

5. **Meaning.** `if let` means the same as a `match` with a wildcard arm. Everything this section does not mention follows from that: typing of the branches, flow, definite assignment, join of narrowing, use of a `Result`, and patterns in generic code:

   ```text
   if let P = e { A } else { B }   ≡   match e { P => { A } _ => { B } }
   if let P = e { A }              ≡   match e { P => { A } _ => {} }        (statement only)
   ```

   An `else if` is an `else` whose block holds the rest of the chain. The translation gives the meaning of an accepted program. Whether a program is accepted, with its value positions and its final `else`, is decided on the source as written (#1).

6. **Patterns that always match are errors.** If no value of the subject's type fails to match `P`, the `else` can never run, and the condition is no condition. In the translation above, `_` would be an unreachable arm, which `match` rejects (`RFC-0008` §4.4 #3). `if let` rejects it for the same reason: `sema` has no warnings, and code that never runs is an error. This covers `_`, a bare name, `(a, b)` on a tuple, the only variant of a `union`, and combinations such as `True | False`. The checker already has the answer: after the row of `P`, no pattern is missing.

   A bare name on a `T | None` subject deserves its own help text, because users of other languages will try it. It matches `None` as well, as in `match` (§3.4). See §6.4 for the alternative.

7. **`const if`, comprehension `if` clauses and guards** take plain conditions only.

### 4.7 `while let`

1. **Statement only**, like `while`. It has no value and no `else`.

2. **Meaning.**

   ```text
   while let P = e { A }   ≡   while True { match e { P => { A } _ => { break; } } }
   ```

   `e` is evaluated before every iteration. If `P` matches, the bindings are stored and the body runs. Otherwise the loop ends.

3. **Jumps.** `continue` goes on with the next evaluation of `e`. `break` ends the loop. Both target the innermost loop around them, and `while let` is one. `return` and `?`, also a `?` in `e`, leave the function.

4. **State.** Each iteration has new bindings, scoped to the body. A `mut` binding that is reassigned has no effect on `e` or on the next iteration. As for `while` (`check_while`), the subject is checked after forgetting the narrowing of every outer local that the body may assign, because it runs again after the body. The names bound by the pattern count as the body's own and hide outer ones there. The body may run zero times, so nothing it assigns or narrows is known after the loop. The loop never diverges.

5. **Patterns that always match** are errors here too. The loop would be a `while True` that does not say so.

### 4.8 `if let`, `match` and `is`

`is None`, `is Ok` and `is Err` keep their meaning: they test one layer of a **local** and change the type under which that local is read (`RFC-0004` §4.3). `if let` takes a **value** apart and gives its parts new names. Neither replaces the other:

| Task | Write | Reason |
|---|---|---|
| Leave early, then go on with the value | `if r is Err { return Err(r); }`, then use `r` | The narrowing survives the `if`. |
| Use both sides of a `Result` in a local | `if r is Ok { ... } else { ... }` | Both branches are narrowed. The `else` of `if let` does not see the error. |
| A value that is there or not, `T \| None` | `if x is not None { ... }` | A bare name matches `None` too. |
| The payload of a call's result | `if let Ok(v) = f() { ... }` | There is no local to narrow. |
| One `union` variant | `if let Token.Int(n) = tok { ... }` | `is` does not test variants. |
| Something inside a payload or an optional tuple | `if let Ok(Token.Int(n)) = r { ... }`, `if let (k, v) = entry { ... }` | `is` sees one layer. |
| Two or more cases that matter | `match` | Exhaustive: a new variant is found by the compiler. |

An `if let` without `else` ignores every other case without a word, a new variant included. That is its purpose, and the reason to prefer `match` when the other cases matter.

### 4.9 Canonical formatting

`typhoon fmt` works on the token stream. It copies every token, keeps every line break and every comment in its place, and rewrites only the space between tokens and the indentation. Its safety net refuses any output whose tokens, line starts or comments differ from the input (`compiler/fmt/mod.ty`). This RFC keeps that design. It follows that the formatter never:

- adds or removes a `,`, a `;`, braces or parentheses;
- turns `=> { e }` into `=> e,` or back, or a `match` into an `if let`;
- joins lines, or wraps a line that is too long.

1. **Spacing on one line.** "Today" means that the existing table gives this result:

   | Tokens | Canonical | Status |
   |---|---|---|
   | pattern, `if`, guard, `=>` | `Token.Int(n) if n < 0 => ...`: one space around `if` and `=>` | today |
   | `=>` and the body | `=> -1,` `=> (a, b),` `=> [1],` `=> { ... }`: one space | today |
   | body and `,` | `=> 1,` and `=> { ... },`: no space before `,` | today |
   | `,` and an arm on the same line | `A => 1, B => 2`: one space | today |
   | `if let`, `while let`, `else if let` | one space between the words, and before the `{` | today |
   | `=` of a `let` condition | `if let P = e`: one space on both sides | today outside parentheses; **new rule** inside `(...)` |
   | `=` in a variant pattern | `Shape.Rect(w=w, ..)`: no space | today |
   | `Ok(` and `Err(` | no space, in patterns and in expressions | **new rule** |

   The first new rule: in `let v = (if let P = e { ... } else { ... });` the innermost open bracket is `(`, where today's table takes `=` for a keyword argument and removes its spaces. The emitter remembers a `let` that directly follows `if` or `while`, and treats the first `=` at that bracket depth as an assignment.

   The second new rule closes a gap that these forms make common. `Ok` and `Err` are keywords and are missing from `space.ends_operand`, so by today's table `Ok(v)` becomes `Ok (v)`.

2. **Indentation** depends on brackets alone, as today: four spaces for each open bracket. Arms are one level inside the `match`, and the body of a block arm is one level inside the arm. A line that continues an expression gets no extra indentation. So a guard that needs several lines is best put in parentheses, which indent it:

   ```typhoon
   match tok {
       Token.Ident(name) if (
           name in keywords
           and depth == 0
       ) => Kind.Keyword,
       Token.Ident(_) => Kind.Name,
       # Everything else is punctuation.
       _ => {
           count += 1;
           Kind.Punct
       }
   }
   ```

3. **Comments and blank lines.** A comment stays between the same two tokens, on its own line or at the end of a line as written. At most one blank line is kept between arms. A comment after `Pat => expr,` stays on that line, two spaces after the `,`.

4. **Formatting twice changes nothing.** The output depends on the tokens, the line starts, the comments, and, for the pairs the table leaves to the author (such as `<` and the inside of `{ }`), on whether there was a space. The formatter preserves the first three, and writes the fourth as it read it. A second run therefore sees the same input to every decision. The new rules read only tokens and bracket depth.

### 4.10 Diagnostics

The texts below are new or changed. All others stay. Labels and helps are given where they matter.

**Parser**

1. **`,` missing after an expression arm**: ``expected `,` after the match arm, found `_` ``. If the token found starts a line, the label is at the end of the previous token (``add `,` here``) and parsing goes on with that token as the next arm. Otherwise the parser skips as for a missing `;` (`RFC-0015` §4.4 #1). Either way one missing `,` gives one error. Extra help by the token found:
   - `=>`, if a `-` in the expression starts a line: ``a line that starts with `-` continues the expression before it; end the arm above with `,` ``. This is `0 => a` with `-1 => b,` on the next line: the `-1` is read as part of `a - 1` before anything is missing, so the parser cannot go on with it as an arm. It skips the rest of that arm. No other token that starts a pattern can continue an expression from a new line
   - `=` or a compound assignment operator: ``an assignment is a statement: write `=> { x = ...; }` ``
   - `;`, which is skipped: ``an expression arm ends with `,`; statements go in a block: `=> { ...; }` ``
2. **After a block arm** on the same line: ``expected `,` or a line break after the match arm, found ...``, and for `;`: ``expected `,` or a line break between match arms, found `;` ``. They replace `expected end of line after the match arm` and `expected a line break between match arms` for `match`. `const match` keeps the old texts.
3. **Statement after `=>`** (`return`, `break`, `continue`, `let`, `while`, `for`): `` `return` is a statement; a match arm takes an expression or a block ``; help: ``write `=> { return ...; }` ``. The rest of the arm is skipped.
4. **Literal in braces after `=>`**: the errors a block reports for `{"a": 1}`, for `{a, b}`, and for a mismatched type where a `dict` or a `set` is expected, gain the help ``a `{` after `=>` starts a block; to give a `dict` or a `set`, write `=> ({ ... })` ``.
5. **Nothing after `=>`**: ``expected an expression or `{` after `=>`, found ...``.
6. **After a guard**: ``expected `=>` after the guard, found ...``.
7. **`let` in the wrong place** (in a guard, after `and`, in a comprehension, in `const if`): ``expected an expression, found `let` ``; help: ``a `let` pattern may only come directly after `if` or `while` ``.
8. **`let` forgotten**: `if Ok(v) = r {` keeps ``expected `{` after the `if` condition, found `=` ``, with the new help ``to match a pattern, write `if let ... = ...` ``.
9. **`=` missing in a `let` condition**: ``expected `=` after the pattern, found ...``.
10. **`and` or `or` after the subject**: `` `and` cannot follow the value of `if let` ``; help: ``put the second condition in an `if` inside the block, or use a `match` arm with a guard; a `bool` value needs parentheses``.

**`sema`**

11. **Guard**: the error of every condition, ``mismatched types: expected `bool`, found ...``.
12. **Not exhaustive, with guarded arms**: `non-exhaustive match` gains the note ``an arm with a guard may be skipped, so it covers no case``.
13. **Always matches**:

    ```text
    error: this `if let` pattern always matches
      --> example.ty:3:12
       |
     3 |     if let pair = load() {
       |            ^^^^ no value fails to match this
       |
       = help: use `let pair = ...;` without the `if`
    ```

    For `while let` the help is ``use `while True { ... }` and leave it with `break` ``. For a bare name on a `T | None` subject the label is `` `v` also matches `None` ``, and the help is ``bind it first and test it: `let v = ...; if v is not None { ... }` ``. For `while let` that help is ``read it in the loop: `while True { let v = ...; if v is None { break; } ... }` ``. A bare name that is a variant of the subject's `union` or `enum` gets the hint that `match` gives: ``did you mean `Color.Red`?``.
14. **An `if` without `else` after `=>`, where the value is dropped**: ``an `if` used as a value must have an `else` branch``, with the help ``write `=> { if ... { ... } }` to run it as a statement``.
15. **Dropped value of an expression arm**: `the value of this match arm is not used`, with the help ``write `=> { ...; }` to discard the result`` for a call. Every other help that would tell the author of an expression arm to add a `;` uses the block form too, such as ``write `=> { ...; None }` `` for a `None`-typed value where `T | None` is expected (`RFC-0015` §4.10 #17).
16. **Words of the construct**. Diagnostics about an `if let` or `while let` never mention `match`. They say `` `if` branch ``, `` `else` branch ``, ``the value of this `while` body``, `` `if` and `else` have incompatible types ``, ``an `if` used as a value must have an `else` branch ``, `` an `if` expression cannot be used here ``, and ``this `if let` is too complex to check``, and point at the `if` or `while`.

### 4.11 Representation and lowering

This section describes the intended implementation. §4.4–§4.7 define the behaviour.

1. **AST.** `MatchArm` gains `guard: Expr | None` and `inline: bool`. An expression arm is stored as a `Block` without statements whose tail is the expression, with `inline=True`, which only diagnostics read. An `if` or a `match` there is an `ExprKind`, as in parentheses. `StmtKind.Match` and `ExprKind.Match` gain `origin: MatchOrigin`, a `union` of `Match`, `IfLet(has_else: bool)` and `WhileLet`.

   The parser writes the translations of §4.6 #5 and §4.7 #2 directly: `if let` becomes a `Match` node with two arms, and `while let` a `While` whose condition is `True` around one. The missing `else` becomes an empty block, and the end of the loop a `break`, both with the span of the construct. A chain with a `let` condition is nested: what follows an `else` becomes the block of that `else`, as its tail when the source has the chain in a value position, and as its last statement, with `open_end=True`, when the chain starts a statement. A chain of plain conditions keeps today's flat `elifs`.

   Two facts would be lost in the translation, so the tree keeps them. The kind of the node, `StmtKind` or `ExprKind`, says whether the source wrote a statement or a value, as for `if`. And `Block` gains `chain: bool = False`, which is `True` for a block that the parser wrote to hold the rest of a chain.

   The passes that walk statements, `mod_qualify_expr`, `narrow_names`, `reflect_precheck`, `reflect_defer` and `must_use`, therefore see only forms they know, and `match` stays the one place where patterns are checked (§6.6).

   Each block that holds the rest of a chain counts as one level of nesting toward `MAX_NESTING` (128, `parser/state.ty`), so no input can make a later pass recurse without bound. A chain that long should be a `match`.

2. **Parsing.**
   - **Positions of `if` and `match`.** `parse_block_inner` runs `check_value_positions` on each statement it reads and `check_value_root` on the tail. These look at conditions, subjects and values, and not into nested blocks, which had their own turn when they were parsed. A block that the parser writes itself never had one. So one helper writes all of them, for the body of an expression arm, the rest of a chain and the body around a `while let`, and runs the same check on the item it puts in. Every condition, subject and arm value is then checked exactly once: the head of a chain by the block or value position around it, everything after it by the helper.
   - **Guards** are checked where they are parsed, by a new `check_conditional_values`. `check_nested_values` always assumes code that runs once, and its help `bind it first` would move the evaluation in front of the `match`.
   - **The subject of a `let` condition** needs its own entry in `parser/exprs.ty`, `parse_let_subject`. `parse_not` stops at the right place, but it is private and does not count nesting. The new entry enters and leaves a level of nesting as `parse_expr` does. If `and` or `or` follows, it reports §4.10 #10 and reads the rest of the condition to recover. With a leading `{` it does so before the check of `parse_header_expr` for the block's `{`, which would otherwise undo the reading and report a missing value.

3. **Name resolution** visits the guard after the pattern has declared its names and before the body (`match_parts` in `sema/mod_qualify_expr.ty`). `Qualify.declare` reports a binding with the name of a module alias or an `extern` block, as today. From there on the name stands for the local, in the guard and in the body, only so that the mistake is not reported again at each use.

4. **Checking** (`sema/matching.ty`).
   - `check_arm_patterns` calls `usefulness.add_arm` and records a catch-all only for unguarded arms. `ArmWalk.alternatives`, which compares the alternatives of one arm with each other without adding rows, does not change.
   - `check_arm_bodies` checks the guard after `declare_bindings`: `narrowing_of`, `check_condition`, `apply_narrowing(..., True)`, then the body. The checked guard is kept in `ArmValue` and `ArmLowering`.
   - For `IfLet` and `WhileLet`, an unreachable last arm is reported as §4.10 #13, and `Branch`, `Discarded` and `Construct` take their words from the origin.
   - **Chains.** `check_branching` is where an `if` or a `match` is checked as a value, from a value position, a tail or an open-ended block. Statements go to `check_if` and `check_match` and never get there. `Context.Discard` does not tell the two apart, since a value can be dropped, and neither does an empty wildcard arm. So the final `else` is looked for in `check_branching` and nowhere else: once, at the head, following the `chain` blocks to the last condition. The rest of the chain is then checked as part of the same value, with the same context and one list of branches, as `check_else` does for `elifs` today. It goes directly from a `chain` block to the condition in it. `check_block_in` would judge that block alone, find no value tail in it, and take it for a statement. A missing `else` adds nothing to the list of branches, so it is not also reported as a branch without a value.

5. **No new HIR.** Guards lower to `HirStmt.If`, `while let` to `HirStmt.While`. `compiler/codegen/` does not change. A `switch` is no loop target, so `break` and `continue` in an arm already jump to the enclosing loop (`emit_while` in `codegen/stmts.ty`).

6. **Arm by arm** (`sema/match_lower.ty`). A guard adds one `if` inside the arm. The flag is set only when the arm is chosen:

   ```text
   if (not done) and test(P) {
       store the bindings
       if guard {
           done = True          # only if the body can fall through
           body
       }
   }
   ```

   The last arm is entered without a test, as today. It never has a guard (§4.4 #5).

7. **Decision tree** (`sema/match_tree.ty`, `sema/match_tree_emit.ty`). A new node holds a guarded leaf:

   ```text
   Node.Guard(arm, binds, otherwise)   =>   store binds; if guard { body } else { otherwise }
   ```

   When every cell of the first row matches anything and its arm has a guard, `otherwise` is the tree of the rows after it, at the same position, **without the other rows of the same arm**. Those rows are other alternatives of its `|`. Leaving them in would run the guard twice (§4.4 #2). `otherwise` always exists: unguarded rows are never removed, and they are exhaustive.

   The first row decides which part is tested next. So no guard runs before the arms above it are ruled out, and source order is kept.

8. **Each guard is emitted once.** If a second path through the tree reaches a guarded arm, the tree is given up and the `match` is lowered arm by arm, as for every other bound of `match_tree_cost`. Both lowerings thus emit every guard and every body exactly once, and code size stays linear in the source. A `Guard` node counts as one node, one more test on its path (`MAX_DECISION_DEPTH`) and one control block. `linear_cost` and `linear_blocks` count one more for a guarded arm, and the self-test that holds the count to the code (`match_arm_by_arm.ty`) covers guards. Bounds and results for `match`es without guards do not change.

### 4.12 Compatibility

1. **Source.** The change is additive. Each new form is a syntax error at `623e47dc`: `if` or `,` where the arm grammar has `=>` or a line break, an expression where it has a block, and `let` where a condition starts. Accepted programs keep their meaning. Their HIR and LLVM IR must be byte-identical, which the implementation checks (§4.13 #3). Rejected programs may get other messages. That happens where the source contains one of the new forms or comes close to one: a second arm on the line of a block arm (§4.10 #2), a statement or nothing after `=>` (§4.10 #3 and #5), an expression, a `dict` or a `set` after `=>` (§4.10 #1 and #4), `if` after a pattern, and `let` or a forgotten `let` after `if` and `while` (§4.10 #7–#10). All other diagnostics stay.

2. **Garbage collector.** A guard and the bindings of `if let` and `while let` use locals of the kinds that `match` declares today: entry-block slots that Boehm GC scans conservatively. Nothing new is allocated. A binding of `while let` keeps its last value reachable until the next one is stored or the function returns, as a `let` in a loop does.

3. **Runtime ABI.** No runtime function is added, removed or changed, and no layout changes. Programs and `libtyphoon_runtime.a` built before and after can be mixed.

4. **Bootstrap seed.** The seed, the released compiler pinned in `.github/bootstrap-seed.json`, compiles `compiler/`. A seed from before this RFC rejects the new syntax. So:
   - The implementation is written in the old syntax, its self-tests included. New syntax appears there only inside string literals.
   - `compiler/`, and anything else that CI or the site image builds with the seed, such as `site/`, may use it only after a release contains it **and** the seed has moved to that release. Neither step alone is enough.
   - `tests/`, which run with the compiler built from the same commit, may use it at once.
   - Rewriting existing code is not part of this RFC. `typhoon fmt` will not do it (§4.9).

5. **WebAssembly.** The backend is not maintained (`docs/DESIGN.md` §6.2.1). Nothing here makes its return harder, since HIR gains no node.

### 4.13 Implementation plan and tests

1. **Steps.** They may be one PR or two. The second builds on the first.

   | Step | Files (lines today) | Change |
   |---|---|---|
   | **1. Guards and expression arms** | `parser/match_stmt.ty` (435), `parser/recovery.ty` (424), `parser/value_positions.ty` (422) | guard, arm body, separators, recovery |
   | | `ast/nodes.ty` (362), `ast/dump_exprs.ty` (778) | `guard`, `inline`; both printed only when set, so existing dumps stay |
   | | `sema/mod_qualify_expr.ty` (357), `sema/matching.ty` (385), `sema/match_analysis.ty` (312), `sema/match_reads.ty` (166), `sema/block_types.ty` (400), `sema/block_reports.ty` (256) | scope, check, coverage, diagnostics |
   | | `sema/match_lower.ty` (208), `sema/match_tree.ty` (562), `sema/match_tree_emit.ty` (280), `sema/match_tree_cost.ty` (214) | both lowerings |
   | | `fmt/space.ty` (280) | `Ok(` and `Err(` |
   | **2. `if let` and `while let`** | `parser/let_cond.ty` (new, about 250), `parser/exprs.ty` (571), `parser/stmts.ty` (438), `parser/value_positions.ty` | conditions, subject, chains, translation |
   | | `ast/nodes.ty`, `ast/dump.ty` (358), `ast/dump_exprs.ty`, `sema/matching.ty`, `sema/match_analysis.ty`, `sema/block_branches.ty` (345) | `origin`, `chain`, patterns that always match, wording |
   | | `sema/block_ifs.ty` (139), `sema/block_types.ty` | chains as values, final `else` |
   | | `fmt/emitter.ty` (495) | `=` of a `let` condition in parentheses |

   Every file stays far below the limit of 1,000 lines, and no import cycle appears. `docs/DESIGN.md` §3.5, §3.10 and §9 #7 and the language tour in `README.md` are updated with the step that ships the feature.

2. **Tests.**

   | Area | Where | Cases |
   |---|---|---|
   | Guards, behaviour | `tests/run/` | order of evaluation with a trace; a guard that fails on the first, a middle and the last guarded arm; `\|` with two matching alternatives runs the guard once; nested patterns; `int`, `str`, `bool`, tuple, `T \| None`, `Result`, `union` and `enum` subjects; `?` in a guard; `and` and `or` in a guard skip their right side; narrowing of a binding and of an outer local; a guard with a side effect; a `list` in a payload changed by a guard, read by a later arm |
   | Both lowerings agree | `tests/run/`, `--self-test` | the same `match` below and above each bound (more than 32 guards in a row, a guarded arm on two paths); count against code with guards |
   | Coverage | `tests/fail/`, `tests/run/` | the table of §4.4 #5; `if True`; a guarded catch-all before `_`; `None if c` before a binding; an alternative covered by an earlier arm, and by the same arm |
   | Expression arms | `tests/run/`, `tests/fail/` | each row of §4.5 #2 and #4; `dict`, `set` and tuple values; `=> {}`; `if` and `match` as an arm's value; an arm that calls `panic`; comparisons and generic calls before a `,`; each error of §4.10 #1–#5; `if` without `else` after `=>` in a statement and as a value, and in `=> { }` |
   | Positions of `if` and `match` | `tests/fail/`, `tests/run/` | exactly one error each for `_ => f(if c { 1 } else { 2 }),`, for `while let True = (if c { True } else { False }) {}`, for `if let Ok(v) = (match r { x => { x } }) {}`, for a guard that is or contains an `if` or a `match`, and for each condition after the first of a mixed chain; accepted: an `if`, an `if let` and a `match` as the whole value of an arm, with and without parentheses |
   | Recovery | `tests/fail/` | two missing `,` in one `match` give two errors; a missing `,` before a block arm; a missing `,` before an arm that starts with `-1` gives one error, with its help |
   | `if let` | `tests/run/`, `tests/fail/` | statement, all four value positions, mixed chains, scope and shadowing (`if let Ok(r) = r`), definite assignment through both branches, always-matching patterns on every kind of type, `and` and `or` after the subject, also after one that starts with `{`; a missing final `else` in every order of plain and `let` conditions, with values in the first, the last or no branch; a binding with the name of a constant, a module alias and an `extern` block; a subject and a chain nested to `MAX_NESTING` |
   | `while let` | `tests/run/`, `tests/fail/` | `break`, `continue`, nested loops, `?` in the subject, `mut` bindings, a body that assigns a narrowed local, zero iterations |
   | Generic code | `tests/run/`, `tests/fail/` | all forms in generic functions, trait defaults, and reflection templates |
   | Formatter | `compiler/fmt/tests.ty`, `crates/golden/tests/native/fmt.rs` | each row of §4.9 #1 from tight and from loose input; comments before, inside and after arms; CRLF; `if let` in parentheses; every result formatted twice |
   | Garbage collector | the golden suite with `TYPHOON_GC_STRESS` | guards and `while let` that allocate |

3. **Checks for the PRs.**
   - **Valid sources**: the inputs are the files of the base commit, the same bytes for both compilers: its `compiler/`, `examples/`, `bench/`, `site/` and every program in its `tests/run/` that the base compiler accepts. `dump-hir` and `emit-ir` of the base compiler and of the head compiler are byte-identical on them. The `compiler/` of the head and new tests are not part of this comparison, since the implementation changes the one, and the base rejects the other.
   - **Rejected sources**: both compilers also run on the base commit's `tests/fail/`. Every difference is listed in the PR and belongs to a case of §4.12 #1.
   - The bootstrap chain from the pinned seed closes (stage 2 equals stage 3), and `bench/compile_time.py --check` stays within its budgets.
   - A differential fuzzer compares random `match`es with guards against a reference that tries the arms one by one. It compares the output, and the trace of the guards that ran.

### 4.14 Not in this RFC

**Left out on purpose**: `|` patterns with bindings, range and `struct` patterns, `match` or `if` nested in other expressions (`RFC-0015` §4.15), `if let` in comprehensions, guards on `if let`, and a mode of the formatter that rewrites code.

**Possible later.** Each accepts only programs that this RFC rejects:

- **`let Pat = expr else { ... };`**, with an `else` that must diverge.
- **Chains, `if let P = e and cond`.** §4.6 #2 reserves the syntax.
- **A pattern for "not `None`"**, such as `v?`, so that `if let v? = maybe` binds the value (§6.4). `?` appears in no pattern today.
- **`return`, `break` and `continue` as the body of an arm** (§6.2).
- **Expression arms in `const match`.**

## 5. Drawbacks

1. **More than one way to write the same thing.** `=> e,` and `=> { e }` mean the same for most expressions, and so do `if let` and a two-arm `match`. The formatter does not choose between them. Reviewers will.
2. **Two separator rules in one `match`**: an expression arm needs a `,`, a block arm does not. The rule is the one Rust users know, and the error names the missing `,`.
3. **`if let` hides cases.** A `match` finds a new variant, an `if let` without `else` does not. §4.8 gives the advice, and the compiler does not enforce it.
4. **Guards weaken what exhaustiveness can say.** `n if n < 0` and `n if n >= 0` do cover every `int`, but the last arm must still drop its guard.
5. **`if let v = maybe` does not work**, although Swift and Kotlin users will expect it to. §3.4 and the help text show the way that does.
6. **Some guarded `match`es lose the decision tree**, when a guarded arm sits on several paths. They become a sequence of tests, as every `match` with too large a tree does.

## 6. Alternatives

### 6.1 Coverage of guarded arms

- **A1 (Recommended): a guarded arm covers nothing.** Sound for every guard, simple to explain, and the rule of Rust, OCaml and Scala.
- **A2: `if True` counts as unguarded.** It would accept a few more programs. Whether a `match` is exhaustive would then depend on a constant evaluator, and nobody writes this guard on purpose.
- **A3: understand comparisons with integers.** `n < 0` and `n >= 0` would cover `int`. It needs a decision procedure in `sema`, fails for the first guard that calls a function, and makes diagnostics harder to explain.

### 6.2 What an expression arm may contain, and how it ends

- **B1 (Recommended): an expression, with a required `,`.** It matches "the last expression of a block is its value" (`RFC-0015`), and keeps `return` a statement.
- **B2: also allow `=> return e,`.** More than half of the arms in the compiler are `{ return e; }`, so the wish is real. But nearly all of them become shorter with the whole `match` as the value, which B1 already allows. In Typhoon `return` is no expression and there is no `Never` type (`RFC-0015` §4.15), so B2 would add a second kind of arm body that is neither an expression nor a block. It can still be added.
- **B3: let a line break end an expression arm.** It fits today's block arms. But expressions may continue over line breaks since `RFC-0015`, so a line break ends an arm only if the parser also knows that the next token cannot continue the expression. A next arm that starts with `-1` can, and would be read as a subtraction in the arm above.
- **B4: require the `,` after block arms too.** One rule instead of two, but every existing `match` would have to change.

### 6.3 `{` after `=>`

- **C1 (Recommended): always a block.** It takes one token to decide, and is what `=> {` means today.
- **C2: decide by what is inside** (`:` or `,` after the first expression means a literal). `{}` and `{ x }` stay ambiguous, and unbounded lookahead or backtracking returns to a parser that avoids both.

### 6.4 Patterns that always match, and `T | None`

- **D1 (Recommended): an error, also for a bare name on `T | None`.** A pattern means the same in `match`, `if let` and `while let`, and changing one form into another never changes what matches. `T | None` keeps its own tool, `is not None`, which also narrows after an early return.
- **D2: a bare name in `if let` matches only a value that is there**, as in Swift. It is short, and good for `while let line = next()`. But `v` would then match `None` in a `match` and not in an `if let`. `RFC-0008` §4.4 #2 defines a binding as matching any value, and this would be the one exception.
- **D3: a pattern `v?` for "there, and call it `v`".** It has the convenience of D2 without the exception, and works in nested patterns. It is new pattern syntax for `match` as well, and deserves its own discussion. D1 leaves room for it.
- **D4: accept patterns that always match, without a word.** `if let x = f() { ... }` would run its block always, and an `else` would never run. Every other construct in Typhoon reports such code.

### 6.5 `and` and `or` in the subject of `if let`

- **E1 (Recommended): reject them at the top level.** It reserves chains, and catches the likely mistake `if let Ok(v) = r and v > 0`.
- **E2: read them as part of the subject.** Simple, but it would give `if let True = a and b` a meaning that chains would later have to break.
- **E3: add chains now.** They need scopes that reach over several conditions, and rules for mixing `or` with bindings. Guards and nested `if`s cover the need until then.

### 6.6 Representation of `if let`

- **F1 (Recommended): the parser writes a `Match` node with an origin.** Every pass that walks the tree keeps working, and `if let` cannot drift away from `match`. The price is that the tree no longer looks like the source: the origin is needed for the wording, the parser must check the positions in the blocks it writes (§4.11 #2), and the value rules must see the chain as one (§4.11 #4).
- **F2: a condition that is an expression or a pattern** in `If`, `While` and `ElifBranch`. It is closer to the source, and keeps position checks and the final `else` as they are. But every place that reads a condition must handle both cases, `const if` shares `ElifBranch` and must not have the second one, and `if` and `match` would check patterns side by side.

### 6.7 Guards in the decision tree

- **G1 (Recommended): a `Guard` node, and arm-by-arm lowering when a guard would be emitted twice.** Common `match`es keep their single `switch`, and code size stays linear.
- **G2: always lower a `match` with a guard arm by arm.** The smallest change, but one guard would turn the `switch` over a large `union` into a sequence of tests.
- **G3: emit the guard on every path that needs it.** It keeps the tree in more cases, and lets code grow with the number of paths.

## 7. Unresolved questions

All four questions below were resolved on 2026-12-29 (see §8; trade-offs in §6):

1. **Coverage of guarded arms (§6.1)**: **A1 (Recommended)** they cover nothing, constant guards included.
2. **Expression arms (§6.2, §6.3)**: **B1 + C1 (Recommended)** expressions only, a required `,` except after the last arm, and `=> {` is always a block, vs. **B2** also `=> return e,`.
3. **Patterns that always match (§6.4)**: **D1 (Recommended)** always an error, with `is not None` for `T | None`, vs. **D3** adding the pattern `v?` now.
4. **`and` and `or` after the subject (§6.5)**: **E1 (Recommended)** an error, reserved for chains.

**To verify during implementation.** A finding that contradicts this RFC reopens the detail:

1. **No change for existing programs**: the comparison of valid sources in §4.13 #3 is empty, and every difference on rejected sources is one that §4.12 #1 names.
2. **Formatter**: the current output for `Ok(v)` and for a parenthesized `if let`. §4.9 #1 derives both from the table in `fmt/space.ty`, not from a run. If `Ok(` and `Err(` are fixed before this RFC is implemented, that row becomes "today".
3. **Cost of guards**: the IR and the running time of a `match` over a large `union` with one guard, lowered as a tree and arm by arm, against the same `match` written with nested `if`s.
4. **Compile time**: `check` on `compiler/main.ty` and `bench/compile_time.py --check`, before and after.
5. **Recovery**: the number of errors for a file in the old style in which each `=> { e }` became `=> e` without a `,`.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-29 |
| **Status** | Accepted |
| **Outcome** | Accepted with the recommended option for all four questions: (1) a guarded arm covers nothing for exhaustiveness, also when its guard is a constant such as `if True` (§6.1 Option **A1**); (2) an expression arm `Pat => expr,` takes an expression only, not `=> return e,`; the `,` is required except after the last arm, and `=> {` always starts a block (§6.2 Option **B1**, §6.3 Option **C1**); (3) a pattern that always matches is an error in `if let` and `while let`. A bare name matches any value, `None` included, exactly as in `match`, so `if let v = maybe` is rejected, with a help that shows `is not None` (§6.4 Option **D1**); (4) `and` and `or` at the top level after the subject of `if let` or `while let` are errors, which reserves them for chains (§6.5 Option **E1**). |
| **Decision rationale** | Approved by the maintainer on 2026-12-29 with all recommended options. A pattern keeps one meaning in `match`, `if let` and `while let`, and `T \| None` keeps its own tool, `is not None`. The stricter choices leave room: `=> return e,`, the pattern `v?` and chains can be added later without changing accepted programs. The points under *To verify during implementation* in §7 remain open: the implementation PRs report them, and a finding that contradicts this RFC reopens the corresponding detail. |
