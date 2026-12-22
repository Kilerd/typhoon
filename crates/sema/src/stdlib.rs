//! Built-in virtual standard library table (RFC-0006 §4.1, §4.7).
//!
//! Standard modules (`std.env`, `std.io`, `std.fs`) are virtual: the loader
//! classifies every import starting with `std` without touching the file
//! system, and `sema` resolves them against the static table below.

pub(crate) mod net;
pub(crate) mod process;

pub use net::NetFn;
pub use process::ProcessFn;
use typhoon_ast as ast;
use typhoon_diag::{Diagnostic, Span};
pub(crate) use typhoon_std_sources::Targets;

use crate::check::{Checker, Flow};
use crate::hir;
use crate::types::{OpaqueKind, TypeId, TypeTable};

/// A built-in standard library function lowered via [`crate::hir::ExprKind::StdCall`]
/// (or [`crate::hir::Stmt::ProcessExit`] for `std.process.exit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum StdFn {
    /// `std.env.args() -> list<str>`.
    EnvArgs,
    /// `std.env.get(name: str) -> str | None` (RFC-0010 §4.6).
    EnvGet,
    /// `std.env.current_exe() -> Result<str, std.io.IoError>` (native only, RFC-0017 §4.8 #6).
    EnvCurrentExe,
    /// `std.io.read_stdin() -> Result<str, std.io.IoError>`.
    IoReadStdin,
    /// `std.io.read_stdin_bytes() -> Result<bytes, std.io.IoError>` (RFC-0010 §4.10).
    IoReadStdinBytes,
    /// `std.io.read_line() -> Result<str | None, std.io.IoError>`.
    IoReadLine,
    /// `std.io.write(data: bytes | str)` (RFC-0010 §4.2 #3).
    IoWrite,
    /// `std.io.write_err(data: bytes | str)` (RFC-0010 §4.2 #3).
    IoWriteErr,
    /// `std.io.flush()` (RFC-0010 §4.2 #5).
    IoFlush,
    /// `std.fs.read_text(path: str) -> Result<str, std.io.IoError>`.
    FsReadText,
    /// `std.fs.read_bytes(path: str) -> Result<bytes, std.io.IoError>` (RFC-0009 §4.9).
    FsReadBytes,
    /// `std.fs.write_text(path: str, text: str) -> Result<None, std.io.IoError>` (RFC-0010 §4.8).
    FsWriteText,
    /// `std.fs.write_bytes(path: str, data: bytes) -> Result<None, std.io.IoError>` (RFC-0010 §4.8).
    FsWriteBytes,
    /// `std.fs.list_dir(path: str) -> Result<list<str>, std.io.IoError>` (RFC-0010 §4.9).
    FsListDir,
    /// `std.fs.exists(path: str) -> bool` (RFC-0010 §4.9 #4).
    FsExists,
    /// `std.fs.is_file(path: str) -> bool` (RFC-0010 §4.9 #4).
    FsIsFile,
    /// `std.fs.is_dir(path: str) -> bool` (RFC-0010 §4.9 #4).
    FsIsDir,
    /// `std.fs.create_dir_all(path: str) -> Result<None, std.io.IoError>` (native only, RFC-0017 §4.8 #1).
    FsCreateDirAll,
    /// `std.fs.remove_file(path: str) -> Result<None, std.io.IoError>` (native only, RFC-0017 §4.8 #2).
    FsRemoveFile,
    /// `std.fs.remove_dir_all(path: str) -> Result<None, std.io.IoError>` (native only, RFC-0017 §4.8 #3).
    FsRemoveDirAll,
    /// `std.fs.make_temp_dir(prefix: str) -> Result<str, std.io.IoError>` (native only, RFC-0017 §4.8 #4).
    FsMakeTempDir,
    /// `std.fs.canonicalize(path: str) -> Result<str, std.io.IoError>` (native only, RFC-0017 §4.8 #5).
    FsCanonicalize,
    /// `std.io.IoError.message(self) -> str`.
    IoErrorMessage,
    /// `std.io.IoError.would_block(self) -> bool` (RFC-0013 §4.1).
    IoErrorWouldBlock,
    /// `std.io.IoError.not_found(self) -> bool` (RFC-0017 §4.7 #4).
    IoErrorNotFound,
    /// A `std.net` free function or opaque method (native only, RFC-0013 §4.1).
    Net(NetFn),
    /// A `std.process` subprocess function or opaque method (native only, RFC-0017 §4.1).
    Process(ProcessFn),
    /// `std.process.exit(code: int)` (diverging statement, RFC-0010 §4.3).
    ProcessExit,
    /// `std.signal.catch_shutdown()` (native only, RFC-0010 §4.5 #1).
    SignalCatchShutdown,
    /// `std.signal.shutdown_requested() -> bool` (native only, RFC-0010 §4.5 #2).
    SignalShutdownRequested,
    /// `std.time.time() -> float` (RFC-0010 §4.7 #2).
    TimeTime,
    /// `std.time.time_ns() -> int` (RFC-0010 §4.7 #1).
    TimeTimeNs,
    /// `std.time.monotonic() -> float` (RFC-0010 §4.7 #3).
    TimeMonotonic,
    /// `std.time.monotonic_ns() -> int` (RFC-0010 §4.7 #3).
    TimeMonotonicNs,
}

