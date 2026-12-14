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
