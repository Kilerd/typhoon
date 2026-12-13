# mandelbrot

Escape-time iteration over a `W x H` grid covering x in [-2, 1] and y in [-1, 1],
counting the points that never satisfy `x*x + y*y > 4.0` within `MAX_ITER` iterations.
Pure scalar float64: no allocation, no calls, a short data-dependent inner loop.

- Parameters: `W = H = 9000`, `MAX_ITER = 50` (81e6 points, up to 4.05e9 iterations).
- Expected output: `21467455`
- Go baseline: **1.514 s** (median of 5, Apple M4, go1.27.1; measured before disabling arm64 FMA contraction).
- Typhoon emits plain IEEE-754 operations without FMA contraction (DESIGN section 4.3).
  In `main.go`, every multiply feeding an add/subtract is wrapped in an explicit
  `float64(...)` conversion (per the Go spec) so Go does not fuse into arm64 FMA either
  (local variables alone still fused on arm64 and printed `21467454`, one point different
  from unfused IEEE-754 `21467455`). On x86-64, Go does not fuse by default so both
  output and timings are unaffected.
