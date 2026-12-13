# bytes_scan

Lexer-style byte scanning and growable buffer benchmark (RFC-0009 §4.15, §7).

Exercises four workloads in one deterministic program:

1. **Index scan** (`for i in range(len(buf))`): classifies ASCII tokens across
   ~490 KiB of synthetic JSON/HTTP bytes repeated 600 times (~295 MB scanned).
2. **Byte-at-a-time `append`**: builds 20,000 fresh buffers of 4,096 bytes each
   from capacity 0 (81.9 M appends).
3. **`extend` with `str` arguments**: serializes 100 HTTP-style header blocks
   into a reused buffer (`clear` + `extend`) for 10,000 rounds (~105 MB copied).
4. **Repeated `find` on a growing buffer**: appends 32-byte header lines up to
   a `\r\n\r\n` delimiter, calling `find("\r\n\r\n")` after every append and
   copying the remaining tail for 20,000 frames.

## What is being compared

Both implementations run the same single-threaded algorithm and data structures
(DESIGN §7.2): Typhoon's mutable `bytes` buffer (`append`, `extend` with `str`,
`clear`, `find`, slicing) against Go's `[]byte` (`append`, `buf[:0]`,
`bytes.Index`, explicit tail copy to match copying slice semantics).
