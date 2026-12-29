//! Unit tests of the frames of `typhoon lsp`. Every system call is a function
//! the test passes in, so nothing here touches the descriptors of the process.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::{c_int, c_short};
use std::io;
use std::time::{Duration, Instant};

use super::{
    Frame, FrameReader, MAX_BODY_BYTES, MAX_HEADER_BYTES, READ_CHUNK, body_length, take_stdout,
    wait_ready, write_frame_with,
};
use crate::blocking::{POLLIN, StreamWriteError};

/// What one `read` finds.
enum Step {
    Bytes(Vec<u8>),
    Fails(c_int),
}

/// An input that gives one step per `read`, and then ends.
struct Input {
    steps: VecDeque<Step>,
    reads: usize,
    waits: usize,
}

impl Input {
    fn new(steps: Vec<Step>) -> Input {
        Input {
            steps: steps.into(),
            reads: 0,
            waits: 0,
        }
    }

    /// `data`, in pieces of `size` bytes.
    fn pieces(data: &[u8], size: usize) -> Input {
        Input::new(
            data.chunks(size)
                .map(|piece| Step::Bytes(piece.to_vec()))
                .collect(),
        )
    }

    fn read(&mut self, chunk: &mut [u8]) -> io::Result<usize> {
        self.reads += 1;
        match self.steps.pop_front() {
            None => Ok(0),
            Some(Step::Fails(errno)) => Err(io::Error::from_raw_os_error(errno)),
            Some(Step::Bytes(mut bytes)) => {
                let n = bytes.len().min(chunk.len());
                chunk[..n].copy_from_slice(&bytes[..n]);
                let rest = bytes.split_off(n);
                if !rest.is_empty() {
                    self.steps.push_front(Step::Bytes(rest));
                }
                Ok(n)
            }
        }
    }

    fn next(&mut self, frames: &mut FrameReader) -> Frame {
        let input = RefCell::new(self);
        frames.next(
            |chunk| input.borrow_mut().read(chunk),
            || {
                input.borrow_mut().waits += 1;
                Ok(())
            },
        )
    }

    /// Every frame up to the one that ends the input.
    fn all(&mut self) -> Vec<Frame> {
        let mut frames = FrameReader::new();
        let mut out = Vec::new();
        loop {
            let frame = self.next(&mut frames);
            let last = matches!(frame, Frame::Eof | Frame::Fatal(_));
            out.push(frame);
            if last {
                return out;
            }
        }
    }
}

