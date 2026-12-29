//! The message frames of `typhoon lsp`, on standard input and output.
//!
//! A frame is a header, which ends with an empty line and gives the length of
//! the body in bytes, and then the body (the base protocol of the Language
//! Server Protocol). `bytes` cannot cross the C FFI, so a body does as a
//! `c_str`: one with a NUL byte is refused here, and no JSON text has one.
//!
//! * `typhoon_lsp_open`: `0`, or `-errno`.
//! * `typhoon_lsp_wait`: `1` when a read has something to report, `0` when the
//!   time is up, or `-errno`.
//! * `typhoon_lsp_read_frame`: `"M:<body>"`; `"Z:"` when the input ended after
//!   a whole frame; `"B:<reason>"` for a body that is no text, after which the
//!   next frame can still be read; `"E:<reason>"` when nothing more can be.
//! * `typhoon_lsp_write_frame`: `0`, or `-errno`.
//!
//! Symbols use the prefix `typhoon_` like the primitives of `typhoon fmt`: an
//! `extern` block of the compiler is their only client.

use std::ffi::{CStr, c_char, c_int, c_short};
use std::io;
use std::sync::atomic::{AtomicI32, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::blocking::{
    MAX_WRITE_CHUNK, POLLIN, POLLOUT, PollFd, StreamWriteError, outlive_broken_pipes, poll,
    raw_write_with, wait_for,
};
use crate::c_str_reply::alloc_c_str;

/// The longest header that is read, with the empty line at its end.
const MAX_HEADER_BYTES: usize = 8 * 1024;
/// The longest body that is read.
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;
/// How much one `read` asks for, and how much memory stays with the buffer.
const READ_CHUNK: usize = 64 * 1024;
/// After a frame longer than this, the buffer gives its memory back.
const LARGE_FRAME: usize = 1024 * 1024;
const HEADER_END: &[u8] = b"\r\n\r\n";

/// What comes next on the input.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Frame {
    /// A body, which is UTF-8 and has no NUL.
    Message(Vec<u8>),
    /// The end of the input, after a whole frame.
    Eof,
    /// A body of the length its header gives, but not UTF-8, or with a NUL.
    BadBody(&'static str),
    /// Where the next frame starts is not known, or there is none.
    Fatal(String),
}

/// The input, cut into frames. What a `read` returned beyond one frame waits
/// here for the next.
pub(crate) struct FrameReader {
    buf: Vec<u8>,
    /// Where the unread part of `buf` starts.
    start: usize,
}

impl FrameReader {
    pub(crate) const fn new() -> FrameReader {
        FrameReader {
            buf: Vec::new(),
            start: 0,
        }
    }

    fn unread(&self) -> &[u8] {
        &self.buf[self.start..]
    }

    /// Whether there is input that no frame has used yet.
    pub(crate) fn has_unread(&self) -> bool {
        self.start < self.buf.len()
    }

    /// The next frame. `read` is one `read(2)`, which may find nothing yet when
    /// the descriptor does not block; `wait` then returns once there is more.
    pub(crate) fn next<R, W>(&mut self, mut read: R, mut wait: W) -> Frame
    where
        R: FnMut(&mut [u8]) -> io::Result<usize>,
        W: FnMut() -> io::Result<()>,
    {
        let mut fill = |frames: &mut FrameReader| frames.fill(&mut read, &mut wait);
        self.frame(&mut fill).unwrap_or_else(|ending| ending)
    }

    /// [`FrameReader::next`], with a frame that ends the input as the error.
    fn frame(
        &mut self,
        fill: &mut impl FnMut(&mut FrameReader) -> Result<(), Frame>,
    ) -> Result<Frame, Frame> {
        // Everything before `searched` holds no end of the header.
        let mut searched = 0;
        let header_len = loop {
            let unread = self.unread();
            if let Some(at) = find(&unread[searched..], HEADER_END) {
                break searched + at + HEADER_END.len();
            }
            if unread.len() >= MAX_HEADER_BYTES {
                return Err(header_too_long());
            }
            searched = unread.len().saturating_sub(HEADER_END.len() - 1);
            fill(self)?;
        };
        // Only now: a read brings the start of the body along, so the length of
        // what has been read says nothing about the header.
        if header_len > MAX_HEADER_BYTES {
            return Err(header_too_long());
        }
        let header = &self.unread()[..header_len - HEADER_END.len()];
        let body_len = body_length(header).map_err(|why| Frame::Fatal(why.to_owned()))?;
        if body_len > MAX_BODY_BYTES {
            let why = format!("a message of {body_len} bytes is longer than {MAX_BODY_BYTES}");
            return Err(Frame::Fatal(why));
        }
        let frame_len = header_len + body_len;
        while self.unread().len() < frame_len {
            fill(self)?;
        }
        let body = &self.unread()[header_len..frame_len];
        let frame = if body.contains(&0) {
            Frame::BadBody("the message has a NUL byte")
        } else if std::str::from_utf8(body).is_err() {
            Frame::BadBody("the message is not valid UTF-8")
        } else {
            Frame::Message(body.to_vec())
        };
        self.consume(frame_len);
        Ok(frame)
    }

    /// Reads once, waiting for input if there is none. `buf` grows with what
    /// arrives, not with what a header promises.
    fn fill(
        &mut self,
        read: &mut impl FnMut(&mut [u8]) -> io::Result<usize>,
        wait: &mut impl FnMut() -> io::Result<()>,
    ) -> Result<(), Frame> {
        let len = self.buf.len();
        loop {
            self.buf.resize(len + READ_CHUNK, 0);
            let got = read(&mut self.buf[len..]);
            self.buf.truncate(len + *got.as_ref().unwrap_or(&0));
            let failed = match got {
                Ok(0) if self.has_unread() => {
                    let why = "the input ended inside a message";
                    return Err(Frame::Fatal(why.to_owned()));
                }
                Ok(0) => return Err(Frame::Eof),
                Ok(_) => return Ok(()),
                Err(err) => match err.kind() {
                    io::ErrorKind::Interrupted => continue,
                    io::ErrorKind::WouldBlock => wait().err(),
                    _ => Some(err),
                },
            };
            if let Some(err) = failed {
                return Err(Frame::Fatal(format!("cannot read the input: {err}")));
            }
        }
    }

    /// Goes past the frame of `len` bytes that the unread part starts with.
    /// What is left is only moved after at least as much has been used, so a
    /// run of small frames costs each byte a constant number of moves.
    fn consume(&mut self, len: usize) {
        self.start += len;
        let left = self.unread().len();
        if left == 0 {
            self.buf.clear();
            self.start = 0;
        } else if self.start > READ_CHUNK || len > LARGE_FRAME {
            self.buf.drain(..self.start);
            self.start = 0;
        }
        if len > LARGE_FRAME {
            self.buf.shrink_to(READ_CHUNK.max(left));
        }
    }
}

fn header_too_long() -> Frame {
    Frame::Fatal(format!(
        "a message header is longer than {MAX_HEADER_BYTES} bytes"
    ))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

/// Whether `name` can be the name of a header field: a token, as in HTTP.
fn is_field_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name
            .iter()
            .all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(b))
}

