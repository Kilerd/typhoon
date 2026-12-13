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
  of stdout (~3.4 s in Go). Because `bench/run.py` redirects each run's stdout to a
  temporary file and streams chunked byte-for-byte comparisons (O(1) RAM, ~97 MiB
  temporary file per active reference/run), `N = 10000000` puts Go at ~1.3–1.4 s on
  x86-64 (long enough that startup noise is negligible) while keeping temporary I/O
  moderate.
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

- Go baseline: **1.334-1.369 s** (two `--runs 9` interleaved runs, x86-64 Linux,
  go1.27.1; spread `1.303-1.446 s`).
- Target: `<= 1.0x` Go (M4, DESIGN section 2).

## What is being compared

Both implementations run the same single-threaded algorithm and data structures (no
goroutines, no FFI, DESIGN section 7.2):

- **Section ONE**: both build `alu + alu` and slice 60-character lines out of it.
- **Sections TWO and THREE**: both share the same LCG and linear-scan cumulative `pick`,
  fill a reusable 60-element list/slice of one-letter strings (`list<str>` in Typhoon,
  `[]string` in Go, matching the `k_nucleotide` precedent), join the line with
  `"".join(line)` / `strings.Join(line, "")`, and write whole lines through a 64 KiB
  buffered stdout writer (`print` in Typhoon, `bufio.NewWriterSize(os.Stdout, 64*1024)`
  in Go).

## Baseline

Two consecutive `./run.sh --only fasta --runs 9` runs on x86-64 Linux (`go1.27.1`) gave
**0.90x** (`go 1.334 s`, `typhoon 1.196 s`) and **0.86x** (`go 1.369 s`, `typhoon 1.183 s`),
with byte-for-byte identical output. Note that `fasta` already lands at `<= 1.0x` here
without any string-runtime optimization: switching the Go baseline from a `[]byte` line
buffer (`1.000-1.010 s`, ratio `1.22x-1.23x`) to the DESIGN section 7.2-equivalent
`[]string` + `strings.Join` slowed Go to `1.334-1.369 s` (+33%), while Typhoon only
moved from `1.226-1.234 s` to `1.183-1.196 s` (-3%, likely from redirecting stdout to a
file instead of a pipe). Even so, a CPU profile still puts ~25% of Typhoon's runtime in
`ty_str_join` (two temporary Rust `Vec` allocations plus a second copy into the GC
string) and ~3% in separate `ty_print_str` / `ty_print_end` locks — cheap string-runtime
wins that further improve headroom.