impl StdFn {
    /// The module path that owns this function (or its receiver type).
    pub fn module(self) -> &'static str {
        match self {
            StdFn::EnvArgs | StdFn::EnvGet | StdFn::EnvCurrentExe => "std.env",
            StdFn::IoReadStdin
            | StdFn::IoReadStdinBytes
            | StdFn::IoReadLine
            | StdFn::IoWrite
            | StdFn::IoWriteErr
            | StdFn::IoFlush
            | StdFn::IoErrorMessage
            | StdFn::IoErrorWouldBlock
            | StdFn::IoErrorNotFound => "std.io",
            StdFn::Net(_) => "std.net",
            StdFn::FsReadText
            | StdFn::FsReadBytes
            | StdFn::FsWriteText
            | StdFn::FsWriteBytes
            | StdFn::FsListDir
            | StdFn::FsExists
            | StdFn::FsIsFile
            | StdFn::FsIsDir
            | StdFn::FsCreateDirAll
            | StdFn::FsRemoveFile
            | StdFn::FsRemoveDirAll
            | StdFn::FsMakeTempDir
            | StdFn::FsCanonicalize => "std.fs",
            StdFn::Process(_) | StdFn::ProcessExit => "std.process",
            StdFn::SignalCatchShutdown | StdFn::SignalShutdownRequested => "std.signal",
            StdFn::TimeTime | StdFn::TimeTimeNs | StdFn::TimeMonotonic | StdFn::TimeMonotonicNs => {
                "std.time"
            }
        }
    }

    /// The bare function or method name.
    pub(crate) fn name(self) -> &'static str {
        match self {
            StdFn::EnvArgs => "args",
            StdFn::EnvGet => "get",
            StdFn::EnvCurrentExe => "current_exe",
            StdFn::IoReadStdin => "read_stdin",
            StdFn::IoReadStdinBytes => "read_stdin_bytes",
            StdFn::IoReadLine => "read_line",
            StdFn::IoWrite => "write",
            StdFn::IoWriteErr => "write_err",
            StdFn::IoFlush => "flush",
            StdFn::FsReadText => "read_text",
            StdFn::FsReadBytes => "read_bytes",
            StdFn::FsWriteText => "write_text",
            StdFn::FsWriteBytes => "write_bytes",
            StdFn::FsListDir => "list_dir",
            StdFn::FsExists => "exists",
            StdFn::FsIsFile => "is_file",
            StdFn::FsIsDir => "is_dir",
            StdFn::FsCreateDirAll => "create_dir_all",
            StdFn::FsRemoveFile => "remove_file",
            StdFn::FsRemoveDirAll => "remove_dir_all",
            StdFn::FsMakeTempDir => "make_temp_dir",
            StdFn::FsCanonicalize => "canonicalize",
            StdFn::IoErrorMessage => "message",
            StdFn::IoErrorWouldBlock => "would_block",
            StdFn::IoErrorNotFound => "not_found",
            StdFn::Net(f) => f.name(),
            StdFn::Process(f) => f.name(),
            StdFn::ProcessExit => "exit",
            StdFn::SignalCatchShutdown => "catch_shutdown",
            StdFn::SignalShutdownRequested => "shutdown_requested",
            StdFn::TimeTime => "time",
            StdFn::TimeTimeNs => "time_ns",
            StdFn::TimeMonotonic => "monotonic",
            StdFn::TimeMonotonicNs => "monotonic_ns",
        }
    }

    /// The qualified display name used in HIR dumps and diagnostics.
    pub fn qualified_name(self) -> &'static str {
        match self {
            StdFn::EnvArgs => "std.env.args",
            StdFn::EnvGet => "std.env.get",
            StdFn::EnvCurrentExe => "std.env.current_exe",
            StdFn::IoReadStdin => "std.io.read_stdin",
            StdFn::IoReadStdinBytes => "std.io.read_stdin_bytes",
            StdFn::IoReadLine => "std.io.read_line",
            StdFn::IoWrite => "std.io.write",
            StdFn::IoWriteErr => "std.io.write_err",
            StdFn::IoFlush => "std.io.flush",
            StdFn::FsReadText => "std.fs.read_text",
            StdFn::FsReadBytes => "std.fs.read_bytes",
            StdFn::FsWriteText => "std.fs.write_text",
            StdFn::FsWriteBytes => "std.fs.write_bytes",
            StdFn::FsListDir => "std.fs.list_dir",
            StdFn::FsExists => "std.fs.exists",
            StdFn::FsIsFile => "std.fs.is_file",
            StdFn::FsIsDir => "std.fs.is_dir",
            StdFn::FsCreateDirAll => "std.fs.create_dir_all",
            StdFn::FsRemoveFile => "std.fs.remove_file",
            StdFn::FsRemoveDirAll => "std.fs.remove_dir_all",
            StdFn::FsMakeTempDir => "std.fs.make_temp_dir",
            StdFn::FsCanonicalize => "std.fs.canonicalize",
            StdFn::IoErrorMessage => "std.io.IoError.message",
            StdFn::IoErrorWouldBlock => "std.io.IoError.would_block",
            StdFn::IoErrorNotFound => "std.io.IoError.not_found",
            StdFn::Net(f) => f.qualified_name(),
            StdFn::Process(f) => f.qualified_name(),
            StdFn::ProcessExit => "std.process.exit",
            StdFn::SignalCatchShutdown => "std.signal.catch_shutdown",
            StdFn::SignalShutdownRequested => "std.signal.shutdown_requested",
            StdFn::TimeTime => "std.time.time",
            StdFn::TimeTimeNs => "std.time.time_ns",
            StdFn::TimeMonotonic => "std.time.monotonic",
            StdFn::TimeMonotonicNs => "std.time.monotonic_ns",
        }
    }

    /// The parameter and return types of `self` in `types`.
    pub(crate) fn signature(self, types: &mut TypeTable) -> (Vec<TypeId>, TypeId) {
        let io_res = |t: &mut TypeTable, ok| {
            let err = t.opaque_ty(OpaqueKind::IoError);
            t.result_of(ok, err)
        };
        match self {
            StdFn::EnvArgs => (Vec::new(), types.list_of(TypeId::STR)),
            StdFn::EnvGet => (vec![TypeId::STR], types.optional_of(TypeId::STR)),
            StdFn::EnvCurrentExe => (Vec::new(), io_res(types, TypeId::STR)),
            StdFn::IoReadStdin => (Vec::new(), io_res(types, TypeId::STR)),
            StdFn::IoReadStdinBytes => (Vec::new(), io_res(types, TypeId::BYTES)),
            StdFn::IoReadLine => {
                let opt = types.optional_of(TypeId::STR);
                (Vec::new(), io_res(types, opt))
            }
            StdFn::IoWrite | StdFn::IoWriteErr => (vec![TypeId::BYTES], TypeId::UNIT),
            StdFn::IoFlush => (Vec::new(), TypeId::UNIT),
            StdFn::FsReadText | StdFn::FsMakeTempDir | StdFn::FsCanonicalize => {
                (vec![TypeId::STR], io_res(types, TypeId::STR))
            }
            StdFn::FsReadBytes => (vec![TypeId::STR], io_res(types, TypeId::BYTES)),
            StdFn::FsWriteText => (vec![TypeId::STR, TypeId::STR], io_res(types, TypeId::UNIT)),
            StdFn::FsWriteBytes => (
                vec![TypeId::STR, TypeId::BYTES],
                io_res(types, TypeId::UNIT),
            ),
            StdFn::FsListDir => {
                let names = types.list_of(TypeId::STR);
                (vec![TypeId::STR], io_res(types, names))
            }
            StdFn::FsExists | StdFn::FsIsFile | StdFn::FsIsDir => (vec![TypeId::STR], TypeId::BOOL),
            StdFn::FsCreateDirAll | StdFn::FsRemoveFile | StdFn::FsRemoveDirAll => {
                (vec![TypeId::STR], io_res(types, TypeId::UNIT))
            }
            StdFn::IoErrorMessage => (vec![types.opaque_ty(OpaqueKind::IoError)], TypeId::STR),
            StdFn::IoErrorWouldBlock | StdFn::IoErrorNotFound => {
                (vec![types.opaque_ty(OpaqueKind::IoError)], TypeId::BOOL)
            }
            StdFn::Net(f) => f.signature(types),
            StdFn::Process(f) => f.signature(types),
            StdFn::ProcessExit => (vec![TypeId::INT], TypeId::UNIT),
            StdFn::SignalCatchShutdown => (Vec::new(), TypeId::UNIT),
            StdFn::SignalShutdownRequested => (Vec::new(), TypeId::BOOL),
            StdFn::TimeTime | StdFn::TimeMonotonic => (Vec::new(), TypeId::FLOAT),
            StdFn::TimeTimeNs | StdFn::TimeMonotonicNs => (Vec::new(), TypeId::INT),
        }
    }
}

