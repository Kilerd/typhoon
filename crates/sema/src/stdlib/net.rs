//! `std.net` built-in functions, opaque methods, and type signatures
//! (RFC-0013 §4.1, §4.3).

use crate::types::{OpaqueKind, TypeId, TypeTable};

/// A built-in `std.net` free function or opaque method (native only,
/// RFC-0013 §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetFn {
    /// `std.net.listen(addr: str) -> Result<TcpListener, IoError>`.
    Listen,
    /// `std.net.connect(addr: str, timeout_ms: int) -> Result<TcpStream, IoError>`.
    Connect,
    /// `std.net.poller() -> Result<Poller, IoError>`.
    Poller,
    /// `std.net.TcpListener.accept(self) -> Result<TcpStream, IoError>`.
    ListenerAccept,
    /// `std.net.TcpListener.local_addr(self) -> Result<str, IoError>`.
    ListenerLocalAddr,
    /// `std.net.TcpListener.close(self)`.
    ListenerClose,
    /// `std.net.TcpStream.read_into(self, buf: bytes, max: int) -> Result<int, IoError>`.
    StreamReadInto,
    /// `std.net.TcpStream.write(self, data: bytes | str) -> Result<int, IoError>`.
    StreamWrite,
    /// `std.net.TcpStream.write_from(self, data: bytes | str, start: int) -> Result<int, IoError>`.
    StreamWriteFrom,
    /// `std.net.TcpStream.shutdown_write(self) -> Result<None, IoError>`.
    StreamShutdownWrite,
    /// `std.net.TcpStream.peer_addr(self) -> Result<str, IoError>`.
    StreamPeerAddr,
    /// `std.net.TcpStream.close(self)`.
    StreamClose,
    /// `std.net.Poller.register_listener(self, ln: TcpListener, token: int) -> Result<None, IoError>`.
    PollerRegisterListener,
    /// `std.net.Poller.register(self, s: TcpStream, token: int, readable: bool, writable: bool) -> Result<None, IoError>`.
    PollerRegister,
    /// `std.net.Poller.modify(self, token: int, readable: bool, writable: bool) -> Result<None, IoError>`.
    PollerModify,
    /// `std.net.Poller.unregister(self, token: int)`.
    PollerUnregister,
    /// `std.net.Poller.wait(self, timeout_ms: int) -> Result<list<PollEvent>, IoError>`.
    PollerWait,
    /// `std.net.Poller.close(self)`.
    PollerClose,
    /// `std.net.PollEvent.token(self) -> int`.
    EventToken,
    /// `std.net.PollEvent.is_readable(self) -> bool`.
    EventIsReadable,
    /// `std.net.PollEvent.is_writable(self) -> bool`.
    EventIsWritable,
}

