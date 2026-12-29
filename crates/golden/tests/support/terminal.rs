//! Terminals for programs that behave differently on one.

use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, RawFd};

/// Makes the programs that this process starts close `fd`, or tells that it
/// cannot.
fn close_on_exec(fd: RawFd) -> bool {
    // SAFETY: `F_GETFD` takes no argument and `F_SETFD` one `c_int`; a bad
    // descriptor is an error.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) == 0
    }
}

/// A new terminal: the end that shows what a program writes, and the end that a
/// program gets, which leaves line breaks alone.
pub(super) fn open_terminal() -> (File, File) {
    let (mut screen, mut stream) = (-1, -1);
    let name = std::ptr::null_mut();
    // SAFETY: both descriptors are written to variables of this function, and
    // the name, the settings and the size of the terminal may be null.
    let rc = unsafe {
        libc::openpty(
            &raw mut screen,
            &raw mut stream,
            name,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    assert_eq!(rc, 0, "openpty: {}", io::Error::last_os_error());
    // `openpty` cannot set the flag itself, so this comes before anything else.
    let private = [screen, stream].map(close_on_exec);
    // SAFETY: `openpty` succeeded, so both are open and nobody else owns them.
    let (screen, stream) = unsafe { (File::from_raw_fd(screen), File::from_raw_fd(stream)) };
    assert_eq!(private, [true, true], "fcntl(FD_CLOEXEC) failed");
    let mut settings = std::mem::MaybeUninit::<libc::termios>::uninit();
    // SAFETY: `stream` is an open terminal, and `tcgetattr` fills in `settings`
    // when it succeeds, which is checked before they are read.
    unsafe {
        let fd = stream.as_raw_fd();
        assert_eq!(libc::tcgetattr(fd, settings.as_mut_ptr()), 0);
        libc::cfmakeraw(settings.as_mut_ptr());
        assert_eq!(libc::tcsetattr(fd, libc::TCSANOW, settings.as_ptr()), 0);
    }
    (screen, stream)
}
