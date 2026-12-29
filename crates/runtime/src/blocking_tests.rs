//! Unit tests of the standard-stream write policy (RFC-0010 §4.2 #9).

#[test]
fn write_stream_policy_handles_partial_eintr_eagain_zero_other_and_epipe() {
    use super::{StreamWriteError, write_stream_with};

    // 1. One byte at a time with EINTR and EAGAIN interleaved writes everything.
    let mut out = Vec::new();
    let mut step = 0usize;
    let mut waits = 0usize;
    let mut pipes = 0usize;
    write_stream_with(
        b"abcd",
        |chunk| {
            step += 1;
            match step {
                1 => Err(StreamWriteError::Interrupted),
                2 => Err(StreamWriteError::WouldBlock),
                _ => {
                    out.push(chunk[0]);
                    Ok(1)
                }
            }
        },
        || {
            waits += 1;
            true
        },
        || pipes += 1,
    );
    assert_eq!(out, b"abcd");
    assert_eq!(waits, 1);
    assert_eq!(pipes, 0);

    // 2. Zero-byte write (no progress) discards the rest and continues.
    let mut out = Vec::new();
    let mut calls = 0usize;
    write_stream_with(
        b"hello",
        |chunk| {
            calls += 1;
            if calls == 1 {
                out.extend_from_slice(&chunk[..2]);
                Ok(2)
            } else {
                Ok(0)
            }
        },
        || true,
        || panic!("unexpected EPIPE"),
    );
    assert_eq!(out, b"he");
    assert_eq!(calls, 2);

    // 3. Other error discards the rest and continues.
    let mut out = Vec::new();
    let mut calls = 0usize;
    write_stream_with(
        b"hello",
        |chunk| {
            calls += 1;
            if calls == 1 {
                out.extend_from_slice(&chunk[..1]);
                Ok(1)
            } else {
                Err(StreamWriteError::Other)
            }
        },
        || true,
        || panic!("unexpected EPIPE"),
    );
    assert_eq!(out, b"h");
    assert_eq!(calls, 2);

    // 4. EPIPE invokes the broken-pipe callback and stops.
    let mut broken = false;
    let mut calls = 0usize;
    write_stream_with(
        b"hello",
        |_| {
            calls += 1;
            Err(StreamWriteError::BrokenPipe)
        },
        || true,
        || broken = true,
    );
    assert!(broken);
    assert_eq!(calls, 1);
}

#[cfg(unix)]
#[test]
fn raw_write_with_clamps_each_call_to_max_chunk_and_macos_ceiling_is_c_int_max_minus_one() {
    use super::{MAX_WRITE_CHUNK, max_write_chunk, raw_write_with};

    assert_eq!(max_write_chunk(true), (libc::c_int::MAX - 1) as usize);
    assert_eq!(max_write_chunk(false), isize::MAX as usize);
    #[cfg(target_os = "macos")]
    assert_eq!(MAX_WRITE_CHUNK, (libc::c_int::MAX - 1) as usize);
    #[cfg(not(target_os = "macos"))]
    assert_eq!(MAX_WRITE_CHUNK, isize::MAX as usize);

    let mut seen_len = 0usize;
    let res = raw_write_with(b"abcdefghij", 3, |_ptr, len| {
        seen_len = len;
        len as isize
    });
    assert_eq!(res, Ok(3));
    assert_eq!(seen_len, 3);
}

#[cfg(unix)]
#[test]
fn a_broken_pipe_ends_the_process_unless_that_is_turned_off() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let ends_process = AtomicBool::new(true);
    let mut ended = 0;
    super::on_broken_pipe(&ends_process, || ended += 1);
    assert_eq!(ended, 1);
    ends_process.store(false, Ordering::Relaxed);
    super::on_broken_pipe(&ends_process, || ended += 1);
    assert_eq!(ended, 1);

    // The process-wide switch is on: nothing but `typhoon lsp` turns it off.
    assert!(super::BROKEN_PIPE_ENDS_PROCESS.load(Ordering::Relaxed));
}