impl NetFn {
    /// The bare function or method name.
    pub(crate) fn name(self) -> &'static str {
        match self {
            NetFn::Listen => "listen",
            NetFn::Connect => "connect",
            NetFn::Poller => "poller",
            NetFn::ListenerAccept => "accept",
            NetFn::ListenerLocalAddr => "local_addr",
            NetFn::ListenerClose | NetFn::StreamClose | NetFn::PollerClose => "close",
            NetFn::StreamReadInto => "read_into",
            NetFn::StreamWrite => "write",
            NetFn::StreamWriteFrom => "write_from",
            NetFn::StreamShutdownWrite => "shutdown_write",
            NetFn::StreamPeerAddr => "peer_addr",
            NetFn::PollerRegisterListener => "register_listener",
            NetFn::PollerRegister => "register",
            NetFn::PollerModify => "modify",
            NetFn::PollerUnregister => "unregister",
            NetFn::PollerWait => "wait",
            NetFn::EventToken => "token",
            NetFn::EventIsReadable => "is_readable",
            NetFn::EventIsWritable => "is_writable",
        }
    }

    /// The qualified display name used in HIR dumps and diagnostics.
    pub fn qualified_name(self) -> &'static str {
        match self {
            NetFn::Listen => "std.net.listen",
            NetFn::Connect => "std.net.connect",
            NetFn::Poller => "std.net.poller",
            NetFn::ListenerAccept => "std.net.TcpListener.accept",
            NetFn::ListenerLocalAddr => "std.net.TcpListener.local_addr",
            NetFn::ListenerClose => "std.net.TcpListener.close",
            NetFn::StreamReadInto => "std.net.TcpStream.read_into",
            NetFn::StreamWrite => "std.net.TcpStream.write",
            NetFn::StreamWriteFrom => "std.net.TcpStream.write_from",
            NetFn::StreamShutdownWrite => "std.net.TcpStream.shutdown_write",
            NetFn::StreamPeerAddr => "std.net.TcpStream.peer_addr",
            NetFn::StreamClose => "std.net.TcpStream.close",
            NetFn::PollerRegisterListener => "std.net.Poller.register_listener",
            NetFn::PollerRegister => "std.net.Poller.register",
            NetFn::PollerModify => "std.net.Poller.modify",
            NetFn::PollerUnregister => "std.net.Poller.unregister",
            NetFn::PollerWait => "std.net.Poller.wait",
            NetFn::PollerClose => "std.net.Poller.close",
            NetFn::EventToken => "std.net.PollEvent.token",
            NetFn::EventIsReadable => "std.net.PollEvent.is_readable",
            NetFn::EventIsWritable => "std.net.PollEvent.is_writable",
        }
    }

    /// The parameter and return types of `self` in `types`.
    pub(crate) fn signature(self, types: &mut TypeTable) -> (Vec<TypeId>, TypeId) {
        let io_res = |t: &mut TypeTable, ok| {
            let err = t.opaque_ty(OpaqueKind::IoError);
            t.result_of(ok, err)
        };
        let ln = |t: &mut TypeTable| t.opaque_ty(OpaqueKind::TcpListener);
        let stream = |t: &mut TypeTable| t.opaque_ty(OpaqueKind::TcpStream);
        let poller = |t: &mut TypeTable| t.opaque_ty(OpaqueKind::Poller);
        let event = |t: &mut TypeTable| t.opaque_ty(OpaqueKind::PollEvent);
        match self {
            NetFn::Listen => {
                let l = ln(types);
                (vec![TypeId::STR], io_res(types, l))
            }
            NetFn::Connect => {
                let s = stream(types);
                (vec![TypeId::STR, TypeId::INT], io_res(types, s))
            }
            NetFn::Poller => {
                let p = poller(types);
                (Vec::new(), io_res(types, p))
            }
            NetFn::ListenerAccept => {
                let (l, s) = (ln(types), stream(types));
                (vec![l], io_res(types, s))
            }
            NetFn::ListenerLocalAddr => (vec![ln(types)], io_res(types, TypeId::STR)),
            NetFn::ListenerClose => (vec![ln(types)], TypeId::UNIT),
            NetFn::StreamReadInto | NetFn::StreamWriteFrom => (
                vec![stream(types), TypeId::BYTES, TypeId::INT],
                io_res(types, TypeId::INT),
            ),
            NetFn::StreamWrite => (
                vec![stream(types), TypeId::BYTES],
                io_res(types, TypeId::INT),
            ),
            NetFn::StreamShutdownWrite => (vec![stream(types)], io_res(types, TypeId::UNIT)),
            NetFn::StreamPeerAddr => (vec![stream(types)], io_res(types, TypeId::STR)),
            NetFn::StreamClose => (vec![stream(types)], TypeId::UNIT),
            NetFn::PollerRegisterListener => (
                vec![poller(types), ln(types), TypeId::INT],
                io_res(types, TypeId::UNIT),
            ),
            NetFn::PollerRegister => (
                vec![
                    poller(types),
                    stream(types),
                    TypeId::INT,
                    TypeId::BOOL,
                    TypeId::BOOL,
                ],
                io_res(types, TypeId::UNIT),
            ),
            NetFn::PollerModify => (
                vec![poller(types), TypeId::INT, TypeId::BOOL, TypeId::BOOL],
                io_res(types, TypeId::UNIT),
            ),
            NetFn::PollerUnregister => (vec![poller(types), TypeId::INT], TypeId::UNIT),
            NetFn::PollerWait => {
                let p = poller(types);
                let ev = event(types);
                let events = types.list_of(ev);
                (vec![p, TypeId::INT], io_res(types, events))
            }
            NetFn::PollerClose => (vec![poller(types)], TypeId::UNIT),
            NetFn::EventToken => (vec![event(types)], TypeId::INT),
            NetFn::EventIsReadable | NetFn::EventIsWritable => (vec![event(types)], TypeId::BOOL),
        }
    }
}

/// Resolves a method name on a `std.net` opaque type to its [`NetFn`] variant.
pub(super) fn lookup_opaque_method(kind: OpaqueKind, name: &str) -> Option<NetFn> {
    match (kind, name) {
        (OpaqueKind::TcpListener, "accept") => Some(NetFn::ListenerAccept),
        (OpaqueKind::TcpListener, "local_addr") => Some(NetFn::ListenerLocalAddr),
        (OpaqueKind::TcpListener, "close") => Some(NetFn::ListenerClose),
        (OpaqueKind::TcpStream, "read_into") => Some(NetFn::StreamReadInto),
        (OpaqueKind::TcpStream, "write") => Some(NetFn::StreamWrite),
        (OpaqueKind::TcpStream, "write_from") => Some(NetFn::StreamWriteFrom),
        (OpaqueKind::TcpStream, "shutdown_write") => Some(NetFn::StreamShutdownWrite),
        (OpaqueKind::TcpStream, "peer_addr") => Some(NetFn::StreamPeerAddr),
        (OpaqueKind::TcpStream, "close") => Some(NetFn::StreamClose),
        (OpaqueKind::Poller, "register_listener") => Some(NetFn::PollerRegisterListener),
        (OpaqueKind::Poller, "register") => Some(NetFn::PollerRegister),
        (OpaqueKind::Poller, "modify") => Some(NetFn::PollerModify),
        (OpaqueKind::Poller, "unregister") => Some(NetFn::PollerUnregister),
        (OpaqueKind::Poller, "wait") => Some(NetFn::PollerWait),
        (OpaqueKind::Poller, "close") => Some(NetFn::PollerClose),
        (OpaqueKind::PollEvent, "token") => Some(NetFn::EventToken),
        (OpaqueKind::PollEvent, "is_readable") => Some(NetFn::EventIsReadable),
        (OpaqueKind::PollEvent, "is_writable") => Some(NetFn::EventIsWritable),
        _ => None,
    }
}