/// What a standard library module item is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StdItemKind {
    /// A free function in the module.
    Fn(StdFn),
    /// A built-in opaque type declared in the module.
    Type(OpaqueKind),
}

/// One row of the built-in standard library table (RFC-0006 §4.1 #2, §4.7 #2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct StdItem {
    /// Dotted module path, e.g. `"std.io"`.
    pub(crate) module: &'static str,
    /// Item name within the module, e.g. `"read_line"`.
    pub(crate) name: &'static str,
    /// Whether this item is a function or an opaque type.
    pub(crate) kind: StdItemKind,
    /// Which compilation targets support this item.
    pub(crate) targets: Targets,
}

/// Every built-in standard library module, in alphabetical order.
pub(crate) const STD_MODULES: &[&str] = &[
    "std.env",
    "std.fs",
    "std.io",
    "std.net",
    "std.process",
    "std.signal",
    "std.time",
];

/// Every item declared by the built-in standard library modules.
pub(crate) const STD_ITEMS: &[StdItem] = &[
    StdItem {
        module: "std.env",
        name: "args",
        kind: StdItemKind::Fn(StdFn::EnvArgs),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.env",
        name: "get",
        kind: StdItemKind::Fn(StdFn::EnvGet),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.env",
        name: "current_exe",
        kind: StdItemKind::Fn(StdFn::EnvCurrentExe),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.io",
        name: "read_stdin",
        kind: StdItemKind::Fn(StdFn::IoReadStdin),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "read_stdin_bytes",
        kind: StdItemKind::Fn(StdFn::IoReadStdinBytes),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "read_line",
        kind: StdItemKind::Fn(StdFn::IoReadLine),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "write",
        kind: StdItemKind::Fn(StdFn::IoWrite),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "write_err",
        kind: StdItemKind::Fn(StdFn::IoWriteErr),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "flush",
        kind: StdItemKind::Fn(StdFn::IoFlush),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.io",
        name: "IoError",
        kind: StdItemKind::Type(OpaqueKind::IoError),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "read_text",
        kind: StdItemKind::Fn(StdFn::FsReadText),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "read_bytes",
        kind: StdItemKind::Fn(StdFn::FsReadBytes),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "write_text",
        kind: StdItemKind::Fn(StdFn::FsWriteText),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "write_bytes",
        kind: StdItemKind::Fn(StdFn::FsWriteBytes),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "list_dir",
        kind: StdItemKind::Fn(StdFn::FsListDir),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "exists",
        kind: StdItemKind::Fn(StdFn::FsExists),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "is_file",
        kind: StdItemKind::Fn(StdFn::FsIsFile),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "is_dir",
        kind: StdItemKind::Fn(StdFn::FsIsDir),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.fs",
        name: "create_dir_all",
        kind: StdItemKind::Fn(StdFn::FsCreateDirAll),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.fs",
        name: "remove_file",
        kind: StdItemKind::Fn(StdFn::FsRemoveFile),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.fs",
        name: "remove_dir_all",
        kind: StdItemKind::Fn(StdFn::FsRemoveDirAll),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.fs",
        name: "make_temp_dir",
        kind: StdItemKind::Fn(StdFn::FsMakeTempDir),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.fs",
        name: "canonicalize",
        kind: StdItemKind::Fn(StdFn::FsCanonicalize),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.net",
        name: "TcpListener",
        kind: StdItemKind::Type(OpaqueKind::TcpListener),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.net",
        name: "TcpStream",
        kind: StdItemKind::Type(OpaqueKind::TcpStream),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.net",
        name: "Poller",
        kind: StdItemKind::Type(OpaqueKind::Poller),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.net",
        name: "PollEvent",
        kind: StdItemKind::Type(OpaqueKind::PollEvent),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.net",
        name: "listen",
        kind: StdItemKind::Fn(StdFn::Net(NetFn::Listen)),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.net",
        name: "connect",
        kind: StdItemKind::Fn(StdFn::Net(NetFn::Connect)),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.net",
        name: "poller",
        kind: StdItemKind::Fn(StdFn::Net(NetFn::Poller)),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.process",
        name: "exit",
        kind: StdItemKind::Fn(StdFn::ProcessExit),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.process",
        name: "command",
        kind: StdItemKind::Fn(StdFn::Process(ProcessFn::Command)),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.process",
        name: "Command",
        kind: StdItemKind::Type(OpaqueKind::Command),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.process",
        name: "Output",
        kind: StdItemKind::Type(OpaqueKind::Output),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.process",
        name: "ExitStatus",
        kind: StdItemKind::Type(OpaqueKind::ExitStatus),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.signal",
        name: "catch_shutdown",
        kind: StdItemKind::Fn(StdFn::SignalCatchShutdown),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.signal",
        name: "shutdown_requested",
        kind: StdItemKind::Fn(StdFn::SignalShutdownRequested),
        targets: Targets::NativeOnly,
    },
    StdItem {
        module: "std.time",
        name: "time",
        kind: StdItemKind::Fn(StdFn::TimeTime),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.time",
        name: "time_ns",
        kind: StdItemKind::Fn(StdFn::TimeTimeNs),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.time",
        name: "monotonic",
        kind: StdItemKind::Fn(StdFn::TimeMonotonic),
        targets: Targets::Both,
    },
    StdItem {
        module: "std.time",
        name: "monotonic_ns",
        kind: StdItemKind::Fn(StdFn::TimeMonotonicNs),
        targets: Targets::Both,
    },
];

