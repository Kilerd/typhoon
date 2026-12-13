# RFC-0009: Bytes and Growable Buffers

- **RFC Number**: 0009
- **Title**: Bytes and Growable Buffers
- **Status**: Accepted
- **Start Date**: 2026-12-13
- **Decision Date**: 2026-12-13
- **Depends on**: RFC-0004 (Accepted, [#59](https://github.com/Kilerd/typhoon/pull/59)), RFC-0006 (Accepted, [#69](https://github.com/Kilerd/typhoon/pull/69))
- **Related**: RFC-0007 (C Foreign Function Interface, Accepted, [#70](https://github.com/Kilerd/typhoon/pull/70)), whose future pointer-and-length boundary type (`RFC-0007` §4.16) relies on the layout fixed here (§4.10 #4); RFC-0008 (Enums and Pattern Matching, Accepted, [#72](https://github.com/Kilerd/typhoon/pull/72)), whose integer patterns match bytes and whose payload slots hold `bytes` values (§4.13 #2)
- **Implementation Order**: After RFC-0006 is implemented, because this RFC extends its standard library table, its file-reading path, and its single validating string constructor (§4.9, §4.5 #2). Independent of RFC-0007 and RFC-0008: this RFC's own acceptance cases use neither, and the cases that combine `bytes` with `enum` and `match` or with `extern` are added by whichever of the two implementations lands second (§4.15). Scheduled in milestone `H1` of `docs/DESIGN.md` §8
- **Tracking**: [#74](https://github.com/Kilerd/typhoon/pull/74)

## 1. Summary

This RFC adds a byte type to Typhoon and makes it the language's growable buffer:

1. **One mutable `bytes` type**: `bytes` is a growable sequence of bytes with the sharing rules of `list`. Its elements are `int` values from 0 to 255; writing any other value panics. It supports `len`, indexing with negative indices, slicing (which copies), `for`, `==`, `+`, and `b"..."` / `b'...'` literals, in which `\xNN` is one byte rather than a code point.
2. **A buffer API**: `bytes()`, `append`, `extend`, `clear`, `find`, `startswith`, and `endswith`, with amortized O(1) appends through the growth policy that `list` already uses. `extend`, `find`, `startswith`, and `endswith` also accept a `str`, which stands for its UTF-8 bytes (§7 question 2).
3. **Text and bytes**: `s.encode()` copies a `str` into `bytes`; `b.decode()` returns `Result<str, str>` with the fixed error `invalid UTF-8`, and `b.decode_lossy()` replaces invalid sequences with U+FFFD; `s.byte_len()` is O(1). The built-ins `ord` and `chr` convert between one-character strings and code points, and `x.to_bits()` / `float.from_bits(n)` expose the bits of a `float`. Every NaN is normalized, so the same `float` value has the same bits on both backends; how arithmetic computes a value is not changed (§4.7 #5).
4. **Binary files**: `fs.read_bytes(path)` joins `RFC-0006`'s virtual `std.fs` module and uses its error table and host interface unchanged. Writing files, raw output, standard error, and reading standard input as bytes are left to the next standard library RFC (§4.9 #5).
5. **One layout, two backends**: A `bytes` value has the 24-byte header of a `list` and a data block that the garbage collector does not scan, at the same offsets on LLVM and WebAssembly. The layout is fixed as an ABI for a future pointer-and-length FFI type. `bytes` always prints as an ASCII `b"..."` literal; it is not a `dict` key or `set` element; and programs that use none of these features compile to byte-identical LLVM IR and WebAssembly.

Design options are compared in §6; the questions left for review are in §7.

## 2. Motivation

Typhoon has no way to hold arbitrary bytes. `str` is immutable UTF-8 text whose length and slices count code points, and `s[i]` is rejected (`docs/DESIGN.md` §9 #5). A `list<int>` can hold byte values, but it spends eight bytes per element, cannot be decoded into text, and no standard library function reads a binary file into one. In a `str` literal, `\xNN` denotes the code point U+00NN, not a byte. `RFC-0006` reads files only as validated text and leaves binary data to a later byte-string type (`RFC-0006` §4.4 #5, §4.6 #3). There are no `ord` and `chr` built-ins, and no way to see the bits of a `float`.

The milestones that follow the first standard library need all of these (`docs/DESIGN.md` §8):

| Use (milestone) | What it does | What it needs |
|---|---|---|
| HTTP requests (`H2`) | Appends socket data to a buffer, searches for `\r\n\r\n`, rejects headers longer than 8 KiB, decodes the header block as text, and keeps the remaining bytes for the next request | A growable buffer, `find`, `len`, slices, `decode` |
| URL paths (`H2`) | Percent-decodes a path and rejects invalid UTF-8 | `ord`, `append`, `decode` |
| HTTP responses (`H2`) | Computes `Content-Length` of a text body | The byte length of a `str` without copying it |
| Static files (`H3`) | Serves `web/` build output, including `.wasm`, byte for byte | `fs.read_bytes`, and a `dict<str, bytes>` cache |
| JSON writer (`H2`) | Escapes `"`, `\`, and control characters as `\u00XX` | `ord`, appending `str` pieces without extra copies |
| Self-hosted lexer (`B2`) | Scans about 1 MB of source per compilation byte by byte, with byte-offset spans | O(1) indexing, integer `match` arms, `decode` of token text, `chr` for `\u{...}` and `\xNN` |
| Self-hosted IR output (`B4`) | Writes string literals as `\XX` escapes and non-finite floats as hexadecimal bit patterns | `for` over the bytes of a `str`, `to_bits` |
| Self-hosted driver (`B4`) | Shows `clang`'s diagnostics, which may not be valid UTF-8 | `decode_lossy` |

None of these needs a view into another buffer, a hashable byte string, or a `u8` type. The hot operations are indexing, appending, and searching. Indexing must be inline and O(1), appending amortized O(1) per byte, and a search for a short delimiter of fixed length, such as `\r\n\r\n`, linear in the bytes it examines; §4.4 #1 gives the cost of each operation.

| Goal | Requirement on the design |
|---|---|
| Python-like readability | Python's names and literals: `b"..."`, `encode`, `decode`, `find`, `ord`, `chr`. |
| Rust-like strong typing | `bytes` and `str` never convert implicitly; decoding returns a `Result`; out-of-range bytes panic instead of being truncated. |
| `struct`, not `class` | A built-in value with methods, like `list`; no new object model. |
| Compiled, single binary, fast builds | No new dependency or host import; programs that do not use `bytes` compile exactly as before. |
| Performance close to Go | One byte per element; indexing as cheap as a `list` element read; amortized O(1) appends; no collector scanning of byte data. |
| Two backends, one behavior | Same layout and same output for every `bytes` operation; the same bits for the same `float` value on native and WebAssembly. |

## 3. Guide-level explanation

All examples use the accepted syntax of `RFC-0001`–`RFC-0008`; `RFC-0006`'s `std` modules and `RFC-0008`'s `match` are accepted but not yet implemented. Everything else that is new comes from this RFC. Each subsection is a separate program, followed by its standard output.

### 3.1 Building and reading bytes

```typhoon
fn main() {
    let word = "héllo".encode()
    print(word, len(word), len("héllo"))
    print(word[0], word[-1], word[1:3])

    let buf = bytes()
    buf.append(72)
    buf.extend("i ")                 # a `str` argument contributes its UTF-8 bytes
    buf.extend(b"\x00\xff")
    print(buf, len(buf))
    buf[0] = 104
    print(buf[0:3].decode(), buf.decode())

    let mut sum = 0
    for v in b"AZ" {
        sum = sum + v
    }
    print(sum)

    let alias = buf
    alias.clear()
    print(len(buf), buf == b"", alias is buf)
}
```

```text
b"h\xc3\xa9llo" 6 5
104 111 b"\xc3\xa9"
b"Hi \x00\xff" 5
Ok("hi ") Err("invalid UTF-8")
155
0 True True
```

Elements are `int` values from 0 to 255. `len` counts bytes, so `"héllo"` is five characters but six bytes. A slice is a new object holding a copy. Printing always shows a `b"..."` literal whose non-ASCII and control bytes are escaped, so the output is plain ASCII. Like a `list`, a `bytes` value is shared by assignment: `alias` and `buf` are the same object, and `let` only fixes which object the name refers to. `is` compares identity between `bytes` values, as it does between struct instances (§4.1 #6).

### 3.2 Text, bytes, `ord`, and `chr`

```typhoon
fn hex_value(c: int) -> int {
    if 0x30 <= c <= 0x39 { return c - 0x30 }          # `0`-`9`
    if 0x61 <= c <= 0x66 { return c - 0x61 + 10 }     # `a`-`f`
    if 0x41 <= c <= 0x46 { return c - 0x41 + 10 }     # `A`-`F`
    return -1
}

fn percent_decode(path: str) -> Result<str, str> {
    let src = path.encode()
    let out = bytes()
    let mut i = 0
    while i < len(src) {
        let c = src[i]
        if c == ord("%") {
            if i + 2 >= len(src) {
                return Err(f"bad escape at byte {i}")
            }
            let hi = hex_value(src[i + 1])
            let lo = hex_value(src[i + 2])
            if hi < 0 or lo < 0 {
                return Err(f"bad escape at byte {i}")
            }
            out.append(hi * 16 + lo)
            i = i + 3
        } else {
            out.append(c)
            i = i + 1
        }
    }
    return out.decode()
}

fn main() {
    print(percent_decode("/caf%C3%A9/menu"))
    print(percent_decode("/%E2%82%AC%20prices"))
    print(percent_decode("/bad%FF"))
    print(percent_decode("/oops%G1"))
    print(percent_decode("/x%4"))

    print(ord("A"), ord("é"), chr(97), chr(0x20AC))
    let raw = b"caf\xe9 ok"
    print(raw.decode(), raw.decode_lossy())
    print("naïve".byte_len(), len("naïve"))
}
```

```text
Ok("/café/menu")
Ok("/€ prices")
Err("invalid UTF-8")
Err("bad escape at byte 5")
Err("bad escape at byte 2")
65 233 a €
Err("invalid UTF-8") caf� ok
6 5
```

`decode` returns a `Result` with a `str` error, like `int.parse`. `decode_lossy` never fails and replaces each invalid sequence with U+FFFD. `ord("%")` of a literal is evaluated by the compiler, so it costs nothing inside the loop. A `%` must be followed by two hexadecimal digits, so a truncated escape such as the one in `/x%4` is rejected rather than copied. `byte_len` reads the length that every `str` already stores, without copying.

### 3.3 A growable buffer

A server appends whatever arrives to one buffer, takes complete requests off the front, and keeps the rest:

```typhoon
fn main() {
    let chunks = ["GET /a HTTP/1.1\r\nHo", "st: x\r\n\r\nGET /b HT", "TP/1.1\r\n\r\n"]
    let mut buf = bytes()
    for chunk in chunks {
        buf.extend(chunk)
        while True {
            let end = buf.find("\r\n\r\n")
            if end < 0 {
                break
            }
            let head = buf[0:end].decode()
            if head is Err {
                print("400 bad request")
                return
            }
            let lines = head.split("\r\n")          # `head: str` after the early return
            print(lines[0], len(lines) - 1, "header(s)")
            buf = buf[end + 4:]
        }
    }
    print(len(buf), "bytes left")
}
```

```text
GET /a HTTP/1.1 1 header(s)
GET /b HTTP/1.1 0 header(s)
0 bytes left
```

`find` returns a byte offset, or `-1`. Appending is amortized O(1) per byte: the buffer doubles its capacity when it runs out, and `clear` empties it without giving the capacity back. Passing a `str` to `extend` and `find` uses its bytes directly, without making a temporary `bytes` value: `find` never allocates, and `extend` allocates only when the buffer has to grow. Each `find` scans the whole buffer again, so a real server bounds the buffer (8 KiB of headers) before it searches; `buf = buf[end + 4:]` copies the remaining bytes (§5 #4).

### 3.4 Scanning bytes with `match`

Encoding a source text once makes every later byte access O(1). `RFC-0008`'s integer patterns, written in hexadecimal, match single bytes. This example also needs `RFC-0008`, which is accepted and scheduled for the later milestone `B1` (§4.13 #2), so it shows how the two combine rather than what this RFC alone delivers:

```typhoon
fn is_digit(c: int) -> bool {
    return 0x30 <= c <= 0x39
}

fn is_word(c: int) -> bool {
    # ASCII letters, `_`, and every byte of a multi-byte UTF-8 character
    return 0x61 <= c <= 0x7A or 0x41 <= c <= 0x5A or c == 0x5F or c >= 0x80
}

fn tokens(src: str) -> list<str> {
    let text = src.encode()
    let out: list<str> = []
    let mut i = 0
    while i < len(text) {
        let start = i
        let c = text[i]
        i = i + 1
        match c {
            0x20 | 0x09 | 0x0D | 0x0A => { continue }             # whitespace
            0x23 => {                                             # `#` starts a comment
                while i < len(text) and text[i] != 0x0A { i = i + 1 }
                continue
            }
            _ => {
                if is_digit(c) {
                    while i < len(text) and is_digit(text[i]) { i = i + 1 }
                } else if is_word(c) {
                    while i < len(text) and (is_word(text[i]) or is_digit(text[i])) { i = i + 1 }
                }
            }
        }
        out.append(text[start:i].decode_lossy())
    }
    return out
}

fn main() {
    print(tokens("total = (naïve + 42) * x_1  # done"))
}
```

```text
["total", "=", "(", "naïve", "+", "42", ")", "*", "x_1"]
```

Every byte of a multi-byte character is at least `0x80`, so a token never ends inside one. `decode_lossy` therefore never replaces anything here, and the program does not have to handle an `Err` that cannot occur.

### 3.5 Reading binary files

```typhoon
import std.fs
import std.io

fn main() -> Result<None, io.IoError> {
    let cache: dict<str, bytes> = {}
    for name in ["logo.png", "app.wasm"] {
        cache[name] = fs.read_bytes(name)?
    }
    for name in cache {
        let data = cache[name]
        print(name, len(data), data[0:4])
    }
    print(cache["app.wasm"].startswith(b"\x00asm"))
    let missing = fs.read_bytes("nope.bin")
    if missing is Err {
        print(missing.message())
    }
    return Ok(None)
}
```

With a 2,048-byte `logo.png` and a 15,731-byte `app.wasm` in the working directory:

```text
logo.png 2048 b"\x89PNG"
app.wasm 15731 b"\x00asm"
True
read nope.bin: not found
```

`read_bytes` reports errors exactly like `read_text` (`RFC-0006` §4.5), but never `invalid UTF-8`. The playground has no file system, so there the first read fails, and the program prints `error: IoError("read logo.png: not supported on this host")` to standard error and exits with code 1.

### 3.6 The bits of a float

```typhoon
fn main() {
    let one = 1.0
    let neg_zero = -0.0
    print(one.to_bits(), neg_zero.to_bits(), neg_zero == 0.0)
    print(float.from_bits(4607182418800017408), float.from_bits(0x7FF0000000000000))
    let nan = 0.0 / 0.0
    print(nan, nan.to_bits() == 0x7FF8000000000000, (-nan).to_bits() == 0x7FF8000000000000)
}
```

```text
4607182418800017408 -9223372036854775808 True
1.0 inf
nan True True
```

`to_bits` returns the 64 bits as a signed `int`, so a set sign bit makes the result negative. Every NaN gives the same bits, whichever operation and machine produced it. `to_bits` reports the bits of the value it is given; it does not change how arithmetic computes that value. The native backend may fuse a multiplication and an addition into one rounding where WebAssembly rounds twice (`docs/DESIGN.md` §4.3), and this RFC leaves that as it is (§4.7 #5). The inputs above are literals, `from_bits` results, and a single division, so fusion cannot change them.

### 3.7 What the compiler rejects, and what panics

Each commented-out line below is a compile-time error:

```typhoon
fn bad_examples(b: bytes, s: str) {
    # 1. error: non-ASCII character in a bytes literal (help: write its UTF-8 bytes as `\xNN` escapes)
    # let x = b"café"

    # 2. error: `\u{...}` escapes are not allowed in a bytes literal
    # let y = b"\u{e9}"

    # 3. error: mismatched types: expected `str`, found `bytes`
    #    (help: decode it with `b.decode()`, which returns a `Result`, or with `b.decode_lossy()`)
    # let t: str = b

    # 4. error: `bytes` cannot be a dict key (note: `bytes` is mutable and does not implement `Hash`)
    # let seen: dict<bytes, int> = {}

    # 5. error: indexing a str by position is not supported yet; ... (help: to read bytes, use `s.encode()[i]`)
    # let first = s[0]

    # 6. error: bytes() takes no arguments
    # let z = bytes(16)

    # 7. error: ord() expected a character, but string of length 2 found
    # let n = ord("ab")
}
```

Each statement below panics when it runs:

```typhoon
fn main() {
    let b = b"abc"
    let k = 3
    print(b[k])          # panic: bytes index out of range
    b[0] = 256           # panic: byte must be in range(0, 256)
    b.append(-1)         # panic: byte must be in range(0, 256)
    print(chr(0xD800))   # panic: chr() arg is not a Unicode scalar value
}
```

A panic cannot be caught, so this program stops at the first one: it writes `panic: bytes index out of range` to standard error and exits with code 101 (`docs/DESIGN.md` §4.3).

## 4. Reference-level design

> This section specifies the **recommended** option for each design axis in §6–§7. Each rule is stated once.

### 4.1 The `bytes` type

1. **A built-in reference type**: `bytes` is a mutable, growable sequence of bytes. It is a built-in type name like `str` and `list` and takes no type arguments (`bytes<int>` reports the existing arity error, here ``` `bytes` takes no type arguments```). It belongs to the mutable reference category of `docs/DESIGN.md` §4.2, with `list`, `dict`, `set`, and struct instances: assignment, argument passing, and storing in a container share one object, and a change made through one reference is visible through all of them. `let` fixes only the binding (`RFC-0003`), so `let buf = bytes()` permits `buf.append(1)` but not `buf = b""`.
2. **Elements are `int`**: Reading an element yields an `int` from 0 to 255. Writing one—`b[i] = v` or `b.append(v)`—requires `0 <= v <= 255`; any other value panics with `byte must be in range(0, 256)`, Python's text for the same error, before anything changes. Keeping the low eight bits instead would be an implicit numeric conversion, which `docs/DESIGN.md` §4.3 rules out; `RFC-0007` §4.3 #5 made the same choice for `c_int`. The check is one unsigned comparison (`v <u 256`), which also rejects negative values. There is no `u8` type, and the elements of `bytes` stay `int` even if the fixed-width integers of `docs/DESIGN.md` §4.1 are implemented later (§6.3).
3. **Making a value**: `bytes()` returns a new, empty value. It takes no arguments: `bytes(16)` or `bytes([1, 2])` reports ``bytes() takes no arguments`` (help: ``build bytes with a `b"..."` literal, `s.encode()`, or `append` and `extend` ``). The other sources of values are literals (§4.2), slices (§4.3 #4), `+` (§4.8 #1), `s.encode()` (§4.5 #1), and `fs.read_bytes` (§4.9). Each returns a new object that no other reference shares.
4. **Where it may appear**: Wherever a type may appear: locals, parameters, results, struct fields, `list` elements, `tuple` members, `dict` values, `T | None`, `Result<T, E>` payloads, enum payloads (§4.13 #2), and type arguments. `bytes | None` uses the null-pointer representation of reference types. A `bytes` value is not a `dict` key or `set` element (§4.8 #3), and `bytes` is not a type of an `extern` signature (§4.13 #1).
5. **Not a constant**: Like a list literal, a `bytes` literal is not a constant expression, so it cannot initialize a `const`, a default parameter value, or a field default (`docs/DESIGN.md` §3.2). A mutable default value shared between calls, a well-known Python pitfall, therefore cannot occur.
6. **Identity**: `a is c` and `a is not c` compare identity when each operand has type `bytes` or `bytes | None`, using the reference comparison that struct instances already use (`RefEq` in HIR, lowered by both backends). `x is None` and `x is not None` on `bytes | None` narrow as they do for every optional type. `is` between `bytes` and any other type reports the existing ``` `is` cannot compare `bytes` and `str` ```, whose label becomes ``` `is` compares struct and `bytes` references```. This is new for `bytes` only: `str`, `list`, `dict`, and `set` keep today's rule, under which `is` compares struct references and `None` and nothing else.

### 4.2 Literals

1. **Prefix**: A bytes literal is the letter `b` immediately followed by `"` or `'`, as `f` introduces an f-string. The scanner (`crates/lexer/src/scanner.rs`) produces a new `TokenKind::Bytes(Vec<u8>)`, and the parser a new `ExprKind::Bytes(Vec<u8>)`. No other prefix or combination is added: `B"..."`, `rb"..."`, `fb"..."`, and `bf"..."` remain an identifier followed by a string literal, which is a syntax error today and stays one. There is no bytes f-string.
2. **Source characters**: A bytes literal ends on the line where it starts, like every string literal, and every character between its quotes is ASCII; each contributes its own byte. A non-ASCII character reports ``non-ASCII character in a bytes literal`` (label: `not ASCII`; help: ``write its UTF-8 bytes as `\xNN` escapes, or use `"...".encode()` ``).
3. **Escapes**: `\n`, `\t`, `\r`, `\0`, `\\`, `\"`, and `\'` contribute one byte each, with the values they have in `str`. `\xNN`, with exactly two hexadecimal digits, contributes the single byte `0xNN`. This is where bytes literals differ from `str` literals, in which `\xNN` denotes the code point U+00NN: `"\xe9"` is `é`, whose UTF-8 encoding is two bytes (`"\xe9".encode() == b"\xc3\xa9"`), while `b"\xe9"` is the single byte `0xE9`. `\u{...}` reports ```\u{...}` escapes are not allowed in a bytes literal`` (help: ``write the character's UTF-8 bytes with `\xNN`, or use `"\u{e9}".encode()` ``). Malformed escapes report the existing diagnostics, such as ``invalid `\x` escape`` and ``unknown character escape``.
4. **Each evaluation makes a new object**: A literal of n bytes evaluates to a new `bytes` value with length and capacity n, as a list literal evaluates to a new list; `b""` allocates no data block (§4.10 #1). The bytes themselves are a compile-time constant: a `private unnamed_addr constant [n x i8]` on LLVM, and on wasm a passive data segment that `_start` copies once into linear memory through the existing literal mechanism (`docs/DESIGN.md` §6.2.1 #4), extended to payloads that are not UTF-8. Each evaluation copies them into the new object with one runtime call (§4.11 #2). A literal inside a loop therefore allocates on every iteration; a constant needle or separator can be written as a `str` instead (§4.4 #1).
5. **Not a pattern**: A bytes literal cannot appear in a `match` pattern (`RFC-0008` §4.1 #2). There it reports ``bytes literals cannot be used in patterns`` (help: ``compare with `==` inside an arm, or match single bytes with integer patterns``) (§4.13 #2). The diagnostic needs `match`, so whichever of this RFC's and `RFC-0008`'s implementations lands second adds it (§4.15 #2).

### 4.3 Indexing, slicing, and iteration

1. **`b[i]`**: The index is an `int`, and the result an `int` from 0 to 255. A negative index counts from the end, as for `list` (`docs/DESIGN.md` §4.3): `b[-1]` is the last byte. An index that is still out of range after this adjustment panics with `bytes index out of range`. The bounds check is the one `list` uses: a single unsigned comparison inline, with the negative-index adjustment on a cold path, so a loop that never uses a negative index pays nothing for the feature. O(1).
2. **`b[i] = v`**: `b`, `i`, and `v` are evaluated left to right, as for `xs[i] = v` (Python evaluates `v` first, a difference `docs/DESIGN.md` §3.10 already records for lists). Then the index is checked as in #1, and after it the value as in §4.1 #2, the order Python checks them in. A failing assignment panics before it changes anything. O(1).
3. **Unpacking assignment**: A `bytes` element can be a target of an unpacking assignment (`b[0], b[1] = b[1], b[0]`). As for every unpacking assignment today, the right-hand side is evaluated once, completely, into a temporary before any target is written. Then each target is handled in order, left to right: its `b` and `i` are evaluated, the index and then the value are checked, and the byte is stored. A panic at a later target leaves the stores of earlier targets in place, as it does for `list` targets and in Python: `b[0], b[1] = 65, 256` stores 65 and then panics. Plain and unpacking assignment share one check of the target and one lowering, so no target is skipped and no check is lost in either form.
4. **`b[a:c]`**: Byte offsets, with the slice rules of `str` (`docs/DESIGN.md` §9 #5): a negative bound counts from the end, a bound out of range is clamped to `[0, len(b)]`, an omitted bound means the start or the end, an empty range gives an empty value, and a step (`b[a:c:d]`) is rejected with the existing diagnostic. The result is always a new object holding a copy of the selected bytes, including `b[:]`, which is how a program copies a buffer; later changes to either object never show in the other (§6.4). O(c − a). `bytes` becomes the second type that can be sliced, after `str`; `list` slicing stays unsupported, and the help of the existing ``` `list<int>` cannot be sliced``` diagnostic names both `str` and `bytes`.
5. **`for v in b` and comprehensions**: Binds each byte, as an `int`, from first to last. As for `list`, the length is read again before every step, so bytes appended by the body are visited and the loop ends early if the body shortens `b`. Each element is read through the current `data` pointer, so growth inside the body is safe. `for mut v in b` lets the body reassign `v` without changing `b` (`RFC-0003`). List, set, and dict comprehensions accept `bytes` wherever a `for` statement does (`docs/DESIGN.md` §3.10): `[v * 2 for v in b]`, `{v for v in b}`, and `{v: 0 for v in b}` bind `v: int` and walk `b` with the same dynamic length. A list comprehension with a single `for` clause over `bytes` and no `if` clause sizes its result from `len(b)`, read once before the walk, as it does for `list` and `str`. The `for` statement and comprehensions share one iteration form for `bytes`, so neither accepts an iterable that the other rejects.
6. **`len(b)`**: The number of bytes. O(1).

### 4.4 Buffer methods, growth, and complexity

1. **Methods**: Like other built-in methods, they take positional arguments only. A parameter written `bytes | str` accepts either type, and a `str` stands for its UTF-8 bytes: the runtime reads them in place, and no temporary `bytes` value is made (§7 question 2, decided as §6.2 Option B1). `bytes | str` is not a type that programs can write; it exists only for these four parameters.

| Method | Signature | Semantics | Time | Allocation |
|---|---|---|---|---|
| `append` | `(v: int)` | Adds the byte `v` at the end, with the range check of §4.1 #2. | O(1) with room; O(len(b)) when it grows; amortized O(1) | None with room; one data block when it grows |
| `extend` | `(x: bytes \| str)` | Adds the bytes of `x` at the end. The length of `x` is read before any growth, so `b.extend(b)` doubles `b`. | O(len(x)) with room; O(len(b) + len(x)) when it grows; amortized O(len(x)) | None with room; one data block when it grows |
| `clear` | `()` | Sets the length to 0 and keeps the capacity. | O(1) | None |
| `find` | `(x: bytes \| str) -> int` | The byte offset of the first occurrence of `x`, or `-1` if there is none. An empty `x` is found at 0. | O(len(b) · len(x)) in the worst case, so linear in len(b) for a delimiter of fixed length | None |
| `startswith` | `(x: bytes \| str) -> bool` | Whether `b` begins with the bytes of `x`. An empty `x` gives `True`. | O(len(x)) | None |
| `endswith` | `(x: bytes \| str) -> bool` | Whether `b` ends with the bytes of `x`. An empty `x` gives `True`. | O(len(x)) | None |
| `decode` | `() -> Result<str, str>` | §4.5 #2. | O(len(b)) | One `str` on success; none on failure |
| `decode_lossy` | `() -> str` | §4.5 #3. | O(len(b)) | One `str` |

   A `bytes | str` parameter given another type reports ``expected `bytes` or `str`, found `int` ``; other parameters report the existing mismatched-type diagnostic. *(Extended by `RFC-0010` §4.1 #2: `std.io.write` and `std.io.write_err` also take a `bytes | str` parameter under this rule.)* An unknown method reports ``` `bytes` has no method `strip` ``` with help listing the methods above. `b.find` returns a byte offset, whereas `s.find` returns a code-point offset (`docs/DESIGN.md` §9 #5); the two agree only on ASCII text. `find` always searches from the start, so a program that searches again after every small append re-reads what it has already searched: n appends of one byte each, each followed by a `find`, cost O(n²) in total. Protocol code bounds the buffer before searching it (an HTTP server rejects headers longer than 8 KiB), and `find` with a start offset (§4.16) would make the total linear: each search would resume len(x) − 1 bytes before the end of the region already searched, so that a delimiter split across two appends is still found.
2. **Growth**: When `append` or `extend` needs more room than the capacity, the runtime allocates a new data block of `max(4, 2 · cap, needed)` bytes, copies the existing bytes, and replaces `data`. This is the policy and the runtime function (`ty_list_grow`) that `list` already uses, called with an element size of 1 and a block that the collector does not scan (§4.10 #2). Appending n bytes one at a time therefore costs O(n) in total, and right after growing, a buffer uses more than half of its capacity, unless the capacity is the minimum of 4. Capacity never shrinks: `clear` keeps it, and slicing never releases memory of the original object; `b[:]` makes a compact copy. Whether the minimum of 4 is too small for byte-at-a-time appends is measured during implementation (§7).
3. **Inline fast paths**: `append` stores inline when the length is below the capacity and calls the runtime only to grow, as `list.append` does. `extend`, `find`, `startswith`, and `endswith` call the runtime and pass their argument as a data pointer and a length: `data` and `len` for `bytes`, and for `str` the address 16 bytes past the start of its header together with its `byte_len` (§4.10 #4).
4. **Not in this version**: `insert`, `pop`, `remove`, `reverse`, `split`, `strip`, `replace`, `count`, `index`, `join`, `in`, ordering with `<`, a capacity reservation, hexadecimal conversion, `find` with a start offset, and `find` of a single `int`. Each is additive (§4.16). Text protocols such as HTTP decode a delimited region into a `str` and use `str`'s methods on it. A future standard library function that reads into a buffer writes into its spare capacity itself (§4.9 #5), so programs need no reservation method for that.

### 4.5 Text and bytes

1. **`s.encode() -> bytes`**: A new `bytes` value holding a copy of the UTF-8 bytes of `s`, with length and capacity `s.byte_len()`. The encoding is always UTF-8, so the method takes no arguments (`s.encode("latin-1")` reports the existing argument-count diagnostic). O(n). The copy is required because `bytes` is mutable and `str` is not (§6.1).
2. **`b.decode() -> Result<str, str>`**: Validates the bytes as UTF-8. On success, the result is `Ok` with a new `str` holding a copy; on failure, it is `Err("invalid UTF-8")`, whose message is a static runtime string, so failure allocates nothing. The message is fixed and does not include an offset. The error type is `str`, as for `int.parse` and `float.parse` (`docs/DESIGN.md` §4.6), and not `IoError`, whose messages describe input and output (`read <subject>: <reason>`, `RFC-0006` §4.5 #4) (§6.5). The new `str` is built by `RFC-0006` §4.6 #1's single validating string constructor, which validates and counts code points in one pass and then copies once. This RFC extends that rule: every `str` built from bytes that were not already a `str`—standard input, files, arguments, and now `decode` and `decode_lossy`—is built by that one function. Like every call that returns a `Result`, `b.decode()` alone as a statement is an unused `Result` (`RFC-0004` §4.5 #2).
3. **`b.decode_lossy() -> str`**: Never fails. Each maximal invalid subsequence becomes one U+FFFD, the rule that `RFC-0006` §4.2 #3 applies to command-line arguments. It is meant for text from sources that may be misencoded, such as another program's diagnostics.
4. **`s.byte_len() -> int`**: The number of bytes in the UTF-8 encoding of `s`, read from its header. O(1), and it allocates nothing. `len(s)` still counts code points.
5. **`str` keeps its rules**: `str` gains no byte indexing or byte slicing, and its representation does not change. `s[i]` still reports that indexing a `str` by position is not supported (`docs/DESIGN.md` §9 #5), and the diagnostic gains the help ``to read bytes, use `s.encode()[i]` ``. A program that scans text byte by byte encodes it once and indexes the `bytes` value (§3.4).
6. **No implicit conversions**: A `str` is never accepted where `bytes` is expected, or the other way round, except by the method parameters of §4.4 #1. `==` and `+` between a `str` and a `bytes` value are type errors. The mismatched-type diagnostic gains the help ``convert with `s.encode()` `` when `bytes` was expected, and ``decode it with `b.decode()`, which returns a `Result`, or with `b.decode_lossy()` `` when `str` was expected.

### 4.6 `ord` and `chr`

1. **`ord(s: str) -> int`**: The code point of `s`, which must contain exactly one code point. Any other string panics with `ord() expected a character, but string of length N found`, where N is `len(s)` (Python's text). O(1). When the call resolves to the built-in (#4) and its argument is written in the source as a string literal, the compiler evaluates the call: `ord("%")` becomes the integer 37, and a literal of any other length reports the same text as a compile-time error. The decision is made on the argument as written, before constants are replaced by their values: any other argument, including a constant of type `str`, is checked when the call runs, so `ord(S)` with `const S: str = "ab"` compiles and panics at run time. A call of `ord` or `chr` is not a constant expression, even when the compiler evaluates it, so it cannot initialize a `const`, a default parameter value, or a field default (`docs/DESIGN.md` §3.2); allowing it there is additive (§4.16).
2. **`chr(n: int) -> str`**: The one-character string whose code point is `n`. A negative `n`, an `n` above 0x10FFFF, or a surrogate (0xD800–0xDFFF) panics with `chr() arg is not a Unicode scalar value`. Unlike Python, surrogates are rejected, because a `str` holds only valid UTF-8 (`RFC-0006` §4.6). For `n` below 128 the result is taken from the runtime's static table of one-character ASCII strings, the one `for c in s` uses, so it allocates nothing; any other `n` allocates a string of two to four bytes.
3. **Panics, not `Result`s**: An invalid argument is a bug in the program, like an index out of range. Code that handles untrusted values checks them first, as a lexer does before it reports a bad `\u{...}` escape: `0 <= n <= 0x10FFFF and not (0xD800 <= n <= 0xDFFF)`.
4. **Built-in functions and shadowing**: `ord` and `chr` join the built-ins of `docs/DESIGN.md` §4.6 and take positional arguments only. A name in value position resolves to a local, then to the current module's namespace, then to a built-in (`RFC-0005` §4.3 #3). Any item of the module namespace named `ord` or `chr`—a declared or imported function, generic or not, a struct, a constant, or a module alias—therefore hides the built-in in that module. A function or struct is called as usual. A constant makes `ord(...)` report the existing ``cannot call a value of type `int` ``, labeled ``` `ord` is a constant```, and a module alias reports the existing ``module `ord` is not a value``; neither falls back to the built-in. The compiler evaluates a literal argument (#1) only after resolution has reached the built-in. The same order applies to the constructor `bytes()` (§4.14 #2).

### 4.7 Float bit conversion

1. **`x.to_bits() -> int`**: The IEEE 754 binary64 bits of `x`, as a signed `int` whose bit 63 is the float's sign bit: `(1.0).to_bits()` is 4607182418800017408 (0x3FF0000000000000), and `(-0.0).to_bits()` is -9223372036854775808. It is the first method on `float`.
2. **`float.from_bits(n: int) -> float`**: Reinterprets the 64 bits of `n` as a float. Every `n` gives a float, and NaN bit patterns print as `nan`. It is written like `float.parse` (`RFC-0004` §4.6 #3): when a local named `float` is in scope, `float.from_bits(...)` is a method call on that local.
3. **What is promised**: The same `float` value has the same bits on both backends. For every value other than NaN this holds without any work, because both backends use IEEE 754 binary64. For NaN it needs normalization, so `to_bits` returns 0x7FF8000000000000 (9221120237041090560) for every NaN, whatever its sign and payload. A NaN's sign and payload are not portable: WebAssembly leaves those of an arithmetic NaN nondeterministic, x86-64 sets the sign bit of the NaN that `0.0 / 0.0` produces while arm64 does not, and constant folding can produce either. Today the difference is invisible, because every NaN prints as `nan`; `to_bits` without normalization would expose it. `from_bits` does not normalize: `float.from_bits(n).to_bits() == n` holds for every `n` that does not encode a NaN, including both infinities and `-0.0`, and a NaN payload cannot be recovered.
4. **Lowering**: Neither function calls the runtime or allocates. On LLVM, `to_bits` is a `bitcast double to i64` plus an `fcmp uno` and a `select`, and `from_bits` is a `bitcast`. On wasm they are `i64.reinterpret_f64` with an `f64.ne` and a `select`, and `f64.reinterpret_i64`.
5. **Arithmetic is out of scope**: This RFC does not change which value a floating-point expression produces. `docs/DESIGN.md` §4.3 lets the native backend contract a multiplication and an addition into one fused multiply-add, and the native code generator marks `fadd`, `fsub`, and `fmul` with `contract`, while the wasm backend rounds the product and the sum separately. The same expression can therefore produce different finite values on the two backends; for example, with a = 1 + 2^−27 and b = 1 − 2^−27 computed at run time, `a * b - 1.0` can be −2^−54 natively and `0.0` on wasm. Other operations that the backends compute through different code, such as non-special floating-point powers (`llvm.pow.f64` natively, the runtime's `ty_float_pow` on wasm), may also differ. These differences exist today and are already visible, because `print` writes the shortest text that round-trips, so it distinguishes any two different finite values; `to_bits` shows them as bits as well, and its NaN normalization does not hide them. How contraction relates to the two-backend rule of `RFC-0006` §4.11 is left to a separate decision; this RFC neither changes contraction nor relies on it (§5 #9). The golden cases of `to_bits` therefore use only inputs that no contraction can change: literals, results of `from_bits`, and single operations without a multiply-add, such as `0.0 / 0.0` (§4.15 #1). *(Update: Floating-point arithmetic now produces identical values across both backends. The native backend no longer emits LLVM's `contract` flag on `fadd`, `fsub`, or `fmul`, preventing fused multiply-add divergence, and general `float ** float`—along with compile-time constant folding—uses the same pure-Rust `libm::pow` implementation (`ty_float_pow`) on both backends; see `docs/DESIGN.md` §4.3 and `RFC-0006` §4.11.)*

### 4.8 Traits, printing, and `dict` / `set` keys

1. **Traits**: `bytes` implements `Eq`, `Repr`, and `Add`—exactly the traits `list` implements—and, like `list`, neither `Hash` nor `Ord`, because it is mutable (`crates/sema/src/traits.rs`). `==` and `!=` compare lengths, then contents byte by byte. `a + c` returns a new object holding a copy of `a` followed by a copy of `c`, in O(len(a) + len(c)), and changes neither operand. `bytes` satisfies `T: Eq` and `T: Repr` bounds, so `list<bytes>` compares and prints, and a struct with a `bytes` field can derive `Eq` and `Repr`. `@derive(Hash)` or `@derive(Ord)` on a struct or enum with a `bytes` field, `hash(b)`, `<` between `bytes` values, and `sorted` over `bytes` report the existing trait diagnostics.
2. **Printing**: `print(b)`, `repr(b)`, `str(b)`, an f-string hole `{b}`, and a `bytes` value inside a container all produce the same text: `b"`, the bytes in order, and `"`. A byte from 0x20 to 0x7E other than `"` and `\` is written as itself; `\`, `"`, newline, tab, and carriage return are written `\\`, `\"`, `\n`, `\t`, and `\r`; every other byte (0x00–0x1F, 0x7F, and 0x80–0xFF) is written `\xNN` with lower-case hexadecimal digits. This is the style of `str`'s container form (`write_str_repr` in `crates/runtime/src/lib.rs`), except that bytes from 0x80 up are always escaped. The text is therefore always ASCII, so printing a `bytes` value never writes invalid UTF-8 to standard output; writing raw bytes is left to the next standard library RFC (§4.9 #5). Unlike a `str`, a `bytes` value prints the same at top level and inside a container, as Python's `print(b"x")` prints `b'x'`. The text is a valid literal for an equal value. A format specification (`{b:.2f}`) is rejected, as for every value that is not a scalar.
3. **Not a `dict` key or `set` element**: A key whose contents could change after insertion would be lost in its table. In the terms of `RFC-0008` §4.2 #3, `key_desc` of `bytes` is `None`, `is_hashable` and `is_sortable` are `false`, `is_printable` is `true` (the runtime prints a `bytes` value without user code), and `table_key_desc` has no `bytes` case. The runtime gains no key descriptor kind, and kinds 1–5 and `RFC-0008`'s kinds 6 and 7 are unaffected. `dict<bytes, V>` and `set<bytes>` report the existing ``` `bytes` cannot be a dict key``` (or ``` `bytes` cannot be a set element```), with the new note ``` `bytes` is mutable and does not implement `Hash`; use a `str` key, such as the `Ok` value of `b.decode()`, or `repr(b)` for arbitrary binary data ```. The note does not suggest `decode_lossy`, which maps different invalid sequences to the same `str`, so two different values would collide as keys; `repr(b)` is a different `str` for every different value (#2). A tuple that contains `bytes` is not a key either. A `bytes` value may be a `dict` value, as in a cache of files (`dict<str, bytes>`, §3.5).

### 4.9 `fs.read_bytes` and the standard library boundary

1. **The item**: `RFC-0006` §4.1 #2's table gains one row:

| Module | Item | Signature |
|---|---|---|
| `std.fs` | `read_bytes` | `fn read_bytes(path: str) -> Result<bytes, IoError>` |

   The name is the one `RFC-0006` §4.4 #5 reserved. The item is available on both backends (`RFC-0006` §4.1 #6). A call produces `StdCall { func: StdFn::FsReadBytes, args }` (`RFC-0006` §4.7 #5), which both backends lower through the table like every other standard function.
2. **Behavior**: `read_bytes` behaves as `read_text` does (`RFC-0006` §4.4 #1–#4) without the validation: the same rules for paths, reading continues to the end of the file even if its size changes, there are no retries and no partial results, and the same size limits apply. The result is the file's bytes, unchanged: line endings are not translated, and a leading byte-order mark remains three bytes. Errors follow `RFC-0006` §4.5 #4's table with the same verb and subject (`read logo.png: not found`); kind 4 (`invalid UTF-8`) never occurs.
3. **Path checks come before the host**: The runtime checks the path before it asks the host to open anything. A path that is empty or contains a NUL byte cannot name a file, so it yields `not found` without asking the host (`RFC-0006` §4.4 #1, `RFC-0010` §4.8 #4), on every host, the playground included. Only a path that passes this check is handed to `host_open`, and only then does a host without a file system answer `not supported on this host` (kind 5). In the playground, `fs.read_bytes("")` and `fs.read_bytes("a\0b")` therefore return `not found` and `fs.read_bytes("data.bin")` returns `not supported on this host`, the same answers `read_text` gives there.
4. **Runtime and hosts**: `ty_fs_read_bytes(path: ptr, out: ptr) -> ptr` follows `RFC-0006` §4.8 #2's convention for fallible calls: on success it writes the `bytes` pointer to `*out` and returns null, and on failure it returns the `IoError`. It shares `read_text`'s path for opening and reading, including the staging buffer, and replaces the final validation with one copy into the new object's data block, so its peak memory is that of `read_text` (`RFC-0006` §4.13 #4). Nothing changes for hosts: the wasm runtime already moves raw bytes through `host_open`, `host_read`, and `host_close` (`RFC-0006` §4.9), and the Node.js loader's `readFile` already returns a `Uint8Array`.
5. **The next standard library RFC**: Writing files (`fs.write_text`, `fs.write_bytes`), writing to standard output without a newline and writing raw bytes there (`io.write`, `io.write_err`), standard error (`eprint`), an explicit flush (`io.flush`), and reading standard input as bytes (`io.read_stdin_bytes`) are designed in `RFC-0010`; reading from a socket into a buffer is left to the network RFC. These belong together because writing needs new host imports, a `write` verb in `IoError` messages (`RFC-0010` §4.11), and rules for creating and truncating files. This RFC fixes what those functions will consume and produce, in two shapes. A function that only reads its argument, such as a future `fs.write_bytes(path, data)`, receives a data pointer and a length (§4.4 #3), so it accepts a `bytes` value or, where its RFC allows, a `str` without copying. A function that fills a buffer, such as a future `conn.read_into(buf)`, receives the `bytes` object itself: it may grow it with `ty_list_grow`, write into the spare capacity between `len` and `cap`, and then raise `len`, so programs need no reservation method. A pointer and a length cannot express the second shape, because growth replaces `data`. Which part of a buffer C code may write, and for how long, is left to a later FFI RFC (§4.13 #1).

### 4.10 Memory representation, the collector, and the ABI

1. **Layout**: A `bytes` value is a pointer to a 24-byte header `{ len: i64, cap: i64, data: ptr }`, the layout of a `list` header (`TyList` in `crates/runtime/src/lib.rs`). `data` points to a block of `cap` bytes whose first `len` bytes are the value; when `cap` is 0, `data` is null. No operation reads or writes through a null `data`: indexing an empty value fails its bounds check first, and copies of zero bytes (slicing, `extend` with an empty argument, `decode`, printing) touch no memory, as the runtime's existing handling of empty `str` and `list` data already ensures. On wasm32, `data` is a 4-byte pointer at the same offset, 16, and the header is 24 bytes as well: the runtime pins these offsets for `list` with compile-time assertions, and `crates/codegen-wasm/src/layout.rs` uses the same constants.
2. **Allocation and scanning**: The header is allocated with `ty_alloc`, which the collector scans, because `data` is a pointer it must see. The data block is allocated with `ty_alloc_atomic`, which the collector does not scan, because bytes hold no pointers: Boehm never mistakes byte patterns for pointers and never scans a large file's contents. A non-empty `bytes` value takes two allocations, an empty one takes one. On wasm, v1 never reclaims memory (`docs/DESIGN.md` §6.2.1 #1); because capacity at least doubles at each growth, the blocks that growth leaves behind add up to less than the final capacity.
3. **Element access**: LLVM reads an element with `load i8` and `zext` to `i64`, and writes one with `trunc` and `store i8`. Wasm uses `i32.load8_u` with `i64.extend_i32_u`, and `i32.wrap_i64` with `i32.store8`. Both backends use the same offsets, so the one runtime serves both unchanged.
4. **The layout is an ABI**: This RFC fixes the following, and changing them requires a new RFC: `len` at offset 0 and `cap` at offset 8, both `i64`; `data` at offset 16; the data block is contiguous, holds the value's bytes in its first `len` bytes, is not NUL-terminated, and is not scanned; `data` is null exactly when `cap` is 0; and the block does not move while the object holds it, because Boehm does not move objects, and only growth replaces `data`. Together with the layout of `str` (`{ byte_len, char_len, bytes }`, with the bytes at offset 16), every byte sequence in a program can be reached as a data pointer and a length without copying: `data` and `len` for `bytes`, and the object's address plus 16 and `byte_len` for `str`. This is what `RFC-0007` §4.16's future pointer-and-length boundary type needs (§4.13 #1).
5. **Type identifiers**: `sema` registers `bytes` as a predefined type, like `str`. Type identifiers never appear in emitted IR or wasm (only struct identifiers do), so adding one changes no existing output (§4.11 #4).

### 4.11 Lowering, runtime entry points, the two backends, and the zero-diff invariant

1. **`sema` and HIR**: `bytes` becomes `Type::Bytes`, a reference type that is not pointer-free, and `is_builtin_type` includes it (§4.14 #2). The checked forms are a bytes literal; indexing; index assignment, both as a plain assignment and as a target of an unpacking assignment, which share one target check and one store (§4.3 #3); slicing; iteration over `bytes`, one new iteration kind beside `list` and `str` that the `for` statement and all three comprehension forms use (§4.3 #5); `is` and `is not` between `bytes` operands (§4.1 #6), which reuse the existing reference comparison; the methods of §4.4 #1, in a method enumeration like the one for `str` and checked in its own module; `encode` and `byte_len` on `str`; `ord` and `chr`; `to_bits` and `from_bits`; and the standard call of §4.9 #1. Generic substitution handles `bytes` as it handles `str`. The exact HIR node names are left to the implementation.
2. **Runtime entry points** (`crates/runtime`, one source for both targets; lengths and indices are `i64`, and every other argument and result is a pointer unless stated otherwise):

| Symbol | Signature | Behavior |
|---|---|---|
| `ty_list_new` | `(1, 1, cap: i64) -> ptr` | Existing; makes an empty value for `bytes()` and `b""`. |
| `ty_list_grow` | `(b: ptr, 1, 1, needed: i64)` | Existing; growth (§4.4 #2). |
| `ty_bytes_from` | `(src: ptr, n: i64) -> ptr` | A new `bytes` holding a copy of `n` bytes at `src`: literals and `s.encode()`. |
| `ty_bytes_extend` | `(b: ptr, src: ptr, n: i64)` | `extend` (§4.4 #1). |
| `ty_bytes_find` | `(b: ptr, src: ptr, n: i64) -> i64` | `find`. |
| `ty_bytes_startswith`, `ty_bytes_endswith` | `(b: ptr, src: ptr, n: i64) -> i8` | `startswith`, `endswith`. |
| `ty_bytes_eq` | `(a: ptr, c: ptr) -> i8` | `==` (§4.8 #1). |
| `ty_bytes_concat` | `(a: ptr, c: ptr) -> ptr` | `+`. |
| `ty_bytes_slice` | `(b: ptr, start: i64, stop: i64) -> ptr` | Slicing (§4.3 #4). |
| `ty_bytes_decode` | `(b: ptr, out: ptr) -> ptr` | `decode`, with `int.parse`'s convention (`RFC-0004` §4.6 #3); the error is the static `str` `invalid UTF-8`. |
| `ty_bytes_decode_lossy` | `(b: ptr) -> ptr` | `decode_lossy`. |
| `ty_print_bytes` | `(b: ptr)` | Writes the text of §4.8 #2 to the current output, so `print` and the `repr` capture both work. |
| `ty_ord` | `(s: ptr) -> i64` | `ord` of a non-literal argument (§4.6 #1). |
| `ty_chr` | `(n: i64) -> ptr` | `chr` (§4.6 #2). |
| `ty_fs_read_bytes` | `(path: ptr, out: ptr) -> ptr` | §4.9 #4. |

   `len(b)`, `s.byte_len()`, indexing, index assignment, the fast path of `append`, `to_bits`, and `from_bits` are inline. A `str` argument is passed as the address 16 bytes past its start and its `byte_len` (§4.4 #3).
3. **Two backends, one behavior**: Every `bytes` operation is deterministic: no address, capacity, or hash is observable, and printing writes only ASCII. `ord`, `chr`, `encode`, `decode`, and `decode_lossy` depend only on their arguments. `to_bits` gives the same bits for the same `float` value (§4.7 #3); which value a floating-point expression produces is outside this RFC (§4.7 #5). `read_bytes` falls under `RFC-0006` §4.11's rule, which counts the files a program reads among its inputs, and under its permitted difference for missing host capabilities. This RFC adds no permitted difference, and `# wasm: skip` stays limited to memory and stack limits.
4. **Zero-diff invariant**: A program that compiled before this RFC and still compiles after it, and that uses none of these additions—no `bytes` type or value, bytes literal, `encode`, `byte_len`, call that resolves to the built-in `ord` or `chr`, `to_bits`, `from_bits`, or `read_bytes`—compiles to byte-identical LLVM IR and a byte-identical user wasm module. The programs that no longer compile are exactly the migration conflicts of §4.14 #2, which this invariant does not cover; in every other program, each name resolves as it did before. Runtime declarations and wasm imports are emitted only for the functions a program uses, and the wasm import order follows a fixed enumeration in which existing entries keep their relative order; `_start` does no new work; and type identifiers do not appear in the output (§4.10 #5). Only `libtyphoon_runtime.a` and `typhoon_rt.wasm` change. The implementation PR reports their sizes before and after, as `RFC-0006` §4.13 #2 does.
5. **Playground**: `web/main.js` adds `bytes` to `TYPHOON_TYPES`, `ord` and `chr` to `TYPHOON_BUILTINS`, and `b` beside `f` to the string-prefix pattern of the highlighter. The loader and the host interface do not change.

### 4.12 Cost, and the string work of milestone M4

1. **Compile time**: The lexer checks one more prefix, and `sema` gains one type and one method table. A program pays only for the features it uses. The budgets of `bench/compile_time.py` stay as they are; the implementation PR runs its `--check`.
2. **Run time**: Reading `b[i]` costs one unsigned comparison, a byte load, and a zero extension, as reading a `list<int>` element does, but loads one byte instead of eight. Writing costs one more unsigned comparison. `append` is inline until the buffer grows; `extend` copies its argument once, plus the existing bytes when the buffer grows; and `find` is a runtime search over the whole buffer (§4.4 #1). Programs that do not use `bytes` run the same code as before, so the Go-comparison benchmarks are unaffected. Whether LLVM removes the bounds check from a `for i in range(len(b))` loop, and how scanning, `extend` with `str` arguments, and `find` compare with Go's `[]byte` and `bytes.Buffer`, are measured during implementation (§7).
3. **Memory**: One byte per element, against eight for `list<int>`, plus a 24-byte header. Right after growing, a buffer uses more than half of its capacity (§4.4 #2). Every evaluation of a literal costs two allocations and a copy; `encode`, `decode`, slicing, and `+` each copy once. `read_bytes` peaks as `read_text` does (§4.9 #4).
4. **Milestone M4**: `docs/DESIGN.md` §8's M4 row includes optimizing the string runtime. This RFC makes `bytes` the only growable buffer that programs see. The M4 work is expected to stay inside the runtime and code generation—`join` writing directly into its result, concatenating several parts with one allocation, f-strings, and `print`—without a user-visible string builder and without changing the layout of `str`. A proposal for either needs its own RFC that explains why `bytes` does not suffice. Text is still assembled with `list<str>` and `join`, and bytes with `bytes`. The runtime keeps one implementation of validating bytes and copying them into a new `str` (§4.5 #2), which `decode` and any M4 fast path share.
5. **Size of the change**: A new built-in type through `sema` and both backends, a runtime module with unit tests, a lexer change, and golden cases; the same order of size as `RFC-0006`'s implementation.

### 4.13 Relationship to `RFC-0007` and `RFC-0008`

1. **`RFC-0007` (C FFI)**: `bytes` is not a boundary type in this RFC, so `bytes` in an `extern` signature reports `RFC-0007` §4.3 #1's diagnostic. The ABI of §4.10 #4 is what `RFC-0007` §4.16's future pointer-and-length type needs: such a parameter would pass `data` and `len` for a `bytes` argument, and the address 16 bytes past the start and `byte_len` for a `str`, without copying and valid only during the call. A mutable variant, for C functions such as `read` and `recv` that fill a caller's buffer, cannot be a pointer and a length alone (§4.9 #5): the compiled call would take the `bytes` object, make room with `ty_list_grow`, pass C the spare capacity between `len` and `cap`, and raise `len` by the count C reports. Which range C may write, and for how long the pointer stays valid, extends `RFC-0007` §4.7's rules for collector memory given to C and is left to a later FFI RFC. Neither variant needs a change to the layout. Whichever of this RFC's and `RFC-0007`'s implementations lands second adds the `tests/fail` case for `bytes` in an `extern` signature (§4.15 #2).
2. **`RFC-0008` (enums and `match`)**:
   - Integer literal patterns, including hexadecimal literals and `|` alternatives, match the `int` that `b[i]` yields, with one arm per line as `RFC-0008` §4.1 #3 requires (§3.4). Bytes literal patterns are not part of this RFC (§4.2 #5), and a `bytes` scrutinee can be matched only with `_` or a binding (`RFC-0008` §4.4 #1).
   - A `bytes` value in an enum payload occupies one `ptr` slot (`RFC-0008` §4.7 #3). An enum with a `bytes` payload can derive `Eq` and `Repr`, but not `Hash` or `Ord` (§4.8 #1).
   - `read_bytes` adds no `IoError` kind, so `RFC-0008` §4.5 #4's plan for `IoErrorKind` is unaffected.
   - `decode`'s error is a `str`. If a structured decoding error is ever needed, it will be a new method, so the signature of `decode` never changes.

### 4.14 New names, existing programs, and migration diagnostics

1. **`b"` and `b'`**: An identifier followed directly by a string literal is a syntax error today, because no production allows it, so no valid program changes meaning. `b "x"`, with a space, is still an identifier followed by a string.
2. **The type name `bytes`**: Previously ``cannot find type `bytes` in this scope``, now the built-in type. Built-in type names resolve before user types, so a user type named `bytes` could never be referred to. Declaring a struct, enum, or trait named `bytes` therefore reports ``the name `bytes` is reserved for the builtin type`` (label: `pick another name`), as `RFC-0004` §4.2 #1 does for `Result` (the check for an enum named `bytes` arrives with enums, §4.15 #2); a type parameter named `bytes` reports the existing ``the type parameter `bytes` would hide the builtin type `bytes` ``. An import that binds a type to the name `bytes`—a struct, enum, or trait, or an opaque built-in type such as `RFC-0006`'s `IoError`—as in `import geom.Point as bytes` or `import std.io.IoError as bytes`, is a conflict of the same kind: before this RFC, `x: bytes` meant the imported struct, and after it would silently mean the built-in type, while `bytes(n=1)` would still construct the struct. *(Update: That constructor example applies to the `geom.Point` import; `std.io.IoError` is an opaque built-in type and has no constructor.)* It reports ``the name `bytes` is reserved for the builtin type`` at the import (label: ``pick another name with `as` ``), as an import named after a built-in trait already does (`RFC-0005` §4.3 #1). An import that binds a module or a function under the name `bytes` remains allowed, because modules and functions live in value position, where §4.6 #4's order applies: a module alias named `bytes` is never a type, and `bytes.Point` still names an item of that module. Functions, constants, parameters, and locals named `bytes` remain allowed, as they are for `str` and `list`: in value position a local comes first, then the module namespace, then the built-in constructor (`RFC-0005` §4.3 #3). A user function named `bytes` is therefore called instead of the constructor, and a local or constant named `bytes` makes `bytes()` report the existing ``cannot call a value of type`` diagnostic.
3. **`ord` and `chr`**: Previously ``cannot find function `ord` in this scope``. Under §4.6 #4's order, a program that declares or imports its own `ord` or `chr` function keeps calling it, generic or not, and one that has a constant or module alias of that name gets an error at the call instead of the built-in. A program that called `ord` or `chr` without declaring it did not compile before, so no valid program changes meaning.
4. **New methods**: `s.encode()`, `s.byte_len()`, and `x.to_bits()` previously reported that the type has no such method, and `float.from_bits(...)` was an error as well, so no valid program changes meaning. With a local named `float` in scope, `float.from_bits(...)` keeps referring to that local (§4.7 #2). The help of ``` `str` has no method ``` lists `encode` and `byte_len`.
5. **`fs.read_bytes`**: Previously ``module `std.fs` has no item `read_bytes` ``.
6. **The corpus**: No `.ty` file in the repository declares or calls `bytes`, `ord`, or `chr`, or writes `b` directly before a quote, so no existing case changes.

### 4.15 Golden tests and verification

Every new golden case must run in CI on both backends. The harness (`crates/driver/tests/golden.rs`) reports a case whose `# milestone:` ranks above `CURRENT_MILESTONE` (`"M3"` today) as ignored, and CI does not set the `TYPHOON_MILESTONE` override, so tagging the new cases with this RFC's roadmap milestone, `H1`, would silently skip all of them. As in `RFC-0008` §4.11, an implementation PR tags every case it adds with the milestone that `CURRENT_MILESTONE` names when the PR lands, or raises `CURRENT_MILESTONE` in the same PR to the milestone its cases carry. The `H1` row of `docs/DESIGN.md` §8 still references this RFC (§4.17); the tag only decides enforcement.

Acceptance has two parts. In both, every case runs when it is added: natively, and for `tests/run` cases also on `wasmtime`, with the golden summary in CI reporting `0 ignored`. Neither part adds placeholder cases tagged with a later milestone for a feature that does not exist yet.

1. **This RFC's cases**, added by this RFC's implementation PR. They use neither `RFC-0007` nor `RFC-0008`—no `extern`, `enum`, or `match`—so they run whichever of those RFCs is implemented first:
   - **`tests/run`, literals**: every escape, `\x00` and `\xff`, single and double quotes, `b""`, and a literal evaluated in a loop and changed in each iteration, which shows that each evaluation is a new object.
   - **`tests/run`, empty values**: `b""` and `bytes()` printed, compared, sliced, extended with `b""` and with `""`, searched, decoded (`Ok("")`), and iterated, none of which reads through the null `data` (§4.10 #1).
   - **`tests/run`, indexing and assignment**: positive and negative indices; index assignment; unpacking assignment with `bytes` targets, including a swap (`b[0], b[1] = b[1], b[0]`), negative indices, and index expressions whose side effects print, which shows that the right-hand side is evaluated first and the targets then left to right (§4.3 #3).
   - **`tests/run`, slicing and identity**: slices with negative, clamped, omitted, and empty bounds; `b[:] == b` and `b[:] is not b`; an alias that sees `append` and `clear` through the other name and stays `is` the original; `is None` narrowing on `bytes | None` (§4.1 #6).
   - **`tests/run`, iteration**: `for v in b`, including a body that appends to `b` and one that clears it; list, set, and dict comprehensions over `bytes`, including a list comprehension with one `for` clause and no `if`, which takes the presized path (§4.3 #5).
   - **`tests/run`, methods**: `append`; `extend` with `bytes`, with `str` (including non-ASCII text), with itself, and with itself across a growth; `clear` followed by reuse; and `find`, `startswith`, and `endswith` with empty, ASCII, and non-ASCII needles of both types.
   - **`tests/run`, text**: `encode`, `byte_len`, `decode` and `decode_lossy` over valid text and over each kind of invalid sequence (a lone continuation byte, a truncated sequence, an overlong encoding, an encoded surrogate, a value above U+10FFFF), and `decode()?` in a function that returns `Result<str, str>`.
   - **`tests/run`, `ord`, `chr`, and names**: ASCII, two-, three-, and four-byte characters and the boundaries 0x7F, 0x80, and 0x10FFFF; a user function named `chr`, a generic user function named `ord`, and a function imported as `ord` (a directory case), each called instead of the built-in (§4.6 #4); a user function named `bytes` called instead of the constructor; and a module named `bytes` (`bytes.ty`, imported with `import bytes`) used as `bytes.f()` beside the built-in type `bytes` (§4.14 #2).
   - **`tests/run`, floats**: round trips that hold exactly—`to_bits` and `from_bits` of `1.0`, `-0.0`, both infinities, and the largest and smallest positive finite values, written as literals or built by `from_bits`—and, separately, NaNs whose bits `to_bits` normalizes to 0x7FF8000000000000: `0.0 / 0.0`, its negation, `float.from_bits(-1)`, and a signaling NaN from `float.from_bits(0x7FF0000000000001)`. No input involves a multiplication followed by an addition or subtraction, so contraction cannot change it (§4.7 #5).
   - **`tests/run`, traits and printing**: `print`, `repr`, `str`, f-strings, and containers; `==`, `!=`, and `+`; a struct with `@derive(Eq, Repr)` and a `bytes` field; `list<bytes>` equality; and `dict<str, bytes>`.
   - **`tests/run`, the collector**: many `bytes` values reachable only from a `list<bytes>` and a `dict<str, bytes>` while the program allocates enough to trigger several native collections, after which every byte is checked. The runtime's unit tests run on Rust's allocator, so only a golden case checks that the collector keeps data blocks alive through their headers. The case stays small enough for wasm, which never reclaims memory.
   - **`tests/run`, files** (directory cases with fixtures): `fs.read_bytes` of a fixture holding `0x00`, `0xFF`, invalid UTF-8, and a byte-order mark, compared with what `read_text` returns for a text fixture; an empty fixture; a missing file; the case directory itself (`.`); a path containing a NUL byte, which gives `not found` (§4.9 #3); and `?` in `main`, asserting the `error:` line with `# stderr-exact:`.
   - **Panics** (as `tests/run` cases with `# exit: 101` and `# stderr-exact:`): a read and a write out of range, including on an empty value; `b[i] = 256`; `append(-1)`; an unpacking assignment whose second target receives 256; `ord` of a non-literal string of length 0 and of length 2, and of a `const` of length 2 (§4.6 #1); and `chr` of -1, 0xD800, and 0x110000.
   - **`tests/fail`**: a non-ASCII character and `\u{...}` in a bytes literal; `bytes(16)` and `bytes<int>`; `dict<bytes, int>`, `set<bytes>`, and a tuple key containing `bytes`; `@derive(Eq, Hash)` and `@derive(Eq, Ord)` on a struct with a `bytes` field, each asserting the diagnostic that names the `bytes` field; `hash(b)`, `b < c`, and `sorted` over `list<bytes>`; `b + s`, `b == s`, and `let t: str = b`; `b is s` and `b is xs` with a `str` and a `list`; `b.append("x")` and `b.find(1)`; an unknown method; `ord("ab")` of a literal; `const C: int = ord("a")`; a constant named `ord` and a local named `ord` before a call of `ord(...)`; a struct and a trait named `bytes`; `import geom.Point as bytes` (a directory case) and `import std.io.IoError as bytes`, each reported at the import; and a format specification on `bytes`.
   - **Runtime unit tests**: the printed form of every byte value; `find` at the start, the end, overlapping, and absent; `extend` of a buffer with itself across growth; growth from capacity 0; `decode` and `decode_lossy` against the validator `RFC-0006` uses; `ord` and `chr` at every boundary; and the path check that precedes `host_open` (§4.9 #3).
   - **IR and WAT snapshots**: Existing snapshots show zero diff (§4.11 #4). New snapshots pin the inline element read (`load i8` and `zext`; `i32.load8_u`), the inline element write with its range check (`trunc` and `store i8`; `i32.store8`), a literal's constant, and the NaN normalization of `to_bits` (`fcmp uno` and `select`; `f64.ne` and `select`), which is inline and so is checked here rather than by runtime unit tests.
   - **Node.js smoke test**: `RFC-0006` §4.12 #6's test gains a program that reads a fixture holding `0x00`, `0xFF`, and an incomplete UTF-8 sequence with `read_bytes` and prints it, compared byte for byte with the native binary. The same program also runs through the loader without a `readFile` option, the playground's configuration, and must print `not found` for a path containing a NUL byte and `not supported on this host` for any other path (§4.9 #3).
   - **Benchmark**: A byte-scanning benchmark in the style of a lexer, with a Go counterpart, joins the Go-comparison suite. It reports the time of scanning by index, of appending one byte at a time, of `extend` with `str` arguments, and of repeated `find` on a growing buffer, together with the number of growths, the bytes allocated, and whether the bounds checks of the scanning loop were removed (§7).
2. **Integration cases**, added by whichever implementation lands second: for the `RFC-0008` cases, either this RFC's implementation PR or `RFC-0008`'s, and likewise for `RFC-0007`. The PR that lands second also implements the two diagnostics that need both features, which are part of this RFC's design but cannot exist before `match` and `enum` do (§4.2 #5, §4.14 #2):
   - **With `RFC-0008`**: §3.4 as a `tests/run` case; a `bytes` value in an enum payload, printed, compared, and matched; a `bytes` scrutinee matched with `_` and with a binding; and as `tests/fail` cases, `@derive(Eq, Hash)` on an enum with a `bytes` payload, asserting the diagnostic that names the payload field, a bytes literal in a pattern, and an enum named `bytes`.
   - **With `RFC-0007`**: as a `tests/fail` case, `bytes` in an `extern` signature (§4.13 #1).
3. **Gate**: For each of the PRs above, full CI (`fmt`, `clippy`, build, native and `wasmtime` golden tests), zero diff in existing IR and WAT snapshots, `web/build.sh`, `bench/compile_time.py --check`, and the Go-comparison benchmarks with no regression. The golden test binary's summary in CI must report `0 ignored`, so every case the PR adds runs natively and every `tests/run` case also runs on `wasmtime`.

### 4.16 Future possibilities

Each item below is additive: this RFC rejects the syntax or call it would use, or gives it no meaning, so adding it later breaks no program.

- **More methods**: `split`, `strip`, `replace`, `count`, `join`, `insert`, `pop`, `reverse`, `in` (of an `int` or of `bytes`), `find` with a start offset or an `int` argument, hexadecimal conversion, and ordering with `<`.
- **Sizing**: `bytes(n)` for n zero bytes, a capacity hint, or a `reserve` method; and a method that removes a prefix in place, which saves the allocation of `buf = buf[n:]`.
- **An immutable, hashable byte string**: A second type, under a name of its own, for `dict` keys and static constants (§6.1 Option A2), which would hash with the runtime's existing byte hash. Adding it does not change `bytes`.
- **Views**: A view type that refers to part of another buffer without copying, once escape analysis (M5) makes it worthwhile.
- **Patterns**: Bytes literal patterns (`b"GET"`) and constant patterns such as `ord("a")` in `match`.
- **Constant `ord` and `chr`**: Calls with a literal argument as constant expressions, so that `const NL: int = ord("\n")` is accepted (§4.6 #1).
- **Hexadecimal formatting**: A format specification such as `{n:x}` or a `hex()` built-in; until then, hexadecimal output is written by hand.
- **Faster file reads**: `read_bytes` reading directly into the data block of its result instead of a staging buffer, which lowers its peak memory and changes nothing observable.
- **One allocation for small values**: The header and the data block allocated together, with Boehm's typed allocation marking only the `data` word as a pointer.
- **The FFI**: The pointer-and-length boundary type of `RFC-0007` §4.16 and a mutable variant for C functions that fill buffers (§4.13 #1).
- **`+=`**: This RFC does not define compound assignment. The RFC that does decides whether `b += x` extends `b` in place, as Python's `bytearray` and `list` do; if it instead means `b = b + x`, every such statement copies the whole buffer, and builders keep using `extend`.

### 4.17 Superseded decisions and documentation updates

Upon acceptance, these sections are updated:

- **`docs/DESIGN.md` §3.4**: Simultaneous assignment (`a, b = b, a`) evaluates its right-hand side once and then handles its targets from left to right, as the implementation already does and §4.3 #3 relies on for `bytes` targets.
- **`docs/DESIGN.md` §3.5 and §3.7**: `for` over `bytes`; bytes literals and their escapes.
- **`docs/DESIGN.md` §3.6 and §3.10**: `is` and `is not` between `bytes` operands; comprehensions accept `bytes` beside `range`, `list<T>`, and `str`.
- **`docs/DESIGN.md` §4.1 and §4.2**: A `bytes` row, a mutable reference type. The `str` row's representation is corrected to `{byte_len, char_len, bytes}`; the `{ptr, len}` it shows predates the implementation.
- **`docs/DESIGN.md` §4.3**: Indexing and its panic, and the byte range check.
- **`docs/DESIGN.md` §4.6**: `ord`, `chr`, and `float.from_bits` beside the other built-ins; the methods of `bytes`; `encode` and `byte_len` on `str`; `to_bits` on `float`; and a `bytes` row in the table of printed forms.
- **`docs/DESIGN.md` §8**: The `H1` row references this RFC.
- **`docs/DESIGN.md` §9 #5**: `str` keeps no positional indexing; byte access goes through `encode()`, and `byte_len()` gives the byte length.
- **`RFC-0006`**: §4.4 #5 and §4.15 #1 (`read_bytes` and the byte-string type exist), §4.6 #1 (the single validating constructor also serves `decode` and `decode_lossy`), and §4.6 #3 (binary data can be read).
- **`RFC-0007` §4.16**: The `bytes` layout its pointer-and-length item anticipates is fixed by §4.10 #4.
- **README**: The language overview lists `bytes`, and the `H1` milestone row links this RFC.

## 5. Drawbacks

1. **Mutable only**: `bytes` is not hashable, so it is never a `dict` key or `set` element. A literal allocates on every evaluation. `encode` always copies. A cached file can be changed by any code that holds a reference to it. Python programmers may expect `b"x"` to be immutable.
2. **Two kinds of offsets**: `b.find` returns byte offsets and `s.find` code-point offsets, and both are `int`s, so using one to slice the other is a logic error that no type check catches.
3. **`int` elements**: Every write pays a range check, and the element type does not say that it holds a byte.
4. **Copying slices**: `buf = buf[n:]` copies the rest of the buffer each time a request is taken off the front. This is cheap for headers of a few kilobytes, but a program that consumes a large buffer in small steps does quadratic work until a method that removes a prefix in place exists (§4.16).
5. **A small first API**: Without `split`, `strip`, `replace`, `in`, ordering, or hexadecimal conversion, protocol code decodes regions into `str` first, and hexadecimal output is written by hand.
6. **NaN payloads**: `to_bits` cannot distinguish NaNs, so a NaN payload cannot round-trip through `from_bits` and `to_bits`.
7. **Escaped output only**: `print` always shows a literal; writing raw bytes to standard output waits for the next standard library RFC.
8. **Two allocations**: Every non-empty `bytes` value is a header plus a data block, which costs more than one allocation for many small values.
9. **Floating-point arithmetic is not made identical**: `to_bits` promises the same bits for the same value, but the two backends do not always compute the same value: the native backend may fuse a multiplication and an addition (`docs/DESIGN.md` §4.3) where WebAssembly rounds twice, and other operations, such as floating-point powers, run through different code (§4.7 #5). Such differences exist without this RFC and `print` already shows them; `to_bits` shows them as well. How fused multiply-add relates to `RFC-0006` §4.11's two-backend rule is left to a separate decision, and this RFC does not change it. *(Update: Resolved; see §4.7 #5.)*

## 6. Alternatives

§6.1–§6.2 correspond to the two review questions in §7 (with matching option codes `A1`–`A3` and `B1`–`B2`). §6.3–§6.11 record choices settled by this RFC (marked *Chosen*); they are not open questions unless reopened during review.

### 6.1 Type model

- **Option A1 (Recommended): One mutable `bytes`** under the name of the literal's type, with the sharing rules of `list` and of Python's `bytearray`. Its storage is contiguous and growable like that of Go's `[]byte` and Rust's `Vec<u8>`, although their assignment rules differ: assigning a Go slice copies its length and capacity, and assigning a Rust `Vec` moves it. *Strengths*: One new type to learn, to implement on both backends, and to implement again in a self-hosted compiler. It reuses the header, growth, and bounds checks of `list`, and it covers every planned use: request buffers, static files, JSON output, lexing, and IR output. *Trade-offs*: Not hashable, so it is never a `dict` key or `set` element; every literal evaluation allocates; `encode` must copy, because a mutable value cannot share memory with an immutable `str`; and a cached file can be changed through any reference (§5 #1).
- **Option A2: An immutable `bytes` plus a mutable `bytearray`**, as in Python. *Strengths*: `bytes` could share the layout of `str`, so literals would be static constants and a `str` could be viewed as `bytes` in O(1); immutable values could be `dict` keys, with a new key descriptor hashed by the runtime's existing byte hash; and cached files could not be changed by accident. *Trade-offs*: Two types with overlapping methods, conversions between them that copy, two printed forms, and two sets of runtime functions and tests, which a self-hosted compiler also implements twice: an estimated 40–60% more work for capabilities none of the planned uses needs. An immutable type can still be added later without changing `bytes` (§4.16).
- **Option A3: An immutable `bytes` plus a buffer type in the standard library** (such as `io.Buffer`). *Strengths*: The smallest core type. *Trade-offs*: The buffer, where the work happens, is a library object without indexing, slicing, or `for`, so request parsing and lexing call a method for every byte.

### 6.2 `str` arguments to `bytes` methods

- **Option B1 (Recommended): `extend`, `find`, `startswith`, and `endswith` accept `bytes` or `str`**, a `str` standing for its UTF-8 bytes (§4.4 #1). *Strengths*: Under A1, a `str` literal is the only byte constant that costs no allocation, so `buf.find("\r\n\r\n")` and a JSON writer's `out.extend(s)` make no temporary `bytes` value: `find` allocates nothing, and `extend` copies the text once into the buffer, plus the existing bytes when the buffer grows (§4.4 #1). It is an overload of built-in methods, as `len` accepts several types; no value changes type, and no implicit conversion exists anywhere else. *Trade-offs*: The parameter type `bytes | str` exists only for these four methods; readers must know that a `str` means its UTF-8 bytes; and the rule is "methods accept both, operators do not", since `b + s` and `b == s` stay errors.
- **Option B2: Accept only `bytes`**, adding methods such as `extend_str` where a `str` is needed. *Strengths*: Every parameter has exactly one type. *Trade-offs*: `buf.find(b"\r\n\r\n")` allocates on every call unless the program moves the literal out of its loop; `out.extend(s.encode())` copies twice unless `extend_str` exists; and the API has more names.

### 6.3 Element type (Chosen)

- **Option E1 *(Chosen)*: `int`** (§4.1 #2). *Strengths*: Arithmetic, comparisons, and patterns need no conversions: `b[i] - 0x30`, `b[i] == 0x0A`, and `RFC-0008`'s integer patterns on `b[i]` (§3.4). *Trade-offs*: A range check on every write, and a type that does not say "byte" (§5 #3).
- **Option E2: `u8`**. *Strengths*: The type states the range, and a store needs no check. *Trade-offs*: Requires fixed-width integers first, with literals typed by context and errors for mixed widths; `b[i] - 48` would wrap below zero under `docs/DESIGN.md` §4.3's wrapping arithmetic; and every comparison with an `int` needs a conversion.
- **Option E3: `int` with truncating writes**. *Strengths*: No panic. *Trade-offs*: An implicit numeric conversion that hides bugs, which `docs/DESIGN.md` §4.3 and `RFC-0007` §4.3 #5 rule out.

### 6.4 Slices: copies or views (Chosen)

- **Option S1 *(Chosen)*: Slices copy** (§4.3 #4), as in Python. *Strengths*: The result is independent of its source, and no object keeps another alive. *Trade-offs*: O(n) per slice, and consuming a buffer from the front copies the rest each time (§5 #4).
- **Option S2: Go-style slices**: a value holding a pointer, a length, and a capacity into a shared block. *Strengths*: O(1) slices. *Trade-offs*: Aliasing that surprises—appending to a slice can overwrite its parent's bytes—and a value type that differs from every other container.
- **Option S3: View objects** that refer to their parent. *Strengths*: O(1) slices without aliasing surprises on append. *Trade-offs*: A small view keeps a large parent alive, and it adds a type whose benefit appears mainly with escape analysis (M5); it remains possible later (§4.16).

### 6.5 Decoding errors (Chosen)

- **Option D1 *(Chosen)*: `Result<str, str>` with the fixed message `invalid UTF-8`** (§4.5 #2). *Strengths*: The same shape as `int.parse` and `float.parse`, and failure allocates nothing. *Trade-offs*: The error does not say where decoding failed.
- **Option D2: `IoError`**. *Strengths*: The error type that file reading already returns. *Trade-offs*: Its messages are `read <subject>: <reason>`, and decoding in memory is not input or output.
- **Option D3: A new `Utf8Error` type**. *Strengths*: Room for an offset later. *Trade-offs*: A type for one kind of error; a structured error can come later as a new method (§4.13 #2).
- **Option D4: Panic**. *Strengths*: No `Result` to handle. *Trade-offs*: Invalid input is not a bug in the program, so it must be recoverable (`RFC-0004`).

### 6.6 Byte access on `str` (Chosen)

- **Option T1 *(Chosen)*: Only `s.byte_len()`**, and `encode()` once to scan (§4.5 #4–#5). *Strengths*: `docs/DESIGN.md` §9 #5's position on `str` stays intact, and the cheap query that HTTP responses need is O(1). *Trade-offs*: Scanning a `str` by bytes costs one copy.
- **Option T2: `s[i]` returns a byte**, as in Go. *Strengths*: No copy. *Trade-offs*: Contradicts `len(s)` and slicing, which count code points.
- **Option T3: `s.as_bytes()` returning a view**. *Strengths*: No copy. *Trade-offs*: Only possible with an immutable byte type (§6.1 Option A2).

### 6.7 `ord` and `chr` (Chosen)

- **Option O1 *(Chosen)*: Built-in functions that panic on invalid arguments** (§4.6). *Strengths*: Python's names and behavior; invalid arguments are bugs, like an index out of range. *Trade-offs*: Two more global built-in names, which user definitions can shadow (§4.14 #3).
- **Option O2: Return `Result`**. *Strengths*: No panic. *Trade-offs*: Every call handles an error that a correct program never produces.
- **Option O3: Methods** (such as `s.code_point()` and `int.to_char(n)`). *Strengths*: No new global names. *Trade-offs*: Unfamiliar to Python programmers.

### 6.8 Float bits and NaN (Chosen)

- **Option F1 *(Chosen)*: `x.to_bits()` normalizing every NaN, and `float.from_bits(n)` unchanged** (§4.7). *Strengths*: The same value has the same bits on both backends and on every processor; the names follow Rust's `to_bits` and `from_bits` and the existing `float.parse`. *Trade-offs*: NaN payloads cannot round-trip (§5 #6), and arithmetic that computes different values on the two backends stays visible (§4.7 #5).
- **Option F2: Raw bits**. *Strengths*: Exact. *Trade-offs*: Exposes the NaN differences between x86-64, arm64, and WebAssembly that §4.7 #3 describes, so a NaN, which prints as `nan` everywhere, would show different bits on different backends and processors.
- **Option F3: Functions in a math module**. *Strengths*: Keeps `float` free of methods. *Trade-offs*: No such module exists yet, and the pair belongs with `float.parse`.

### 6.9 Printed form (Chosen)

- **Option P1 *(Chosen)*: An ASCII `b"..."` literal everywhere** (§4.8 #2). *Strengths*: Never writes invalid UTF-8 to standard output, which the playground and the Node.js loader decode as text; the text is a valid literal. *Trade-offs*: A program cannot write raw bytes until the next standard library RFC (§5 #7).
- **Option P2: Raw bytes at top level, like `str`**. *Strengths*: Direct binary output. *Trade-offs*: Can produce invalid UTF-8 on standard output; raw output belongs with the write functions of the next RFC.
- **Option P3: Python's `b'...'`**. *Strengths*: Matches Python exactly. *Trade-offs*: Typhoon's container form of `str` always uses `"`.

### 6.10 Literal contents (Chosen)

- **Option L1 *(Chosen)*: ASCII source characters, with `\xNN` as one byte** (§4.2), as in Python and Rust. *Strengths*: Every byte above 0x7F is visible in the source. *Trade-offs*: Text must be written as escapes or produced with `"...".encode()`.
- **Option L2: Non-ASCII characters as their UTF-8 bytes**. *Strengths*: Shorter for text. *Trade-offs*: The same source can mean bytes or text depending on the prefix, and `\xNN` would sit beside characters that span several bytes.
- **Option L3: `\u{...}` as its UTF-8 bytes**. *Strengths*: Convenient. *Trade-offs*: Mixes text into binary literals; `"\u{...}".encode()` covers it.

### 6.11 Scope of file I/O and smaller choices (Chosen)

- **File I/O**: `read_bytes` belongs in this RFC (§4.9) because it needs no host change and static files need it, while writing, raw output, standard error, and reading standard input as bytes are designed together in the next standard library RFC (§4.9 #5). Putting all of them here would mix the byte type with new host imports and file-creation rules; putting none here would leave `bytes` without a way to read binary data.
- **`bytes()` takes no arguments** (§4.1 #3): Python's `bytes(n)` makes n zero bytes, which reads ambiguously beside a capacity; both forms remain possible later (§4.16).
- **`find` returns `-1`** when nothing is found, as `str.find` does.
- **Capacity never shrinks** (§4.4 #2), which suits a buffer reused across requests.
- **Reserving the type name `bytes`** (§4.14 #2), for declarations and for imports that bind a type, as `Result` is reserved, because a user type with that name could never be referred to.
- **`is` for `bytes` only** (§4.1 #6): identity is meaningful for a mutable buffer, and it reuses the comparison struct instances already have. Extending `is` to `str`, `list`, `dict`, and `set` would change the rules of those types, which is beyond this RFC.

## 7. Unresolved questions

All questions below were resolved on 2026-12-13 (see §8; trade-offs in §6):

1. **Type model (§6.1)**: **A1 (Recommended)** one mutable, growable `bytes` with the sharing rules of `list` vs. **A2** an immutable, hashable `bytes` plus a mutable `bytearray`, as in Python vs. **A3** an immutable `bytes` plus a buffer type in the standard library?
2. **`str` arguments to `bytes` methods (§6.2)**: **B1 (Recommended)** `extend`, `find`, `startswith`, and `endswith` accept `bytes` or `str`, a `str` standing for its UTF-8 bytes vs. **B2** they accept only `bytes`, with methods such as `extend_str` added where a `str` is needed?

**To verify during implementation.** The following points have not been measured yet. The implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail:

- Whether LLVM removes the bounds check from `for i in range(len(b))` loops, and how scanning by index, appending one byte at a time, `extend` with `str` arguments, and repeated `find` on a growing buffer compare with Go's `[]byte` and `bytes.Buffer`, with the number of growths and the bytes allocated, using the benchmark of §4.15 #1.
- Whether a minimum capacity of 4 is too small for appending one byte at a time, compared with a larger minimum such as 64, in the same benchmark (§4.4 #2).
- Whether reading tens of megabytes with `read_bytes` makes the native collector print its warning about repeated allocation of very large blocks to standard error, and how that interacts with `# stderr-exact:` cases; to be tried with a 64 MB file.
- The bits that `0.0 / 0.0` actually produces natively on x86-64 and arm64, under `wasmtime`, and under V8, confirming that the golden case of §4.15 #1 exercises the normalization of §4.7 #3.
- That a fixture holding `0x00`, `0xFF`, and incomplete UTF-8 passes unchanged from Node.js's `readFileSync` through `host_read` (§4.15 #1).
- The size growth of `libtyphoon_runtime.a`, `typhoon_rt.wasm`, and a native hello-world binary (§4.11 #4).
- Whether the division of labor in §4.12 #4 still holds once the M4 string work is planned in detail.

## 8. Decision record

| Field | Value |
|---|---|
| **Date** | 2026-12-13 |
| **Status** | Accepted |
| **Outcome** | Accepted with the recommended option for both questions: (1) one mutable, growable `bytes` with the sharing rules of `list` (§6.1 Option A1); (2) `extend`, `find`, `startswith`, and `endswith` accept `bytes` or `str`, a `str` standing for its UTF-8 bytes (§6.2 Option B1). The choices recorded in §6.3–§6.11 stand as written. |
| **Decision rationale** | The project maintainer approved the design with the recommended options for both questions. The points listed under *To verify during implementation* in §7 remain open: the implementation PR reports them, and a result that contradicts this RFC reopens the corresponding detail. |