/// The value of `Content-Length` in `header`, whose lines are separated by
/// `\r\n`. Other fields are ignored, but they have to be fields: where one is
/// not, the client and this reader disagree about where a message starts.
fn body_length(header: &[u8]) -> Result<usize, &'static str> {
    let mut length = None;
    let mut rest = Some(header);
    while let Some(text) = rest {
        let line = match find(text, b"\r\n") {
            Some(at) => {
                rest = Some(&text[at + 2..]);
                &text[..at]
            }
            None => {
                rest = None;
                text
            }
        };
        if line.iter().any(|&b| b.is_ascii_control() && b != b'\t') {
            return Err("a header line has a control character");
        }
        let Some(colon) = line.iter().position(|&b| b == b':') else {
            return Err("a header line has no `:`");
        };
        if !is_field_name(&line[..colon]) {
            return Err("a header line has no field name before its `:`");
        }
        if !line[..colon].eq_ignore_ascii_case(b"Content-Length") {
            continue;
        }
        if length.is_some() {
            return Err("`Content-Length` is given twice");
        }
        length = Some(decimal(&line[colon + 1..]).ok_or("`Content-Length` is not a length")?);
    }
    length.ok_or("a message header has no `Content-Length`")
}

/// One to ten digits, with spaces around them.
fn decimal(text: &[u8]) -> Option<usize> {
    let first = text.iter().position(|&b| b != b' ')?;
    let last = text.iter().rposition(|&b| b != b' ')?;
    let digits = &text[first..=last];
    if digits.len() > 10 {
        return None;
    }
    digits.iter().try_fold(0_usize, |value, &digit| {
        let digit = usize::from(digit).checked_sub(usize::from(b'0'))?;
        if digit > 9 {
            return None;
        }
        value.checked_mul(10)?.checked_add(digit)
    })
}