/// Whether `path` names a built-in standard library module.
pub(crate) fn has_module(path: &str) -> bool {
    STD_MODULES.contains(&path)
}

/// Whether `path` is a standard module whose items are all native-only
/// (RFC-0006 §4.1 #6, RFC-0010 §4.5 #6).
pub(crate) fn is_native_only_module(path: &str) -> bool {
    has_module(path) && module_items(path).all(|item| item.targets == Targets::NativeOnly)
}

/// Every item declared by the standard module `module`.
pub(crate) fn module_items(module: &str) -> impl Iterator<Item = &'static StdItem> {
    STD_ITEMS.iter().filter(move |item| item.module == module)
}

/// Looks up the item `name` in the standard module `module`.
pub(crate) fn lookup_item(module: &str, name: &str) -> Option<&'static StdItem> {
    STD_ITEMS
        .iter()
        .find(|item| item.module == module && item.name == name)
}

/// Looks up a program-wide key such as `"std.fs.read_text"`.
pub(crate) fn lookup_key(key: &str) -> Option<&'static StdItem> {
    let (module, name) = key.rsplit_once('.')?;
    lookup_item(module, name)
}

/// Looks up a standard library function by its program-wide key.
pub(crate) fn lookup_fn(key: &str) -> Option<StdFn> {
    match lookup_key(key)?.kind {
        StdItemKind::Fn(func) => Some(func),
        StdItemKind::Type(_) => None,
    }
}

