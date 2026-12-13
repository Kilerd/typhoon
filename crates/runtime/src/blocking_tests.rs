//! Unit tests of the non-blocking stream helpers.

use std::io::{self, Write};

use super::Blocking;

/// A writer whose first `stalls` calls fail with `WouldBlock` or
/// `Interrupted`, alternately, and which then accepts at most four bytes per
/// write.
struct Stalling {
    stalls: usize,
    written: Vec<u8>,
}

impl Stalling {
    fn stall(&mut self) -> Option<io::Error> {
        if self.stalls == 0 {
            return None;
        }
        self.stalls -= 1;
        Some(if self.stalls.is_multiple_of(2) {
            io::ErrorKind::WouldBlock.into()
        } else {
            io::ErrorKind::Interrupted.into()
        })
    }
}

impl Write for Stalling {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if let Some(err) = self.stall() {
            return Err(err);
        }
        let n = data.len().min(4);
        self.written.extend_from_slice(&data[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stall().map_or(Ok(()), Err)
    }
}

#[cfg(unix)]
#[test]
fn a_stalled_write_waits_and_loses_nothing() {
    // Descriptor 1 of the test process is writable, so `poll` returns at once.
    let mut out = Blocking::new(
        1,
        Stalling {
            stalls: 5,
            written: Vec::new(),
        },
    );
    out.write_all(b"prompt? and more").unwrap();
    out.inner.stalls = 3;
    out.flush().unwrap();
    assert_eq!(out.inner.written, b"prompt? and more");
}

#[test]
fn other_write_errors_pass_through() {
    struct Broken;
    impl Write for Broken {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::BrokenPipe.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let err = Blocking::new(1, Broken).write(b"x").unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);
}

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
