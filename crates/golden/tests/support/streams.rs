//! What a program writes to its pipes, as the tests read it: with a limit to
//! every wait, and no error taken for the end.

use std::io::{self, BufRead, BufReader, Read};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use libtest_mimic::Trial;

/// What a program writes to a pipe, as a thread of its own reads it, line by
/// line; an empty one is the end of the stream. An error is not the end: the
/// test that comes to it fails.
pub(super) struct Lines(mpsc::Receiver<io::Result<Vec<u8>>>);

/// Starts to read the lines of `stream`.
pub(super) fn spawn_line_reader(stream: impl Read + Send + 'static) -> Lines {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stream);
        loop {
            let mut line = Vec::new();
            let read = reader.read_until(b'\n', &mut line).map(|_| line);
            let more = read.as_ref().is_ok_and(|line| !line.is_empty());
            if tx.send(read).is_err() || !more {
                break;
            }
        }
    });
    Lines(rx)
}

impl Lines {
    /// The next line, or `None` once `deadline` has passed, even if there are
    /// lines left by then.
    fn next(&self, deadline: Instant) -> Option<Vec<u8>> {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        match self.0.recv_timeout(left) {
            Ok(line) => Some(line.expect("read a line")),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => panic!("the stream has already ended"),
        }
    }

    /// The next line, if it is already there.
    pub(super) fn try_next(&self) -> Option<String> {
        let line = self.0.try_recv().ok()?;
        Some(text(line.expect("read a line")))
    }

    /// Whether a line with `part` comes within `timeout`, no matter how many
    /// others do.
    pub(super) fn find(&self, part: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while let Some(line) = self.next(deadline) {
            if line.is_empty() {
                return false;
            }
            if text(line).contains(part) {
                return true;
            }
        }
        false
    }

    /// Everything up to the end of the stream, which comes within `timeout`.
    pub(super) fn rest(&self, timeout: Duration) -> Vec<u8> {
        let deadline = Instant::now() + timeout;
        let mut bytes = Vec::new();
        loop {
            let line = self
                .next(deadline)
                .expect("timed out waiting for the end of the stream");
            if line.is_empty() {
                return bytes;
            }
            bytes.extend(line);
        }
    }

    /// The stream ends within `timeout`, and there is nothing before that.
    pub(super) fn assert_end(&self, timeout: Duration) {
        let rest = self.rest(timeout);
        assert!(
            rest.is_empty(),
            "unexpected output: {}",
            rest.escape_ascii()
        );
    }
}

/// `line` as text, which it must be.
pub(super) fn text(line: Vec<u8>) -> String {
    String::from_utf8(line).unwrap_or_else(|err| {
        panic!("not UTF-8: {}", err.as_bytes().escape_ascii());
    })
}

/// Receives one line from `lines` within `timeout`, panicking with `label` when
/// there is none.
pub(super) fn recv_line(lines: &Lines, timeout: Duration, label: &str) -> String {
    let line = lines
        .next(Instant::now() + timeout)
        .unwrap_or_else(|| panic!("timed out waiting for `{label}`"));
    assert!(!line.is_empty(), "the stream ended before `{label}`");
    text(line)
}

/// Reads `stream` to its end on a thread of its own.
pub(super) fn read_to_end(
    mut stream: impl Read + Send + 'static,
) -> mpsc::Receiver<io::Result<Vec<u8>>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = stream.read_to_end(&mut bytes).map(|_| bytes);
        // A test that has failed since does not wait for it.
        let _ = tx.send(read);
    });
    rx
}

/// Checks that what the tests read is all that there is, and that they give up
/// in time.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        Trial::test("harness/streams/ends", || {
            streams_end_only_at_their_end();
            Ok(())
        }),
        Trial::test("harness/streams/deadline", || {
            other_lines_do_not_move_the_deadline();
            Ok(())
        }),
    ]
}

/// A stream that fails where these bytes end.
struct Broken(&'static [u8]);

impl Read for Broken {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Ok(0) => Err(io::Error::other("broken")),
            read => read,
        }
    }
}

fn streams_end_only_at_their_end() {
    let limit = Duration::from_secs(10);
    let lines = |lines: Lines| -> Vec<Option<Vec<u8>>> { lines.0.iter().map(Result::ok).collect() };
    let line = |line: &[u8]| Some(line.to_vec());

    let whole = &b"one\n\xff\ntw"[..];
    assert_eq!(
        lines(spawn_line_reader(whole)),
        [line(b"one\n"), line(b"\xff\n"), line(b"tw"), line(b"")]
    );
    assert_eq!(spawn_line_reader(whole).rest(limit), whole);
    let read = read_to_end(whole).recv_timeout(limit).expect("in time");
    assert_eq!(read.expect("no error"), whole);

    let broken = Broken(b"one\ntw");
    assert_eq!(lines(spawn_line_reader(broken)), [line(b"one\n"), None]);
    let read = read_to_end(Broken(b"one\ntw")).recv_timeout(limit);
    read.expect("in time").expect_err("an error is not the end");
}

fn other_lines_do_not_move_the_deadline() {
    let limit = Duration::from_secs(10);
    let (tx, rx) = mpsc::sync_channel(4);
    let lines = Lines(rx);
    for line in ["one\n", "two\n", "three\n", ""] {
        tx.send(Ok(line.into())).expect("send a line");
    }
    assert!(
        !lines.find("one", Duration::ZERO),
        "read after the deadline"
    );
    assert!(lines.find("two", limit));
    assert!(!lines.find("four", limit), "at the end");

    // There is always another one, for longer than the test waits.
    let start = Instant::now();
    std::thread::spawn(
        move || {
            while start.elapsed() < limit && tx.send(Ok(b"noise\n".into())).is_ok() {}
        },
    );
    assert!(!lines.find("two", Duration::from_millis(50)));
    assert!(start.elapsed() < limit / 2, "too late");
}