/// Looks up a standard library opaque type by its program-wide key.
pub(crate) fn lookup_type(key: &str) -> Option<OpaqueKind> {
    match lookup_key(key)?.kind {
        StdItemKind::Type(kind) => Some(kind),
        StdItemKind::Fn(_) => None,
    }
}

/// Finds an item named `name` in any standard module other than `exclude_module`,
/// for the "did you mean" help diagnostic (RFC-0006 §4.1 #4).
pub(crate) fn find_item_elsewhere(name: &str, exclude_module: &str) -> Option<&'static StdItem> {
    STD_ITEMS
        .iter()
        .find(|item| item.name == name && item.module != exclude_module)
}

impl Checker<'_> {
    /// Checks a call of the standard library item `item`: a function call, or
    /// an attempt to construct an opaque type.
    pub(crate) fn check_std_item_call(
        &mut self,
        item: &StdItem,
        callee_span: Span,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        if item.targets == Targets::NativeOnly {
            let module = self.module_of(span);
            let entry_import = self.modules.entry_import_of(module);
            let short_mod = item.module.strip_prefix("std.").unwrap_or(item.module);
            let display = format!("{short_mod}.{}", item.name);
            self.record_native_only(
                module,
                crate::ffi::NativeOnlyUse {
                    display,
                    source: item.module.to_string(),
                    span,
                    entry_import,
                    kind: crate::ffi::NativeOnlyKind::StdVirtual,
                    form: crate::ffi::NativeOnlyForm::Call,
                },
            );
        }
        match item.kind {
            StdItemKind::Fn(func) => self.check_std_call(func, args, span),
            StdItemKind::Type(kind) => self.reject_opaque_ctor(kind, callee_span, args, span),
        }
    }

    /// Checks a call to a built-in standard library function (RFC-0006 §4.7 #5–#6,
    /// RFC-0010 §4.1 #2, §4.3 #1).
    fn check_std_call(&mut self, func: StdFn, args: &[ast::Arg], span: Span) -> hir::Expr {
        if func == StdFn::ProcessExit {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error("`process.exit(...)` can only be used as a statement")
                    .with_label(span, "`exit` produces no value"),
            );
            return self.error_expr(span);
        }
        if matches!(func, StdFn::IoWrite | StdFn::IoWriteErr) {
            let Some(arg) = self.check_bytes_or_str_arg(func.module(), func.name(), args, span)
            else {
                return self.error_expr(span);
            };
            return hir::Expr {
                kind: hir::ExprKind::StdCall {
                    func,
                    args: vec![arg],
                },
                ty: TypeId::UNIT,
                span,
            };
        }
        let (param_tys, ret_ty) = func.signature(&mut self.types);
        let Some(checked) = self.builtin_args(func.module(), func.name(), args, &param_tys, span)
        else {
            return self.error_expr(span);
        };
        hir::Expr {
            kind: hir::ExprKind::StdCall {
                func,
                args: checked,
            },
            ty: ret_ty,
            span,
        }
    }

    /// The arguments of `expr` when it resolves to `std.process.exit` (through
    /// a module alias or item import) and no local shadows the callee
    /// (RFC-0010 §4.3 #1, §4.12 #2).
    pub(crate) fn std_process_exit_args<'e>(&self, expr: &'e ast::Expr) -> Option<&'e [ast::Arg]> {
        let ast::ExprKind::Call {
            callee,
            type_args: None,
            args,
        } = &expr.kind
        else {
            return None;
        };
        let ast::ExprKind::Name(name) = &callee.kind else {
            return None;
        };
        if self.fn_state.scope.get(name.as_str()).is_some() {
            return None;
        }
        (lookup_fn(&self.key_of(name)) == Some(StdFn::ProcessExit)).then_some(args.as_slice())
    }

    /// `process.exit(code)` as a diverging statement (RFC-0010 §4.3 #1).
    pub(crate) fn check_process_exit(
        &mut self,
        args: &[ast::Arg],
        span: Span,
    ) -> (Option<hir::Stmt>, Flow) {
        let Some(mut checked) =
            self.builtin_args("std.process", "exit", args, &[TypeId::INT], span)
        else {
            return (None, Flow::Diverges);
        };
        let Some(code) = checked.pop() else {
            return (None, Flow::Diverges);
        };
        (Some(hir::Stmt::ProcessExit(code)), Flow::Diverges)
    }

    /// `print(...)` and `eprint(...)` built-ins (DESIGN §4.6, RFC-0010 §4.2 #2).
    pub(crate) fn check_print(&mut self, stderr: bool, args: &[ast::Arg], span: Span) -> hir::Expr {
        let mut values = Vec::with_capacity(args.len());
        for arg in args {
            let value = self.check_expr(&arg.value);
            if value.ty == TypeId::UNIT {
                self.error(
                    Diagnostic::error("cannot print a value of type `None`")
                        .with_label(value.span, "this expression produces no value"),
                );
                continue;
            }
            if value.ty == TypeId::ERROR {
                continue;
            }
            // DESIGN §3.11: a class prints through `__repr__`.
            if !self.ensure_repr(value.ty, value.span) {
                self.not_printable(&value);
                continue;
            }
            values.push(value);
        }
        hir::Expr {
            kind: hir::ExprKind::Print {
                args: values,
                stderr,
            },
            ty: TypeId::UNIT,
            span,
        }
    }

    /// Reports a constructor call on an opaque built-in type such as `io.IoError(...)`
    /// (RFC-0006 §4.5 #2).
    fn reject_opaque_ctor(
        &mut self,
        kind: OpaqueKind,
        callee_span: Span,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        for arg in args {
            self.check_expr(&arg.value);
        }
        self.error(
            Diagnostic::error(format!(
                "the type `{}` has no constructor",
                kind.qualified_name()
            ))
            .with_label(callee_span, "cannot be constructed"),
        );
        self.error_expr(span)
    }

    /// Formats the diagnostic when two values of an opaque standard type are
    /// compared with `==`, `!=`, `<`, `<=`, `>`, or `>=` (RFC-0006 §4.5 #3,
    /// RFC-0013 §4.3).
    pub(crate) fn opaque_compare_error(
        &self,
        kind: OpaqueKind,
        op: &str,
        op_span: Span,
    ) -> Diagnostic {
        let name = kind.qualified_name();
        let diag = Diagnostic::error(format!("`{name}` values cannot be compared with `{op}`"))
            .with_label(
                op_span,
                format!("`{name}` implements neither `Eq` nor `Ord`"),
            );
        if kind == OpaqueKind::IoError {
            diag.with_help("compare their messages instead: `a.message() == b.message()`")
        } else {
            diag
        }
    }

    /// Records a native-only method call on a native-only opaque standard type
    /// (RFC-0017 §4.9 #2).
    fn record_opaque_native_only(&mut self, kind: OpaqueKind, func: StdFn, span: Span) {
        if !kind.is_native_only() {
            return;
        }
        let module = self.module_of(span);
        let entry_import = self.modules.entry_import_of(module);
        let display = func
            .qualified_name()
            .strip_prefix("std.")
            .unwrap_or(func.qualified_name())
            .to_string();
        self.record_native_only(
            module,
            crate::ffi::NativeOnlyUse {
                display,
                source: func.module().to_string(),
                span,
                entry_import,
                kind: crate::ffi::NativeOnlyKind::StdVirtual,
                form: crate::ffi::NativeOnlyForm::Call,
            },
        );
    }

    /// Type-checks the non-receiver arguments of an opaque method call.
    fn check_opaque_method_args(
        &mut self,
        kind: OpaqueKind,
        func: StdFn,
        name: &str,
        args: &[ast::Arg],
        param_tys: &[TypeId],
        span: Span,
    ) -> Option<Vec<hir::Expr>> {
        match func {
            StdFn::Net(NetFn::StreamWrite)
            | StdFn::Process(ProcessFn::CmdArg | ProcessFn::CmdStdin) => self
                .check_bytes_or_str_arg(kind.qualified_name(), name, args, span)
                .map(|data| vec![data]),
            StdFn::Net(NetFn::StreamWriteFrom) => self.check_bytes_or_str_plus_args(
                kind.qualified_name(),
                name,
                args,
                &[TypeId::INT],
                span,
            ),
            _ => {
                let tail = param_tys.get(1..).unwrap_or(&[]);
                self.builtin_args(kind.qualified_name(), name, args, tail, span)
            }
        }
    }

    /// Checks a method call on an opaque built-in type (RFC-0006 §4.5 #2, §4.7 #5,
    /// RFC-0013 §4.1, §4.3, RFC-0017 §4.9 #2).
    pub(crate) fn check_opaque_method(
        &mut self,
        recv: hir::Expr,
        kind: OpaqueKind,
        name: &ast::Ident,
        args: &[ast::Arg],
        span: Span,
    ) -> hir::Expr {
        let Some(func) = lookup_opaque_method(kind, name.as_str()) else {
            for arg in args {
                self.check_expr(&arg.value);
            }
            self.error(
                Diagnostic::error(format!(
                    "`{}` has no method `{}`",
                    kind.qualified_name(),
                    name.as_str()
                ))
                .with_label(name.span, "unknown method"),
            );
            return self.error_expr(span);
        };
        self.record_opaque_native_only(kind, func, span);
        let (param_tys, ret_ty) = func.signature(&mut self.types);
        let Some(checked) =
            self.check_opaque_method_args(kind, func, name.as_str(), args, &param_tys, span)
        else {
            return self.error_expr(span);
        };
        let mut all_args = Vec::with_capacity(1 + checked.len());
        all_args.push(recv);
        all_args.extend(checked);
        hir::Expr {
            kind: hir::ExprKind::StdCall {
                func,
                args: all_args,
            },
            ty: ret_ty,
            span,
        }
    }
}

/// Resolves a method name on a built-in opaque type to its [`StdFn`] variant.
fn lookup_opaque_method(kind: OpaqueKind, name: &str) -> Option<StdFn> {
    match kind {
        OpaqueKind::IoError => match name {
            "message" => Some(StdFn::IoErrorMessage),
            "would_block" => Some(StdFn::IoErrorWouldBlock),
            "not_found" => Some(StdFn::IoErrorNotFound),
            _ => None,
        },
        OpaqueKind::TcpListener
        | OpaqueKind::TcpStream
        | OpaqueKind::Poller
        | OpaqueKind::PollEvent => net::lookup_opaque_method(kind, name).map(StdFn::Net),
        OpaqueKind::Command | OpaqueKind::Output | OpaqueKind::ExitStatus => {
            process::lookup_opaque_method(kind, name).map(StdFn::Process)
        }
    }
}

#[cfg(test)]
#[path = "stdlib_tests.rs"]
mod tests;
