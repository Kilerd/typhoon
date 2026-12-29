# bench — typhoon vs Go

Every benchmark is one directory holding two implementations of the *same* algorithm
with the *same* loop structure: `main.ty` (typhoon) and `main.go` (Go). Both print the
same bytes, so the runner can diff their stdout; a ratio computed from two programs
that disagree is meaningless (DESIGN section 7.2).

The Go toolchain used for the baseline is pinned in [`GO_VERSION`](GO_VERSION)
(`go1.27.1`); update it and the numbers below together.

The current numbers are under [Self-hosted results](#self-hosted-results) and
[Compile time](#compile-time). The two tables after them, measured on an Apple M4 in
the days of the Rust compiler, are kept for comparison.

## Running

```sh
./run.sh                        # build + time everything, print the Markdown table
./run.sh --only nbody --runs 9  # one benchmark, 9 timed runs
./run.sh --no-typhoon           # Go baselines only (what you get before M1 lands)
./run.sh --json results.json    # also dump the raw timings
```

`run.sh` is a one-line wrapper around `run.py` (Python 3 standard library only, so the
`python3` that ships with macOS is enough). Useful options:

| option | meaning |
|---|---|
| `--runs N` | timed runs per binary, median reported (default 5; after one untimed warm-up per binary, each round interleaves Go and Typhoon and alternates which runs first) |
| `--only NAME` | restrict to one benchmark, repeatable |
| `--typhoon PATH` | compiler to use; default `target/release/typhoon` |
| `--no-typhoon` | skip typhoon even if a compiler is present |
| `--go PATH` | Go toolchain to use; default the one on `$PATH` |
| `--tolerance F` | slack on every target before deciding PASS/FAIL, e.g. `0.05` for 1.05x |
| `--json FILE` | dump machine, versions, every run and the ratios |

### Measurement method

For each benchmark, `run.py` builds both `go_bin` and `ty_bin` first, runs one untimed
warm-up of each binary (Go then Typhoon, checking exit status and capturing reference
stdout), and then runs `--runs` interleaved rounds:

- Even rounds (`0, 2, 4, ...`) time Go first, then Typhoon.
- Odd rounds (`1, 3, 5, ...`) time Typhoon first, then Go.

With an odd `--runs` (such as the default 5 or 9), Go runs first in one more round than
Typhoon. Interleaving keeps both binaries in the same time window so transient host load
or frequency drift hits both equally; alternating the order reduces systematic ordering
bias. Stdout is redirected to a temporary file during the timed run so Python pipe reads
are excluded from the wall-clock time, then compared byte-for-byte after the timer stops
(for determinism across runs and between Go and Typhoon). The summary table reports the
median wall-clock time for each side, their min-max spread (`spread go / ty (s)`), and
the `typhoon / go` median ratio. With `--no-typhoon`, only Go runs.

Each Go program is built with `go build -o go_bin ./main.go` and each typhoon program
with `typhoon build -O2 main.ty -o ty_bin`, from inside the benchmark directory. Both
binaries are git-ignored. The runner exits non-zero if any ratio exceeds its target or
if the two implementations disagree on stdout — but only when typhoon actually ran;
with Go baselines alone there is nothing to pass or fail.

Build the runtime and the compiler first, from the root of the repository. `run.sh` then
finds `target/release/typhoon`, and the compiler finds the runtime next to itself:

```sh
cargo build --release --locked -p typhoon-runtime
python3 .github/scripts/bootstrap.py --seed --skip-golden
cp /tmp/typhoon-bootstrap/stage2 target/release/typhoon
```

Use `--no-typhoon` to just refresh the Go baselines.

Both scripts print the version of the compiler and the start of its SHA-256, and put
them in the JSON: a checkout from before the Rust compiler was removed may still hold
one at `target/release/typhoon`, and its version is `0.1.0` as well. The code for this
is in `host.py`, and `python3 host_test.py` tests it.

`bench/go.mod` exists only so `go vet ./...` works inside a benchmark directory; the Go
programs import nothing outside the standard library (`fmt` and `math`, plus `sort` and
`strings` in `k_nucleotide`, `bufio`, `os` and `strings` in `fasta`, and `bytes` in
`bytes_scan`).

## Benchmarks

| benchmark | what it measures | parameters | expected output | target (DESIGN section 2) |
|---|---|---|---|---|
| `fib` | recursion / call overhead | `N = 44` | `701408733` | <= 1.0x Go (M1) |
| `loops` | integer loop codegen, `%` by a constant, wrapping i64 accumulator | `N = M = 60000` | `9256937139` | <= 1.0x Go (M1) |
| `mandelbrot` | scalar float loops with an early exit | `W = H = 9000`, `MAX_ITER = 50` | `21467455` | <= 1.0x Go (M1) |
| `nbody` | float arithmetic, `** 0.5`, long straight-line loop body | `N = 50000000`, `dt = 0.01` | `-0.169075164` / `-0.169059907` | <= 1.0x Go (M1) |
| `binary_trees` | allocator and GC: 202M two-pointer `struct` nodes, nullable references | `MIN_DEPTH = 4`, `MAX_DEPTH = 18`, `SCALE = 3` | 10 lines, from `stretch tree of depth 19 check: 1048575` to `long lived tree of depth 18 check: 524287` | <= 2.0x Go (M2, Boehm phase) -> <= 1.0x (M5) |
| `fannkuch` | `list<int>` indexing and in-place swaps in tight loops | `N = 11` | `556355` / `Pfannkuchen(11) = 51` | <= 1.0x Go (M2) |
| `spectral_norm` | `list<float>` sequential reads, float divide, multiply-add | `N = 6650`, `ITERATIONS = 10` | `1.274224153` | <= 1.0x Go (M1 target, needs M2 lists) |
| `k_nucleotide` | `str` slicing and a `dict<str, int>`: 52.5M k-mer lookups over a generated fasta sequence | `N = 1500000` (7.5M nucleotides) | 27 lines, from `A 30.298` to `53	GGTATTTTAATTTATAGT` | <= 1.5x Go (M3) -> <= 1.0x (M4) |
| `fasta` | `str` slicing, `"".join` over 60-char lines, and 64 KiB buffered line-oriented stdout | `N = 10000000` (100M nucleotides, ~97 MiB stdout) | 1,666,671 lines (`101,666,745` bytes, SHA-256 `1c84026d...`) | <= 1.0x Go (M4) |
| `bytes_scan` | `bytes` index scan, byte `append`, `extend(str)`, and repeated `find` | `SCAN_LINES = 8192`, `SCAN_ROUNDS = 600`, `APPEND_BUFS = 20000`, `APPEND_LEN = 4096`, `EXTEND_ROUNDS = 10000`, `FIND_FRAMES = 20000` | `488789 22622799000 86906800 103820000 11820000` | <= 1.0x Go (RFC-0009) |

Sizes for the first eight rows were chosen so Go takes 1-3 s on Apple M4 (see the Go
baseline table below); `fasta` was sized for ~1.0-1.5 s on x86-64 Linux (`go1.27.1`)
while keeping stdout under 100 MiB (see `fasta/README.md`). On x86-64 Linux, `fasta`
already lands at `0.86x-0.90x` without any string-runtime optimization: aligning Go
from a `[]byte` buffer (`1.000-1.010 s`, ratio `1.22x-1.23x`) to the DESIGN section
7.2-equivalent `[]string` + `strings.Join` slowed Go to `1.334-1.369 s`, while Typhoon
moved only ~3% (`1.226-1.234 s` to `1.183-1.196 s`, likely from file vs pipe stdout).
See each benchmark's own `README.md` for details.

`binary_trees`, `fannkuch` and `spectral_norm` are the M2 benchmarks. DESIGN section 2
lists `spectral-norm` as an M1 float target, but it needs `list<float>` (an n-element
vector multiplied by an implicit matrix), so it lands with M2 and keeps its `<= 1.0x`
target; `nbody` and `mandelbrot` carried the float target until then. `binary_trees` needs `struct` and
nullable references, `fannkuch` needs `list<int>` and `tuple`.

## Self-hosted results

The compiler of this repository, compiled by itself: `stage2` of
`bootstrap.py --seed`. The first table is from commit `579b4579` (`typhoon 0.1.0`), before
any of the work on allocation in M5; [the current one](#with-the-allocation-fast-path)
follows it.

- machine: x86-64, AMD EPYC (Turin, Zen 5), a KVM guest with 96 vCPUs that other
  workloads share; the container may use 32 CPUs and 48 GiB and was never throttled
- system: Debian 13, Linux 7.0, `go1.27.1 linux/amd64`, clang 19.1.7, Boehm GC 8.2.8
- `./run.sh --runs 7`, four whole runs of the suite; medians over all 28 timed runs per
  side, 2026-12-28

| benchmark | go (s) | typhoon (s) | spread go / ty (s) | ratio ty/go | target | result |
|---|---|---|---|---|---|---|
| `fib` | 2.230 | 1.199 | 2.213-2.564 / 1.175-1.458 | 0.54x | <= 1.0x | PASS |
| `loops` | 2.896 | 2.137 | 2.879-2.946 / 2.113-2.240 | 0.74x | <= 1.0x | PASS |
| `mandelbrot` | 2.313 | 2.266 | 2.298-2.356 / 2.252-2.314 | 0.98x | <= 1.0x | PASS |
| `nbody` | 2.091 | 1.280 | 2.079-2.186 / 1.272-1.325 | 0.61x | <= 1.0x | PASS |
| `binary_trees` | 3.638 | 2.410 | 2.818-5.030 / 2.354-2.713 | 0.66x | <= 2.0x | PASS |
| `fannkuch` | 1.852 | 1.793 | 1.826-1.939 / 1.772-1.819 | 0.97x | <= 1.0x | PASS |
| `spectral_norm` | 1.499 | 1.462 | 1.486-1.591 / 1.454-1.507 | 0.98x | <= 1.0x | PASS |
| `k_nucleotide` | 1.369 | 0.708 | 1.299-1.519 / 0.698-0.752 | 0.52x | <= 1.0x | PASS |
| `fasta` | 1.322 | 1.150 | 1.276-1.577 / 1.136-1.221 | 0.87x | <= 1.0x | PASS |
| `bytes_scan` | 0.424 | 0.392 | 0.404-0.641 / 0.374-0.436 | 0.92x | <= 1.0x | PASS |

In each of the four runs of the suite, the ratio of the medians is within the target for
every benchmark, and every output is byte for byte that of Go. What to keep in mind when
reading the table:

- `mandelbrot`, `fannkuch` and `spectral_norm` pass by 2-3% only, which the noise of a
  busier machine can turn into a failure.
- The ratio of `binary_trees` was between 0.57x and 0.87x in the four runs, mostly
  because the Go time varies: Go collects on several cores (about 8 s of CPU time for
  3-4 s), Typhoon runs on one. The ratio does not depend on having many cores, though.
  Medians of 5 runs with the CPU affinity limited:

  | CPUs | go (s) | typhoon (s) | ratio ty/go |
  |---:|---:|---:|---:|
  | 32 | 3.766 | 2.411 | 0.64x |
  | 4 | 3.235 | 2.403 | 0.74x |
  | 2 | 3.586 | 2.394 | 0.67x |
  | 1 | 3.716 | 2.366 | 0.64x |

  This already meets the `<= 1.0x` that M5 asks for, on this machine. It is a comparison
  at default settings: with `GOGC=400` Go needs 2.37 s, as much as Typhoon.

### With the allocation fast path

The compiler has since got allocator attributes, a lower `GC_free_space_divisor` and a
fast path for objects of a fixed size (DESIGN section 5.2). These are the results of the
compiler at commit `16f6e618` (`typhoon 0.2.0`), on the machine above with the same clang
and Boehm GC: one run of the suite with `--runs 7`, 2026-12-29.

| benchmark | go (s) | typhoon (s) | spread go / ty (s) | ratio ty/go | target | result |
|---|---|---|---|---|---|---|
| `fib` | 2.235 | 1.229 | 2.213-2.321 / 1.207-1.239 | 0.55x | <= 1.0x | PASS |
| `loops` | 2.897 | 2.137 | 2.886-2.940 / 2.130-2.168 | 0.74x | <= 1.0x | PASS |
| `mandelbrot` | 2.306 | 2.255 | 2.302-2.369 / 2.250-2.264 | 0.98x | <= 1.0x | PASS |
| `nbody` | 2.085 | 1.274 | 2.080-2.141 / 1.273-1.312 | 0.61x | <= 1.0x | PASS |
| `binary_trees` | 4.358 | 1.642 | 3.709-4.693 / 1.628-1.667 | 0.38x | <= 2.0x | PASS |
| `fannkuch` | 1.879 | 1.798 | 1.850-1.929 / 1.791-1.841 | 0.96x | <= 1.0x | PASS |
| `spectral_norm` | 1.486 | 1.466 | 1.472-1.555 / 1.460-1.478 | 0.99x | <= 1.0x | PASS |
| `k_nucleotide` | 1.387 | 0.702 | 1.334-1.435 / 0.698-0.739 | 0.51x | <= 1.0x | PASS |
| `fasta` | 1.310 | 1.137 | 1.286-1.596 / 1.115-1.142 | 0.87x | <= 1.0x | PASS |
| `bytes_scan` | 0.463 | 0.396 | 0.419-0.511 / 0.364-0.407 | 0.86x | <= 1.0x | PASS |

The ratio of `binary_trees` still moves with the time of Go, which was longer in this run
than in the next one. What each step did to it, on that machine as well: medians of
7 runs that took turns, with Go at 3.51 s.

| compiler | typhoon (s) | ratio ty/go | peak RSS |
|---|---:|---:|---:|
| `2f86c43b`, before all three | 2.32 | 0.66x | 65 MiB |
| `0a2de835`, allocator attributes and `GC_free_space_divisor=1` | 2.01 | 0.57x | 116 MiB |
| `6ca19892`, the fast path as well | 1.68 | 0.48x | 38 MiB |

### On GitHub runners, x86-64 and arm64

The `Benchmarks` workflow at commit `6ca19892` ([run 52321682374](https://github.com/Kilerd/typhoon/actions/runs/52321682374)),
`--runs 7`, 2026-12-28. Both are virtual machines with 4 CPUs on shared hosts:

- x86-64 (`ubuntu-latest`): Intel Xeon 6975P-C, on AWS
- arm64 (`ubuntu-24.04-arm`): on Azure; the system does not name the CPU

| benchmark | x86-64 go (s) | typhoon (s) | ratio | arm64 go (s) | typhoon (s) | ratio | target |
|---|---:|---:|---:|---:|---:|---:|---|
| `fib` | 2.712 | 1.663 | 0.61x | 2.323 | 1.206 | 0.52x | <= 1.0x |
| `loops` | 2.509 | 2.899 | 1.16x (FAIL) | 2.954 | 2.909 | 0.98x | <= 1.0x |
| `mandelbrot` | 2.766 | 2.721 | 0.98x | 3.593 | 3.491 | 0.97x | <= 1.0x |
| `nbody` | 4.628 | 1.516 | 0.33x | 3.511 | 2.001 | 0.57x | <= 1.0x |
| `binary_trees` | 3.372 | 2.387 | 0.71x | 3.321 | 1.886 | 0.57x | <= 2.0x |
| `fannkuch` | 2.195 | 2.224 | 1.01x (FAIL) | 1.738 | 1.677 | 0.96x | <= 1.0x |
| `spectral_norm` | 1.841 | 1.841 | 1.00x | 1.306 | 1.711 | 1.31x (FAIL) | <= 1.0x |
| `k_nucleotide` | 2.078 | 1.024 | 0.49x | 1.738 | 0.864 | 0.50x | <= 1.0x |
| `fasta` | 1.632 | 1.514 | 0.93x | 1.791 | 1.241 | 0.69x | <= 1.0x |
| `bytes_scan` | 0.489 | 0.455 | 0.93x | 0.411 | 0.385 | 0.94x | <= 1.0x |

- arm64 meets 9 of 10 targets, and this x86-64 machine 8 of 10. A miss fails the run of the
  workflow, which is started by hand and blocks nothing.
- `binary_trees` meets the `<= 1.0x` of M5 on all three machines, by a margin that differs a
  lot: 0.38x to 0.48x on the EPYC, 0.71x on the Xeon and 0.57x on arm64.
- `loops` is at 1.16x on this Xeon and at 0.74x on the EPYC, with the same code. `fannkuch`
  misses by 1% there and passes by 4% on the EPYC.
- `spectral_norm` at 1.31x on arm64 is a real gap: both sides vary by less than 0.3%. Go
  fuses `a*b + c` there and typhoon does not (see [Notes](#notes)); how much of the gap
  that explains has not been measured.

## Compile time

`compile_time.py` times `typhoon build` instead of the binaries it produces:
one warm-up build and five timed builds per program at `-O0` and `-O2`, the
median split into frontend+IR and clang+link, next to a warm-cache `go build`
of the matching Go program where there is one.

```sh
python3 compile_time.py --check    # exit non-zero on a miss
```

| case | program | `-O0` budget | `-O2` budget |
|---|---|---:|---:|
| `traits` | `examples/traits.ty` | 300 ms | 800 ms |
| `k_nucleotide` | `k_nucleotide/main.ty` | 500 ms | 1500 ms |
| `nbody` | `nbody/main.ty` | 500 ms | 1500 ms |
| `prototype` | `examples/prototype/main.ty` and its five modules | 500 ms | 1500 ms |

`--check` also fails when a binary links `libgc` dynamically (`readelf -d` or `ldd` on
Linux, `otool -L` on macOS): the collector must be linked in statically.

On the machine of the [self-hosted results](#self-hosted-results), `--runs 9`:

| case | opt | frontend+IR (ms) | clang+link (ms) | total (ms) | go build (ms) | budget (ms) | result |
|---|---|---:|---:|---:|---:|---:|---|
| `traits` | `-O0` | 0.7 | 101.0 | 103.1 | - | <= 300 | PASS |
| `traits` | `-O2` | 0.7 | 101.9 | 104.7 | - | <= 800 | PASS |
| `k_nucleotide` | `-O0` | 0.7 | 94.3 | 96.5 | 122.1 | <= 500 | PASS |
| `k_nucleotide` | `-O2` | 0.7 | 111.6 | 114.0 | 122.1 | <= 1500 | PASS |
| `nbody` | `-O0` | 1.3 | 98.2 | 101.0 | 130.1 | <= 500 | PASS |
| `nbody` | `-O2` | 1.3 | 106.7 | 109.4 | 130.1 | <= 1500 | PASS |
| `prototype` | `-O0` | 3.8 | 102.1 | 107.5 | - | <= 500 | PASS |
| `prototype` | `-O2` | 4.0 | 247.1 | 253.7 | - | <= 1500 | PASS |

Every budget is met. `frontend+IR` is the compiler itself, which is Typhoon code;
`clang+link` is what `clang` takes to compile the IR and to link. Measured apart from
these builds, linking alone took 74 ms, for `traits` as for `prototype`. For the small
programs that is most of `clang+link`, so `-O0` saves them little. For `prototype` at
`-O2` it is not: compiling its IR took 162 ms.

On the GitHub runners of the run [above](#on-github-runners-x86-64-and-arm64), `--runs 7`:

- arm64 meets all 8 budgets, with `traits` at `-O0` in 123.9 ms and `prototype` at `-O2` in
  291.8 ms.
- The x86-64 one meets 7 of 8. `traits` at `-O0` takes 351.3 ms, over its 300 ms: 349.0 ms of
  that is `clang+link`, about three times as long as on the other two machines, and the
  compiler itself takes 0.8 ms. For machines like this one, CI checks the budgets with
  `--tolerance 1.0`.

## Go baseline

Historical, Apple M4. Measured with `./run.sh --runs 5 --no-typhoon` on:

- machine: `arm64` / Apple M4 (`uname -m` = `arm64`,
  `sysctl -n machdep.cpu.brand_string` = `Apple M4`), macOS 26.3 (Darwin 25.3.0)
- Go: `go1.27.1 darwin/arm64` (Homebrew, `/opt/homebrew/opt/go/bin/go`)

| benchmark | go (s), median of 5 | runs (s) |
|---|---|---|
| `fib` | **1.438** | 1.460, 1.438, 1.457, 1.432, 1.436 |
| `loops` | **1.513** | 1.508, 1.519, 1.511, 1.513, 1.516 |
| `mandelbrot` | **1.514** | 1.509, 1.510, 1.514, 1.515, 1.525 |
| `nbody` | **1.288** | 1.284, 1.289, 1.284, 1.339, 1.288 |
| `binary_trees` | **1.499** | 1.499, 1.491, 1.507, 1.497, 1.504 |
| `fannkuch` | **1.480** | 1.482, 1.477, 1.480, 1.477, 1.480 |
| `spectral_norm` | **1.510** | 1.510, 1.513, 1.509, 1.510, 1.507 |

Run-to-run spread is well under 1% for the loop benchmarks and ~4% for `fib`, so a
regression of more than a few percent is real. Note that the `<= 1.0x` target is a
knife edge: timing two identical binaries against each other on a laptop still lands
anywhere in 0.98x-1.02x, which is what `--tolerance` is for in CI.

## M2 results

Historical, Apple M4. Measured in `bench/` with
`./run.sh --runs 7 --typhoon ../target/release/typhoon` on the same machine, with the Rust
compiler of the time:

| benchmark | go (s) | typhoon (s) | ratio ty/go | target | result |
|---|---|---|---|---|---|
| `fib` | 1.476 | 1.212 | 0.82x | <= 1.0x | PASS |
| `loops` | 1.599 | 1.669 | 1.04x | <= 1.0x | FAIL |
| `mandelbrot` | 1.528 | 1.507 | 0.99x | <= 1.0x | PASS |
| `nbody` | 1.323 | 0.897 | 0.68x | <= 1.0x | PASS |
| `binary_trees` | 1.567 | 1.667 | 1.06x | <= 2.0x | PASS |
| `fannkuch` | 1.549 | 1.540 | 0.99x | <= 1.0x | PASS |
| `spectral_norm` | 1.588 | 1.291 | 0.81x | <= 1.0x | PASS |

`loops` is the one row that misses its target, and it has missed it since M1: the
emitted IR is what `clang -O2` produces for the identical C loop, which is itself no
faster than Go's, so this is an LLVM-versus-`gc` codegen difference rather than a
lowering defect. It is tracked, not fixed.

`binary_trees` lands well inside its `<= 2.0x` Boehm-phase target. The explanation at the
time assumed that a node of typhoon takes two words in the heap, against two words and a
header in Go, and that escape analysis would hold the line in M5, when the target
tightens to `<= 1.0x`. Neither held for typhoon: Boehm GC pads a block by one byte when
interior pointers count, which turned the 16 bytes of a node into 32, and every node
escapes into its tree, which leaves escape analysis nothing to put on the stack. Since
then a node gets a block of 16 bytes from a free list of the fast path for fixed sizes;
where that is off, as in the GC pressure mode, the block comes from `GC_malloc_kind` and
may be padded as before.

`fannkuch` needed two codegen changes to reach parity, both now in
`compiler/codegen/data_list.ty`: the emitter attaches TBAA metadata that separates a
list's `{len, cap, data}` header from its element buffer (without it LLVM must assume
`xs[i] = v` might overwrite the header, and re-loads `len` and `data` on every
iteration), and the bounds check puts the negative-index `+ len` fix-up in a cold
block so the fast path is the single unsigned compare Go also emits.

## Notes

- `main.ty` and `main.go` must stay algorithmically identical. If you change a
  parameter, change it in both, re-measure, and update the tables above.
- Every `main.ty` compiles and its stdout matches its `main.go` byte for byte; the
  runner checks that on every run, so a divergence fails the suite rather than
  quietly producing a meaningless ratio.
- `binary_trees` carries a `SCALE` constant on top of the classic tree count because
  that count is a pure power of two and `MAX_DEPTH` alone jumps from 1.00 s to 2.33 s
  on this machine; see `binary_trees/README.md` for how to get back to the canonical
  parameters.
- Floating-point FMA contraction: Typhoon emits plain IEEE-754 operations without FMA
  contraction on all targets so native and WebAssembly backends produce byte-identical
  results (DESIGN section 4.3). On arm64, Go fuses `a*b + c` by default, so the Go
  `mandelbrot` baseline wraps multiplies feeding add/subtract in explicit `float64(...)`
  conversions (per the Go spec) so the Go comparison program does not rely on FMA
  contraction and computes the exact same unfused arithmetic (`21467455`) as Typhoon.
  Interleaved arm64 measurements (`macos-latest`, Apple M1 Virtual, `go1.27.1`,
  `--runs 9` x2) show Typhoon `mandelbrot` at **1.08x / 1.04x** against the original
  FMA-fused Go program (`21467454`) and **1.00x / 1.04x** against the unfused Go
  baseline (`21467455`). On x86-64, Go does not fuse multiply-add by default, so x86-64
  output (`21467455`) and timings are unaffected. `nbody` and `spectral_norm` are left
  in their canonical form: their printed 9 decimals already match byte for byte on arm64
  even while Go contracts FMA there (though Go still performs fewer instructions on
  `nbody` on arm64).
- Binary size of unified `float ** float`: linking pure-Rust `libm::pow` into
  `typhoon-runtime` adds `+772 B` (+0.62%) to `typhoon_rt.wasm` (`124,428 B` ->
  `125,200 B`), while native linking (currently without `--gc-sections` / `-dead_strip`)
  adds `+94,224 B` (+7.5%) to stripped `examples/hello.ty` on x86-64 (`+279 KB`
  unstripped) and `+103,360 B` (+8.4%) on arm64 (`+131 KB` unstripped).
- `nbody` needs `d2 ** 0.5` to become a hardware `fsqrt`, not a libm `pow` call.
- `loops` relies on `% 7` being strength-reduced to a multiply/shift; if the ratio is
  ~10x, look at the division lowering first.
- RFC-0009 `bytes` measurements (x86-64 Linux, `go1.27.1`, `--runs 7` interleaved median):
  - `bytes_scan` lands at **0.84x** Go (`0.374 s` vs `0.443 s`, PASS). Per-phase breakdown:
    index scan `273.6 ms` vs `239.5 ms` (`1.14x`), byte `append` `58.8 ms` vs `76.0 ms`
    (`0.77x`), `extend(str)` `10.4 ms` vs `6.6 ms` (`1.59x`), repeated `find` `39.1 ms` vs
    `37.1 ms` (`1.05x`).
  - LLVM `-O2` bounds-check elimination: `for i in range(len(b))` eliminates all `@ty_panic`
    bounds checks, hoists `b.data` out of the loop via TBAA (`list.header` vs `list.data`),
    and 8x-unrolls the byte scan loop.
  - Minimum capacity (`MIN_CAP = 4` vs `64`): byte-at-a-time `append` measures `58.6 ms` vs
    `58.7 ms` (`1.00x`, 11 vs 7 growths, `8,188` vs `8,128` B/buf) on 20k x 4,096 B buffers
    and `14.4 ms` vs `14.5 ms` (`1.01x`, 5 vs 1 growths, `124` vs `64` B/buf) on 200k x 48 B
    buffers, so keeping shared `MIN_CAP = 4` avoids small-buffer waste at no speed cost.
  - Large `std.fs.read_bytes`: reading a 64 MiB binary file natively prints
    `67108864 0 255 66` with 0 bytes on stderr (no Boehm GC large-block warnings).
  - NaN bit normalization: raw `0.0 / 0.0` yields `0xfff8000000000000` on x86-64 native,
    Node.js/V8 JS, and Node.js/V8 wasm; `to_bits()` normalizes all NaNs to
    `0x7ff8000000000000` identically across native, `wasmtime`, and Node.js/V8.
  - Node.js binary `read_bytes`: a fixture containing `0x00`, `0xFF`, and incomplete UTF-8
    passes unchanged from `fs.readFileSync` through `host_read`, matching native output byte
    for byte.
  - Binary size impact (release build, and a `.wasm` optimised for size): `libtyphoon_runtime.a`
    `+96,976 B` (`+0.37%`), `typhoon_rt.wasm` `+4,776 B` (`+3.80%`), native `hello` binary
    unchanged (`-4,592 B`), with byte-identical LLVM IR and user `.wasm` for programs that do
    not use `bytes`.
