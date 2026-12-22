//! Native LLVM IR lowering for `std.process` synchronous subprocess functions
//! and opaque methods (RFC-0017 §4.10 #2).

use typhoon_sema::hir;
use typhoon_sema::types::TypeId;

use super::Emitter;
use super::result::{PtrCallReturn, PtrCallSpec};

const DECL_PROC_COMMAND: &str = "declare ptr @ty_process_command(ptr) nounwind";
const DECL_PROC_CMD_ARG: &str =
    "declare ptr @ty_process_cmd_arg(ptr, ptr nocapture readonly, i64) nounwind";
const DECL_PROC_CMD_ARGS: &str = "declare ptr @ty_process_cmd_args(ptr, ptr) nounwind";
const DECL_PROC_CMD_STDIN: &str = "declare ptr @ty_process_cmd_stdin(ptr, ptr, i8) nounwind";
const DECL_PROC_CMD_ENV: &str = "declare ptr @ty_process_cmd_env(ptr, ptr, ptr) nounwind";
const DECL_PROC_CMD_ENV_CLEAR: &str = "declare ptr @ty_process_cmd_env_clear(ptr) nounwind";
const DECL_PROC_CMD_OUTPUT: &str = "declare ptr @ty_process_cmd_output(ptr, ptr) nounwind";
const DECL_PROC_CMD_STATUS: &str = "declare ptr @ty_process_cmd_status(ptr, ptr) nounwind";
const DECL_PROC_OUTPUT_STATUS: &str = "declare ptr @ty_process_output_status(ptr) nounwind";
const DECL_PROC_OUTPUT_STDOUT: &str = "declare ptr @ty_process_output_stdout(ptr) nounwind";
const DECL_PROC_OUTPUT_STDERR: &str = "declare ptr @ty_process_output_stderr(ptr) nounwind";
const DECL_PROC_STATUS_CODE: &str = "declare i64 @ty_process_status_code(ptr) nounwind";
const DECL_PROC_STATUS_SIGNAL: &str = "declare i64 @ty_process_status_signal(ptr) nounwind";
const DECL_PROC_STATUS_SUCCESS: &str = "declare i8 @ty_process_status_success(ptr) nounwind";
const DECL_PROC_STATUS_EXIT_CODE: &str = "declare i64 @ty_process_status_exit_code(ptr) nounwind";

impl<'p> Emitter<'p> {
    /// Emits a call to a `std.process` subprocess function or opaque method.
    pub(super) fn emit_process_call(
        &mut self,
        func: &'p hir::Function,
        proc_fn: hir::ProcessFn,
        args: &[hir::Expr],
        ty: TypeId,
    ) -> String {
        use hir::ProcessFn as P;
        let direct = |this: &mut Self, decl, symbol| {
            this.std_ptr_call(
                func,
                args,
                PtrCallSpec {
                    decl,
                    symbol,
                    ret: PtrCallReturn::Direct,
                },
            )
        };
        let fallible = |this: &mut Self, decl, symbol| {
            this.std_ptr_call(func, args, PtrCallSpec::fallible(decl, symbol, ty))
        };
        match proc_fn {
            P::Command => direct(self, DECL_PROC_COMMAND, "ty_process_command"),
            P::CmdArg => self.emit_process_cmd_arg(func, &args[0], &args[1]),
            P::CmdArgs => direct(self, DECL_PROC_CMD_ARGS, "ty_process_cmd_args"),
            P::CmdStdin => self.emit_process_cmd_stdin(func, &args[0], &args[1]),
            P::CmdEnv => direct(self, DECL_PROC_CMD_ENV, "ty_process_cmd_env"),
            P::CmdEnvClear => direct(self, DECL_PROC_CMD_ENV_CLEAR, "ty_process_cmd_env_clear"),
            P::CmdOutput => fallible(self, DECL_PROC_CMD_OUTPUT, "ty_process_cmd_output"),
            P::CmdStatus => fallible(self, DECL_PROC_CMD_STATUS, "ty_process_cmd_status"),
            P::OutputStatus => direct(self, DECL_PROC_OUTPUT_STATUS, "ty_process_output_status"),
            P::OutputStdout => direct(self, DECL_PROC_OUTPUT_STDOUT, "ty_process_output_stdout"),
            P::OutputStderr => direct(self, DECL_PROC_OUTPUT_STDERR, "ty_process_output_stderr"),
            P::StatusCode => self.emit_process_opt_int(
                func,
                &args[0],
                DECL_PROC_STATUS_CODE,
                "ty_process_status_code",
            ),
            P::StatusSignal => self.emit_process_opt_int(
                func,
                &args[0],
                DECL_PROC_STATUS_SIGNAL,
                "ty_process_status_signal",
            ),
            P::StatusSuccess => self.emit_process_status_success(func, &args[0]),
            P::StatusExitCode => self.emit_process_status_exit_code(func, &args[0]),
        }
    }

