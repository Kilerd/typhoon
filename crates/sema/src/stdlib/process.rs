//! `std.process` built-in subprocess functions, opaque methods, and type
//! signatures (RFC-0017 §4.1–§4.2).

use crate::types::{OpaqueKind, TypeId, TypeTable};

/// A built-in `std.process` subprocess function or opaque method (native only,
/// RFC-0017 §4.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProcessFn {
    /// `std.process.command(program: str) -> Command`.
    Command,
    /// `std.process.Command.arg(self, value: bytes | str) -> Command`.
    CmdArg,
    /// `std.process.Command.args(self, items: list<str>) -> Command`.
    CmdArgs,
    /// `std.process.Command.stdin(self, data: bytes | str) -> Command`.
    CmdStdin,
    /// `std.process.Command.env(self, name: str, value: str) -> Command`.
    CmdEnv,
    /// `std.process.Command.env_clear(self) -> Command`.
    CmdEnvClear,
    /// `std.process.Command.output(self) -> Result<Output, IoError>`.
    CmdOutput,
    /// `std.process.Command.status(self) -> Result<ExitStatus, IoError>`.
    CmdStatus,
    /// `std.process.Output.status(self) -> ExitStatus`.
    OutputStatus,
    /// `std.process.Output.stdout(self) -> bytes`.
    OutputStdout,
    /// `std.process.Output.stderr(self) -> bytes`.
    OutputStderr,
    /// `std.process.ExitStatus.code(self) -> int | None`.
    StatusCode,
    /// `std.process.ExitStatus.signal(self) -> int | None`.
    StatusSignal,
    /// `std.process.ExitStatus.success(self) -> bool`.
    StatusSuccess,
    /// `std.process.ExitStatus.exit_code(self) -> int`.
    StatusExitCode,
}

impl ProcessFn {
    /// The bare function or method name.
    pub(crate) fn name(self) -> &'static str {
        match self {
            ProcessFn::Command => "command",
            ProcessFn::CmdArg => "arg",
            ProcessFn::CmdArgs => "args",
            ProcessFn::CmdStdin => "stdin",
            ProcessFn::CmdEnv => "env",
            ProcessFn::CmdEnvClear => "env_clear",
            ProcessFn::CmdOutput => "output",
            ProcessFn::CmdStatus | ProcessFn::OutputStatus => "status",
            ProcessFn::OutputStdout => "stdout",
            ProcessFn::OutputStderr => "stderr",
            ProcessFn::StatusCode => "code",
            ProcessFn::StatusSignal => "signal",
            ProcessFn::StatusSuccess => "success",
            ProcessFn::StatusExitCode => "exit_code",
        }
    }

    /// The qualified display name used in HIR dumps and diagnostics.
    pub fn qualified_name(self) -> &'static str {
        match self {
            ProcessFn::Command => "std.process.command",
            ProcessFn::CmdArg => "std.process.Command.arg",
            ProcessFn::CmdArgs => "std.process.Command.args",
            ProcessFn::CmdStdin => "std.process.Command.stdin",
            ProcessFn::CmdEnv => "std.process.Command.env",
            ProcessFn::CmdEnvClear => "std.process.Command.env_clear",
            ProcessFn::CmdOutput => "std.process.Command.output",
            ProcessFn::CmdStatus => "std.process.Command.status",
            ProcessFn::OutputStatus => "std.process.Output.status",
            ProcessFn::OutputStdout => "std.process.Output.stdout",
            ProcessFn::OutputStderr => "std.process.Output.stderr",
            ProcessFn::StatusCode => "std.process.ExitStatus.code",
            ProcessFn::StatusSignal => "std.process.ExitStatus.signal",
            ProcessFn::StatusSuccess => "std.process.ExitStatus.success",
            ProcessFn::StatusExitCode => "std.process.ExitStatus.exit_code",
        }
    }

    /// The parameter and return types of `self` in `types`.
    pub(crate) fn signature(self, types: &mut TypeTable) -> (Vec<TypeId>, TypeId) {
        let io_res = |t: &mut TypeTable, ok| {
            let err = t.opaque_ty(OpaqueKind::IoError);
            t.result_of(ok, err)
        };
        let cmd = |t: &mut TypeTable| t.opaque_ty(OpaqueKind::Command);
        let out = |t: &mut TypeTable| t.opaque_ty(OpaqueKind::Output);
        let st = |t: &mut TypeTable| t.opaque_ty(OpaqueKind::ExitStatus);
        match self {
            ProcessFn::Command => (vec![TypeId::STR], cmd(types)),
            ProcessFn::CmdArg | ProcessFn::CmdStdin => {
                let c = cmd(types);
                (vec![c, TypeId::BYTES], c)
            }
            ProcessFn::CmdArgs => {
                let c = cmd(types);
                let items = types.list_of(TypeId::STR);
                (vec![c, items], c)
            }
            ProcessFn::CmdEnv => {
                let c = cmd(types);
                (vec![c, TypeId::STR, TypeId::STR], c)
            }
            ProcessFn::CmdEnvClear => {
                let c = cmd(types);
                (vec![c], c)
            }
            ProcessFn::CmdOutput => {
                let (c, o) = (cmd(types), out(types));
                (vec![c], io_res(types, o))
            }
            ProcessFn::CmdStatus => {
                let (c, s) = (cmd(types), st(types));
                (vec![c], io_res(types, s))
            }
            ProcessFn::OutputStatus => (vec![out(types)], st(types)),
            ProcessFn::OutputStdout | ProcessFn::OutputStderr => (vec![out(types)], TypeId::BYTES),
            ProcessFn::StatusCode | ProcessFn::StatusSignal => {
                let s = st(types);
                (vec![s], types.optional_of(TypeId::INT))
            }
            ProcessFn::StatusSuccess => (vec![st(types)], TypeId::BOOL),
            ProcessFn::StatusExitCode => (vec![st(types)], TypeId::INT),
        }
    }
}

/// Resolves a method name on a `std.process` opaque type to its [`ProcessFn`]
/// variant.
pub(super) fn lookup_opaque_method(kind: OpaqueKind, name: &str) -> Option<ProcessFn> {
    match (kind, name) {
        (OpaqueKind::Command, "arg") => Some(ProcessFn::CmdArg),
        (OpaqueKind::Command, "args") => Some(ProcessFn::CmdArgs),
        (OpaqueKind::Command, "stdin") => Some(ProcessFn::CmdStdin),
        (OpaqueKind::Command, "env") => Some(ProcessFn::CmdEnv),
        (OpaqueKind::Command, "env_clear") => Some(ProcessFn::CmdEnvClear),
        (OpaqueKind::Command, "output") => Some(ProcessFn::CmdOutput),
        (OpaqueKind::Command, "status") => Some(ProcessFn::CmdStatus),
        (OpaqueKind::Output, "status") => Some(ProcessFn::OutputStatus),
        (OpaqueKind::Output, "stdout") => Some(ProcessFn::OutputStdout),
        (OpaqueKind::Output, "stderr") => Some(ProcessFn::OutputStderr),
        (OpaqueKind::ExitStatus, "code") => Some(ProcessFn::StatusCode),
        (OpaqueKind::ExitStatus, "signal") => Some(ProcessFn::StatusSignal),
        (OpaqueKind::ExitStatus, "success") => Some(ProcessFn::StatusSuccess),
        (OpaqueKind::ExitStatus, "exit_code") => Some(ProcessFn::StatusExitCode),
        _ => None,
    }
}