/// The frames on fd 0. The memory is Rust's own and holds no GC pointer.
static INPUT: Mutex<FrameReader> = Mutex::new(FrameReader::new());

/// The descriptor of what was standard output when the session began, the only
/// one that frames are written to; `-1` before [`typhoon_lsp_open`].
static SAVED_STDOUT: AtomicI32 = AtomicI32::new(-1);

fn input() -> MutexGuard<'static, FrameReader> {
    INPUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Keeps standard output for frames alone: duplicates it with `dup`, and then
/// puts something else in its place with `redirect`. When that fails, `close`
/// gives the duplicate back, and what it does to `errno` does not matter.
fn take_stdout(
    dup: impl FnOnce() -> Result<c_int, c_int>,
    mut redirect: impl FnMut() -> Result<(), c_int>,
    close: impl FnOnce(c_int),
) -> Result<c_int, c_int> {
    let saved = dup()?;
    loop {
        match redirect() {
            Ok(()) => return Ok(saved),
            Err(libc::EINTR) => {}
            Err(errno) => {
                close(saved);
                return Err(errno);
            }
        }
    }
}

/// `value`, or `errno` when it is negative.
fn checked(value: c_int) -> Result<c_int, c_int> {
    if value < 0 {
        Err(crate::errno::get())
    } else {
        Ok(value)
    }
}

/// Begins the session: frames go to what is standard output now, and whatever
/// is printed from here on goes to standard error. A second call does nothing.
#[unsafe(no_mangle)]
pub extern "C" fn typhoon_lsp_open() -> c_int {
    if SAVED_STDOUT.load(Ordering::Relaxed) >= 0 {
        return 0;
    }
    // Before anything can fail, so that saying what failed does not end the
    // process either.
    outlive_broken_pipes();
    let taken = take_stdout(
        // SAFETY: `fcntl` with `F_DUPFD_CLOEXEC` takes one more `c_int`.
        || checked(unsafe { libc::fcntl(1, libc::F_DUPFD_CLOEXEC, 3) }),
        // SAFETY: `dup2` takes two descriptor numbers and no pointer.
        || checked(unsafe { libc::dup2(2, 1) }).map(|_| ()),
        |fd| {
            // SAFETY: `fd` is the duplicate made above, which nothing else has.
            unsafe { libc::close(fd) };
        },
    );
    match taken {
        Ok(fd) => {
            SAVED_STDOUT.store(fd, Ordering::Relaxed);
            0
        }
        Err(errno) => -errno,
    }
}

/// Waits for `timeout_ms` at most, or without a limit if it is negative.
/// `poll_once` is one `poll(2)` with the timeout it is given, which returns
/// what the descriptor is ready for, or 0 when the time is up. A signal does
/// not start the time anew.
fn wait_ready(
    timeout_ms: c_int,
    mut poll_once: impl FnMut(c_int) -> Result<c_short, c_int>,
) -> c_int {
    let start = Instant::now();
    let limit = u64::try_from(timeout_ms).ok().map(Duration::from_millis);
    loop {
        let left = limit.map(|limit| limit.saturating_sub(start.elapsed()));
        let timeout = left.map_or(-1, |left| {
            c_int::try_from(left.as_nanos().div_ceil(1_000_000)).unwrap_or(c_int::MAX)
        });
        match poll_once(timeout) {
            Ok(0) => return 0,
            Ok(ready) if ready & libc::POLLNVAL != 0 => return -libc::EBADF,
            Ok(_) => return 1,
            Err(libc::EINTR) if left.is_some_and(|left| left.is_zero()) => return 0,
            Err(libc::EINTR) => {}
            Err(errno) => return -errno,
        }
    }
}