    fn emit_process_cmd_arg(
        &mut self,
        func: &'p hir::Function,
        cmd_arg: &hir::Expr,
        val_arg: &hir::Expr,
    ) -> String {
        let cmd = self.expr(func, cmd_arg);
        let val = self.expr(func, val_arg);
        let (ptr, len) = self.bytes_arg_parts(val_arg.ty, &val);
        self.decls.insert(DECL_PROC_CMD_ARG);
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_process_cmd_arg(ptr {cmd}, ptr {ptr}, i64 {len})"
        ));
        out
    }

    fn emit_process_cmd_stdin(
        &mut self,
        func: &'p hir::Function,
        cmd_arg: &hir::Expr,
        val_arg: &hir::Expr,
    ) -> String {
        let cmd = self.expr(func, cmd_arg);
        let val = self.expr(func, val_arg);
        let is_str = if val_arg.ty == TypeId::STR { "1" } else { "0" };
        self.decls.insert(DECL_PROC_CMD_STDIN);
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call ptr @ty_process_cmd_stdin(ptr {cmd}, ptr {val}, i8 {is_str})"
        ));
        out
    }

    /// Calls a `ty_process_status_*` sentinel helper returning `>= 0` for a
    /// present value or `-1` for `None`, and packs `{ i8, i64 }` directly in
    /// registers (RFC-0017 §4.10 #2).
    fn emit_process_opt_int(
        &mut self,
        func: &'p hir::Function,
        st_arg: &hir::Expr,
        decl: &'static str,
        symbol: &str,
    ) -> String {
        let st = self.expr(func, st_arg);
        self.decls.insert(decl);
        let raw = self.fresh();
        self.emit(&format!("{raw} = call i64 @{symbol}(ptr {st})"));
        let present = self.binop("icmp sge", "i64", &raw, "0");
        let tag = self.fresh();
        self.emit(&format!("{tag} = zext i1 {present} to i8"));
        let payload = self.fresh();
        self.emit(&format!(
            "{payload} = select i1 {present}, i64 {raw}, i64 0"
        ));
        let r0 = self.fresh();
        self.emit(&format!(
            "{r0} = insertvalue {{ i8, i64 }} poison, i8 {tag}, 0"
        ));
        let r1 = self.fresh();
        self.emit(&format!(
            "{r1} = insertvalue {{ i8, i64 }} {r0}, i64 {payload}, 1"
        ));
        r1
    }

    fn emit_process_status_success(
        &mut self,
        func: &'p hir::Function,
        st_arg: &hir::Expr,
    ) -> String {
        let st = self.expr(func, st_arg);
        self.decls.insert(DECL_PROC_STATUS_SUCCESS);
        let raw = self.fresh();
        self.emit(&format!(
            "{raw} = call i8 @ty_process_status_success(ptr {st})"
        ));
        self.binop("icmp ne", "i8", &raw, "0")
    }

    fn emit_process_status_exit_code(
        &mut self,
        func: &'p hir::Function,
        st_arg: &hir::Expr,
    ) -> String {
        let st = self.expr(func, st_arg);
        self.decls.insert(DECL_PROC_STATUS_EXIT_CODE);
        let out = self.fresh();
        self.emit(&format!(
            "{out} = call i64 @ty_process_status_exit_code(ptr {st})"
        ));
        out
    }
}
