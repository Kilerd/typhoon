# fasta

The Benchmarks Game DNA sequence generator. Prints three FASTA sections wrapped at 60
characters per line:

1. `>ONE Homo sapiens alu`: the fixed 287-character ALU sequence repeated for `2 * N`
   nucleotides.
2. `>TWO IUB ambiguity codes`: `3 * N` nucleotides sampled from the 15-symbol IUB table
   (`a, c, g, t` plus 11 ambiguity codes) via cumulative probabilities.
3. `>THREE Homo sapiens frequency`: `5 * N` nucleotides sampled from the 4-symbol Homo
   sapiens frequency table via cumulative probabilities.

Sections TWO and THREE share one linear congruential generator (`IM = 139968`,
`IA = 3877`, `IC = 29573`, initial seed `42`, returning `float(last) / 139968.0`), the
same generator that drives `k_nucleotide`.

- Parameters: `N = 10000000` (100 M nucleotides total: 20 M ALU, 30 M IUB, 50 M Homo
  sapiens; `101,666,745` bytes / ~97 MiB of stdout across 1,666,671 lines).
- Why `N = 10000000`: the canonical Benchmarks Game size (`N = 25000000`) emits ~254 MB
  of stdout and takes ~2.5 s in Go. Because `bench/run.py` captures stdout in memory on
  every run to compare Go and Typhoon byte-for-byte, `N = 10000000` scales the runtime
  to ~1.0 s for Go on x86-64 (long enough that startup noise is negligible) while
  keeping the in-memory stdout buffer under 100 MiB.
- Expected output (`101,666,745` bytes, SHA-256
  `1c84026d475985c73cc113a3c94ec7fcb377bf97b5825ce38db341773cbfe44c`):

  First lines:

  ```
  >ONE Homo sapiens alu
  GGCCGGGCGCGGTGGCTCACGCCTGTAATCCCAGCACTTTGGGAGGCCGAGGCGGGCGGA
  TCACCTGAGGTCAGGAGTTCGAGACCAGCCTGGCCAACATGGTGAAACCCCGTCTCTACT
  ```

  Last lines:

  ```
  gctgcgttcaacccccttgctcgaatatccaactcgaaaagacagccttttggtgtccgg
  aacaaatcagttacttcttttctgatgttaattctctgtggtcagatacagaccaaaaac
  tccgcggatttaccatcctc
  ```

- Go baseline: **1.000-1.010 s** (two `--runs 9` interleaved runs, x86-64 Linux,
  go1.27.1; spread `0.995-1.027 s`).
- Target: `<= 1.0x` Go (M4, DESIGN section 2).

## What is being compared

Both implementations run the same single-threaded algorithm (no goroutines, no FFI):
the same `alu + alu` slice loop in section ONE, the same LCG and linear-scan cumulative
`pick` over 60-character lines in sections TWO and THREE, and the same 64 KiB buffered
line-oriented stdout (`bufio.NewWriterSize(os.Stdout, 64*1024)` in Go vs Typhoon's
internal 64 KiB `BufWriter` behind `print`).

The difference is in how each language assembles a 60-character random line:

- **Go** fills a reusable 61-byte `[]byte` line buffer (60 nucleotides plus `\n`) and
  writes it directly to `bufio.Writer`.
- **Typhoon** does not have a mutable byte buffer yet, so it writes idiomatic code that
  fills a reusable 60-element `list<str>` of one-character strings, joins it with
  `"".join(line)`, and prints the line with `print(...)`.

That difference is deliberate: `fasta` is the M4 string-runtime benchmark, specifically
intended to measure `str` slicing (section ONE), `"".join(...)`, and line-oriented
`print(...)` against idiomatic single-threaded Go.

## Baseline

Two consecutive `./run.sh --only fasta --runs 9` runs on x86-64 Linux (`go1.27.1`) gave
**1.22x** (`go 1.010 s`, `typhoon 1.234 s`) and **1.23x** (`go 1.000 s`, `typhoon 1.226 s`),
with byte-for-byte identical output. A CPU profile puts ~25% of Typhoon's runtime in
`ty_str_join` (two temporary Rust `Vec` allocations plus a second copy into the GC
string) and ~3% in separate `ty_print_str` / `ty_print_end` locks — the M4 string-runtime
work targets those hot paths to reach `<= 1.0x`.
