//! Built-in opaque runtime-owned standard library types
//! (RFC-0006 §4.5 #1, RFC-0013 §4.2 #1, RFC-0017 §4.1 #4).

/// Built-in opaque runtime-owned types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OpaqueKind {
    /// `std.io.IoError`: an opaque I/O error holding a kind and message.
    IoError,
    /// `std.net.TcpListener`: a non-blocking TCP listening socket.
    TcpListener,
    /// `std.net.TcpStream`: a non-blocking connected TCP stream.
    TcpStream,
    /// `std.net.Poller`: a `poll(2)` readiness poller over TCP handles.
    Poller,
    /// `std.net.PollEvent`: one readiness event returned by `Poller.wait`.
    PollEvent,
    /// `std.process.Command`: a synchronous subprocess builder.
    Command,
    /// `std.process.Output`: captured output and exit status of a subprocess.
    Output,
    /// `std.process.ExitStatus`: exit code or terminating signal of a subprocess.
    ExitStatus,
}

impl OpaqueKind {
    /// The bare type name as run-time text spells it (`IoError`).
    pub fn name(self) -> &'static str {
        match self {
            OpaqueKind::IoError => "IoError",
            OpaqueKind::TcpListener => "TcpListener",
            OpaqueKind::TcpStream => "TcpStream",
            OpaqueKind::Poller => "Poller",
            OpaqueKind::PollEvent => "PollEvent",
            OpaqueKind::Command => "Command",
            OpaqueKind::Output => "Output",
            OpaqueKind::ExitStatus => "ExitStatus",
        }
    }

    /// The fully qualified name used in diagnostics (`std.io.IoError`).
    pub fn qualified_name(self) -> &'static str {
        match self {
            OpaqueKind::IoError => "std.io.IoError",
            OpaqueKind::TcpListener => "std.net.TcpListener",
            OpaqueKind::TcpStream => "std.net.TcpStream",
            OpaqueKind::Poller => "std.net.Poller",
            OpaqueKind::PollEvent => "std.net.PollEvent",
            OpaqueKind::Command => "std.process.Command",
            OpaqueKind::Output => "std.process.Output",
            OpaqueKind::ExitStatus => "std.process.ExitStatus",
        }
    }

    /// The mangled symbol spelling (`std$io$IoError`).
    pub fn symbol_name(self) -> &'static str {
        match self {
            OpaqueKind::IoError => "std$io$IoError",
            OpaqueKind::TcpListener => "std$net$TcpListener",
            OpaqueKind::TcpStream => "std$net$TcpStream",
            OpaqueKind::Poller => "std$net$Poller",
            OpaqueKind::PollEvent => "std$net$PollEvent",
            OpaqueKind::Command => "std$process$Command",
            OpaqueKind::Output => "std$process$Output",
            OpaqueKind::ExitStatus => "std$process$ExitStatus",
        }
    }

    /// Whether `self` implements built-in `Repr` (and can be printed)
    /// (RFC-0006 §4.5 #3, RFC-0013 §4.2 #1, RFC-0017 §4.1 #4).
    pub fn has_repr(self) -> bool {
        match self {
            OpaqueKind::IoError => true,
            OpaqueKind::TcpListener
            | OpaqueKind::TcpStream
            | OpaqueKind::Poller
            | OpaqueKind::PollEvent
            | OpaqueKind::Command
            | OpaqueKind::Output
            | OpaqueKind::ExitStatus => false,
        }
    }

    /// Whether `self` is only available on the native target (RFC-0017 §4.9 #2).
    pub(crate) fn is_native_only(self) -> bool {
        match self {
            OpaqueKind::IoError => false,
            OpaqueKind::TcpListener
            | OpaqueKind::TcpStream
            | OpaqueKind::Poller
            | OpaqueKind::PollEvent
            | OpaqueKind::Command
            | OpaqueKind::Output
            | OpaqueKind::ExitStatus => true,
        }
    }
}
