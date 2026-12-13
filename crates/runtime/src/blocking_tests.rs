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
