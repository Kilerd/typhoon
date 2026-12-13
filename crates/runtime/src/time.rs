//! Wall and monotonic clocks (`std.time`, RFC-0010 §4.7, §4.12 #3).
//!
//! Clock `0` is the wall clock (nanoseconds since 1970-01-01 00:00:00 UTC);
//! clock `1` is the monotonic clock. Both backends perform the nanosecond-to-
//! second conversion in [`ns_to_secs`], so identical readings produce identical
//! `float` values.

#[cfg(target_arch = "wasm32")]
#[link(wasm_import_module = "env")]
unsafe extern "C" {
    fn host_clock(clock: i32) -> i64;
}

/// Converts a nanosecond reading to seconds as `float`: round the `i64` to the
/// nearest `f64`, then divide by `1e9` with round-to-nearest (RFC-0010 §4.7 #2).
pub(crate) fn ns_to_secs(ns: i64) -> f64 {
    (ns as f64) / 1_000_000_000.0
}

/// Reads clock `0` (`CLOCK_REALTIME`) or `1` (`CLOCK_MONOTONIC`) in nanoseconds
/// without heap allocation (RFC-0010 §4.7 #5).
#[cfg(unix)]
fn read_clock_ns(clock: i32) -> i64 {
    let clock_id = if clock == 0 {
        libc::CLOCK_REALTIME
    } else {
        libc::CLOCK_MONOTONIC
    };
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `ts` is a valid writable `timespec` and `clock_id` is a valid
    // POSIX clock constant (`CLOCK_REALTIME` or `CLOCK_MONOTONIC`).
    let rc = unsafe { libc::clock_gettime(clock_id, &mut ts) };
    if rc != 0 {
        return 0;
    }
    // `tv_sec`/`tv_nsec` are `i64` on 64-bit Unix and narrower on 32-bit Unix.
    #[allow(clippy::useless_conversion)]
    let sec = i64::from(ts.tv_sec);
    #[allow(clippy::useless_conversion)]
    let nsec = i64::from(ts.tv_nsec);
    sec.wrapping_mul(1_000_000_000).wrapping_add(nsec)
}

/// Non-Unix native fallback using Rust's `SystemTime` and `Instant`.
#[cfg(all(not(unix), not(target_arch = "wasm32")))]
fn read_clock_ns(clock: i32) -> i64 {
    use std::sync::OnceLock;
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    if clock == 0 {
        match SystemTime::now().duration_since(UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i64,
            Err(e) => -(e.duration().as_nanos() as i64),
        }
    } else {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed().as_nanos() as i64
    }
}

/// Reads clock `0` or `1` from the wasm host (RFC-0010 §4.13 #1).
#[cfg(target_arch = "wasm32")]
fn read_clock_ns(clock: i32) -> i64 {
    // SAFETY: `host_clock` takes clock selector `0` or `1` and returns signed
    // nanoseconds as `i64`.
    unsafe { host_clock(clock) }
}

/// `std.time.time_ns()` (clock `0`) and `std.time.monotonic_ns()` (clock `1`).
#[unsafe(no_mangle)]
pub extern "C" fn ty_time_ns(clock: i32) -> i64 {
    read_clock_ns(clock)
}

/// `std.time.time()` (clock `0`) and `std.time.monotonic()` (clock `1`).
#[unsafe(no_mangle)]
pub extern "C" fn ty_time_secs(clock: i32) -> f64 {
    ns_to_secs(read_clock_ns(clock))
}

#[cfg(test)]
#[path = "time_tests.rs"]
mod tests;