fn framed(body: &[u8]) -> Vec<u8> {
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

fn message(body: &[u8]) -> Frame {
    Frame::Message(body.to_vec())
}

fn fatal(why: &str) -> Frame {
    Frame::Fatal(why.to_owned())
}

const HALF: &str = "the input ended inside a message";
const TOO_LONG_HEADER: &str = "a message header is longer than 8192 bytes";

#[test]
fn frames_come_out_however_the_input_is_cut() {
    let mut data = framed(b"{\"a\":1}");
    data.extend(framed(b""));
    data.extend(framed("{\"b\":\"\u{4e2d}\r\n\r\n\"}".as_bytes()));
    let expected = [
        message(b"{\"a\":1}"),
        message(b""),
        message("{\"b\":\"\u{4e2d}\r\n\r\n\"}".as_bytes()),
        Frame::Eof,
    ];
    for size in 1..=data.len() {
        assert_eq!(Input::pieces(&data, size).all(), expected, "size {size}");
    }
}

#[test]
fn interrupted_and_early_reads_are_repeated() {
    let data = framed(b"hello");
    // Inside the header, at its end, and inside the body.
    for at in [3, 21, data.len() - 2] {
        let mut input = Input::new(vec![
            Step::Fails(libc::EINTR),
            Step::Bytes(data[..at].to_vec()),
            Step::Fails(libc::EAGAIN),
            Step::Fails(libc::EINTR),
            Step::Fails(libc::EAGAIN),
            Step::Bytes(data[at..].to_vec()),
        ]);
        assert_eq!(input.all(), [message(b"hello"), Frame::Eof]);
        assert_eq!(input.waits, 2, "one wait for every EAGAIN");
    }
}

#[test]
fn a_failed_read_and_a_failed_wait_end_the_input() {
    let mut input = Input::new(vec![Step::Fails(libc::EIO)]);
    let [Frame::Fatal(why)] = &input.all()[..] else {
        panic!("not one fatal frame");
    };
    assert!(why.starts_with("cannot read the input: "), "{why}");
    assert!(why.contains(&format!("os error {}", libc::EIO)), "{why}");

    let frame = FrameReader::new().next(
        |_| Err(io::Error::from_raw_os_error(libc::EAGAIN)),
        || Err(io::Error::from_raw_os_error(libc::EBADF)),
    );
    let Frame::Fatal(why) = frame else {
        panic!("not a fatal frame: {frame:?}");
    };
    assert!(why.contains(&format!("os error {}", libc::EBADF)), "{why}");
}

/// A header of `len` bytes in all, for a body of 2 bytes.
fn header_of(len: usize) -> Vec<u8> {
    let mut out = b"Content-Length: 2\r\nX: ".to_vec();
    out.resize(len - 4, b'x');
    out.extend_from_slice(b"\r\n\r\n");
    out
}

#[test]
fn the_header_limit_is_about_the_header_alone() {
    for size in [1, 100, READ_CHUNK] {
        let mut data = header_of(MAX_HEADER_BYTES);
        data.extend_from_slice(b"ok");
        assert_eq!(
            Input::pieces(&data, size).all(),
            [message(b"ok"), Frame::Eof]
        );

        let mut data = header_of(MAX_HEADER_BYTES + 1);
        data.extend_from_slice(b"ok");
        assert_eq!(
            Input::pieces(&data, size).all(),
            [fatal(TOO_LONG_HEADER)],
            "size {size}"
        );
    }
    // A short header, and a body longer than any header may be.
    let body = vec![b'x'; MAX_HEADER_BYTES * 3];
    assert_eq!(
        Input::pieces(&framed(&body), READ_CHUNK).all(),
        [message(&body), Frame::Eof]
    );
    // One that never ends is given up at the limit, not at the end of the input.
    let mut input = Input::pieces(&vec![b'x'; MAX_HEADER_BYTES * 2], 1024);
    assert_eq!(input.all(), [fatal(TOO_LONG_HEADER)]);
    assert_eq!(input.reads, MAX_HEADER_BYTES / 1024);
}

#[test]
fn header_fields_are_checked() {
    let length = |text: &str| body_length(text.as_bytes());
    assert_eq!(length("Content-Length: 12"), Ok(12));
    assert_eq!(length("content-LENGTH:12"), Ok(12));
    assert_eq!(length("Content-Length:   12  "), Ok(12));
    assert_eq!(length("Content-Length: 0000000012"), Ok(12));
    assert_eq!(length("Content-Length: 9999999999"), Ok(9_999_999_999));
    let typed = "Content-Type: application/vscode-jsonrpc; charset=utf-8\r\nContent-Length: 3";
    assert_eq!(length(typed), Ok(3));
    assert_eq!(length("Content-Length: 3\r\nX-Other: a:b"), Ok(3));

    let not_a_length = Err("`Content-Length` is not a length");
    for value in [
        "",
        " ",
        "-1",
        "+1",
        "1.0",
        "1e3",
        "0x10",
        "1 2",
        "12345678901",
        "00000000001",
        "\t1",
    ] {
        assert_eq!(length(&format!("Content-Length:{value}")), not_a_length);
    }
    assert_eq!(
        length("Content-Length: 1\r\ncontent-length: 1"),
        Err("`Content-Length` is given twice")
    );
    let missing = Err("a message header has no `Content-Length`");
    assert_eq!(length("X: 1"), missing);
    // A line ends with `\r\n`, so each of these is one field.
    let control = Err("a header line has a control character");
    for line in [
        "X: 1\nContent-Length: 1",
        "X: 1\rContent-Length: 1",
        "X\n: 1",
        "X: \0",
        "X: \u{1b}[0m",
        "X: \u{7f}",
        "Content-Length: 1\nX: 2",
    ] {
        assert_eq!(length(line), control, "{line:?}");
        let other = format!("Content-Length: 1\r\n{line}");
        assert_eq!(length(&other), control, "{other:?}");
    }
    let no_name = Err("a header line has no field name before its `:`");
    for line in [
        ": x", " : x", " X: x", "X : x", "X Y: x", "X\t: x", "é: x", "(X): x",
    ] {
        assert_eq!(length(line), no_name, "{line:?}");
        let other = format!("Content-Length: 1\r\n{line}");
        assert_eq!(length(&other), no_name, "{other:?}");
    }
    // Values may have anything else, and names all of these.
    for line in ["X:", "X: \t é:x", "x-!#$%&'*+.^_`|~09: x"] {
        let other = format!("{line}\r\nContent-Length: 1");
        assert_eq!(length(&other), Ok(1), "{other:?}");
    }
    let no_colon = Err("a header line has no `:`");
    assert_eq!(length(""), no_colon);
    assert_eq!(length("Content-Length 1"), no_colon);
    assert_eq!(length("\r\nContent-Length: 1"), no_colon);
}

#[test]
fn the_body_limit_is_checked_before_the_body_is_read() {
    let body = vec![b'x'; MAX_BODY_BYTES];
    let mut frames = FrameReader::new();
    let mut input = Input::pieces(&framed(&body), READ_CHUNK);
    assert_eq!(input.next(&mut frames), Frame::Message(body));
    assert!(
        frames.buf.capacity() <= 2 * READ_CHUNK,
        "a large frame leaves {} bytes behind",
        frames.buf.capacity()
    );
    assert_eq!(input.next(&mut frames), Frame::Eof);

    for length in [MAX_BODY_BYTES + 1, 9_999_999_999] {
        let mut frames = FrameReader::new();
        let mut data = format!("Content-Length: {length}\r\n\r\n").into_bytes();
        data.resize(READ_CHUNK, b'x');
        let mut input = Input::pieces(&data, READ_CHUNK);
        input.steps.push_back(Step::Bytes(vec![b'x'; READ_CHUNK]));
        let why = format!("a message of {length} bytes is longer than 16777216");
        assert_eq!(input.next(&mut frames), Frame::Fatal(why));
        assert_eq!(input.reads, 1, "nothing is read after the header");
        assert!(frames.buf.capacity() <= 2 * READ_CHUNK);
    }
}

#[test]
fn a_promised_body_takes_no_memory_until_it_comes() {
    let mut frames = FrameReader::new();
    let mut input = Input::new(vec![Step::Bytes(
        format!("Content-Length: {MAX_BODY_BYTES}\r\n\r\n0123456789").into_bytes(),
    )]);
    assert_eq!(input.next(&mut frames), fatal(HALF));
    assert!(frames.buf.capacity() <= 4 * READ_CHUNK);
}

#[test]
fn the_end_of_the_input_is_only_clean_between_frames() {
    assert_eq!(Input::new(Vec::new()).all(), [Frame::Eof]);
    let data = framed(b"hello");
    for len in 1..data.len() {
        assert_eq!(
            Input::pieces(&data[..len], len).all(),
            [fatal(HALF)],
            "after {len} bytes"
        );
    }
    // The buffer still holds the used first frame when the second is cut off,
    // and when there is none.
    let mut two = data.clone();
    two.extend_from_slice(&data[..5]);
    assert_eq!(
        Input::pieces(&two, READ_CHUNK).all(),
        [message(b"hello"), fatal(HALF)]
    );
    let mut frames = FrameReader::new();
    let mut input = Input::pieces(&data, READ_CHUNK);
    assert_eq!(input.next(&mut frames), message(b"hello"));
    assert!(!frames.has_unread());
    assert_eq!(input.next(&mut frames), Frame::Eof);
}

#[test]
fn a_body_that_is_no_text_leaves_the_next_frame_alone() {
    let mut data = framed(b"\xff\xfe");
    data.extend(framed(b"a\0b"));
    data.extend(framed(b"ok"));
    for size in [1, 7, data.len()] {
        assert_eq!(
            Input::pieces(&data, size).all(),
            [
                Frame::BadBody("the message is not valid UTF-8"),
                Frame::BadBody("the message has a NUL byte"),
                message(b"ok"),
                Frame::Eof,
            ]
        );
    }
}

#[test]
fn many_small_frames_do_not_grow_the_buffer() {
    let one = framed(b"{\"jsonrpc\":\"2.0\"}");
    let count = 100_000;
    let mut input = Input::pieces(&one.repeat(count), READ_CHUNK);
    let mut frames = FrameReader::new();
    for _ in 0..count {
        assert_eq!(input.next(&mut frames), message(b"{\"jsonrpc\":\"2.0\"}"));
        assert!(frames.start <= READ_CHUNK);
    }
    assert!(
        frames.buf.capacity() <= 4 * READ_CHUNK,
        "the buffer has {} bytes",
        frames.buf.capacity()
    );
    assert_eq!(input.next(&mut frames), Frame::Eof);
    assert!(input.reads <= one.len() * count / READ_CHUNK + 2);
}

#[test]
fn waiting_reports_what_poll_found() {
    assert_eq!(wait_ready(-1, |timeout| Ok(poll_gives(timeout, -1))), 1);
    assert_eq!(wait_ready(0, |_| Ok(0)), 0);
    for ready in [POLLIN, libc::POLLHUP, libc::POLLERR] {
        assert_eq!(wait_ready(5, |_| Ok(ready)), 1);
    }
    assert_eq!(wait_ready(5, |_| Ok(libc::POLLNVAL)), -libc::EBADF);
    assert_eq!(wait_ready(5, |_| Err(libc::EINVAL)), -libc::EINVAL);
    let mut signals = 3;
    let ready = wait_ready(-1, |timeout| {
        assert_eq!(timeout, -1);
        if signals == 0 {
            return Ok(POLLIN);
        }
        signals -= 1;
        Err(libc::EINTR)
    });
    assert_eq!((ready, signals), (1, 0));
}

fn poll_gives(timeout: c_int, expected: c_int) -> c_short {
    assert_eq!(timeout, expected);
    POLLIN
}

#[test]
fn signals_do_not_make_a_wait_longer() {
    let start = Instant::now();
    let last = Cell::new(c_int::MAX);
    let ready = wait_ready(60, |timeout| {
        assert!(timeout <= last.get(), "the time left goes down");
        last.set(timeout);
        std::thread::sleep(Duration::from_millis(7));
        Err(libc::EINTR)
    });
    assert_eq!(ready, 0);
    let took = start.elapsed();
    assert!(took >= Duration::from_millis(60), "too early: {took:?}");
    // One more step and a generous margin for a busy machine; starting anew
    // after every signal would never end.
    assert!(took < Duration::from_secs(10), "too late: {took:?}");
}

#[test]
fn writes_go_on_until_all_is_written() {
    let mut out = Vec::new();
    let mut step = 0;
    let mut waits = 0;
    let done = write_frame_with(
        b"abcdef",
        |chunk| {
            step += 1;
            match step {
                1 => Err(StreamWriteError::Interrupted),
                3 => Err(StreamWriteError::WouldBlock),
                _ => {
                    let n = chunk.len().min(2);
                    out.extend_from_slice(&chunk[..n]);
                    Ok(n)
                }
            }
        },
        || {
            waits += 1;
            Ok(())
        },
    );
    assert_eq!((done, waits), (0, 1));
    assert_eq!(out, b"abcdef");
}

#[test]
fn a_write_that_fails_says_why() {
    let failing = |err: StreamWriteError, errno: c_int| {
        write_frame_with(
            b"abc",
            |_| {
                crate::errno::set(errno);
                Err(err)
            },
            || Err(io::Error::from_raw_os_error(libc::EBADF)),
        )
    };
    assert_eq!(failing(StreamWriteError::BrokenPipe, 0), -libc::EPIPE);
    assert_eq!(
        failing(StreamWriteError::Other, libc::ENOSPC),
        -libc::ENOSPC
    );
    assert_eq!(failing(StreamWriteError::WouldBlock, 0), -libc::EBADF);
    assert_eq!(write_frame_with(b"abc", |_| Ok(0), || Ok(())), -libc::EIO);
    assert_eq!(write_frame_with(b"", |_| Ok(0), || Ok(())), 0);
}

#[test]
fn stdout_is_only_taken_when_every_step_worked() {
    let closed = Cell::new(None);
    let close = |fd| {
        closed.set(Some(fd));
        // What `close` says must not hide why it was called.
        crate::errno::set(libc::EIO);
    };
    assert_eq!(take_stdout(|| Ok(7), || Ok(()), close), Ok(7));
    assert_eq!(closed.get(), None);

    let mut signals = 2;
    let interrupted = || {
        if signals == 0 {
            return Ok(());
        }
        signals -= 1;
        Err(libc::EINTR)
    };
    assert_eq!(take_stdout(|| Ok(7), interrupted, close), Ok(7));
    assert_eq!(closed.get(), None);

    assert_eq!(
        take_stdout(|| Ok(7), || Err(libc::EBUSY), close),
        Err(libc::EBUSY)
    );
    assert_eq!(closed.get(), Some(7));

    closed.set(None);
    let never = || panic!("nothing to redirect");
    assert_eq!(
        take_stdout(|| Err(libc::EMFILE), never, close),
        Err(libc::EMFILE)
    );
    assert_eq!(closed.get(), None);
}