/// Whether the next frame, the end of the input or an error can be read now,
/// after waiting for `timeout_ms` at most; without a limit if it is negative.
/// It says `1` as soon as there is any input, so a client that sends half a
/// frame still keeps [`typhoon_lsp_read_frame`] waiting.
#[unsafe(no_mangle)]
pub extern "C" fn typhoon_lsp_wait(timeout_ms: c_int) -> c_int {
    // `poll` knows nothing of what has been read already.
    if input().has_unread() {
        return 1;
    }
    wait_ready(timeout_ms, |timeout| {
        let mut entry = PollFd {
            fd: 0,
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: `entry` is one valid `pollfd` that lives across the call, and
        // the number of entries is 1.
        checked(unsafe { poll(&mut entry, 1, timeout) }).map(|_| entry.revents)
    })
}

/// Reads the next frame from standard input, waiting for all of it.
#[unsafe(no_mangle)]
pub extern "C" fn typhoon_lsp_read_frame() -> *const u8 {
    let frame = input().next(
        |chunk| {
            // SAFETY: `chunk` is writable for its length.
            let got = unsafe { libc::read(0, chunk.as_mut_ptr().cast(), chunk.len()) };
            usize::try_from(got).map_err(|_| io::Error::last_os_error())
        },
        || wait_for(0, POLLIN),
    );
    match frame {
        Frame::Message(body) => alloc_c_str(&[b"M:", &body]),
        Frame::Eof => alloc_c_str(&[b"Z:"]),
        Frame::BadBody(why) => alloc_c_str(&[b"B:", why.as_bytes()]),
        Frame::Fatal(why) => alloc_c_str(&[b"E:", why.as_bytes()]),
    }
}

/// Writes all of `data`. `write_once` is one `write(2)`; `wait` returns once a
/// full pipe takes more. Returns `0`, or `-errno`.
fn write_frame_with(
    mut data: &[u8],
    mut write_once: impl FnMut(&[u8]) -> Result<usize, StreamWriteError>,
    mut wait: impl FnMut() -> io::Result<()>,
) -> c_int {
    while !data.is_empty() {
        match write_once(data) {
            Ok(0) => return -libc::EIO,
            Ok(n) => data = &data[n.min(data.len())..],
            Err(StreamWriteError::Interrupted) => {}
            Err(StreamWriteError::WouldBlock) => {
                if let Err(err) = wait() {
                    return -err.raw_os_error().unwrap_or(libc::EIO);
                }
            }
            Err(StreamWriteError::BrokenPipe) => return -libc::EPIPE,
            // The error carries no `errno`, and nothing has changed it yet.
            Err(StreamWriteError::Other) => return -crate::errno::get(),
        }
    }
    0
}

/// Writes `body` as one frame, and waits until all of it is written.
///
/// # Safety
///
/// `body` must point to a NUL-terminated C string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn typhoon_lsp_write_frame(body: *const u8) -> c_int {
    let fd = SAVED_STDOUT.load(Ordering::Relaxed);
    if fd < 0 || body.is_null() {
        return -libc::EBADF;
    }
    // SAFETY: the caller guarantees that `body` is a NUL-terminated C string.
    let body = unsafe { CStr::from_ptr(body.cast::<c_char>()) }.to_bytes();
    let mut frame = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    frame.extend_from_slice(body);
    write_frame_with(
        &frame,
        |chunk| {
            raw_write_with(chunk, MAX_WRITE_CHUNK, |ptr, len| {
                // SAFETY: `ptr` points to `len` readable bytes of `frame`.
                unsafe { libc::write(fd, ptr, len) }
            })
        },
        || wait_for(fd, POLLOUT),
    )
}

#[cfg(test)]
#[path = "lsp_native_tests.rs"]
mod tests;
