//! Native LLVM IR lowering for `std.net` built-in functions and opaque methods
//! (RFC-0013 §4.9 #2).

use typhoon_sema::hir;
use typhoon_sema::types::TypeId;

use super::Emitter;
use super::result::PtrCallSpec;

const DECL_NET_LISTEN: &str = "declare ptr @ty_net_listen(ptr nocapture readonly, ptr) nounwind";
const DECL_NET_CONNECT: &str =
    "declare ptr @ty_net_connect(ptr nocapture readonly, i64, ptr) nounwind";
const DECL_NET_POLLER_NEW: &str = "declare ptr @ty_net_poller_new(ptr) nounwind";
const DECL_NET_ACCEPT: &str = "declare ptr @ty_net_listener_accept(ptr, ptr) nounwind";
const DECL_NET_LOCAL_ADDR: &str = "declare ptr @ty_net_listener_local_addr(ptr, ptr) nounwind";
const DECL_NET_LISTENER_CLOSE: &str = "declare void @ty_net_listener_close(ptr) nounwind";
const DECL_NET_READ_INTO: &str =
    "declare ptr @ty_net_stream_read_into(ptr, ptr, i64, ptr) nounwind";
const DECL_NET_WRITE_FROM: &str =
    "declare ptr @ty_net_stream_write_from(ptr, ptr nocapture readonly, i64, i64, ptr) nounwind";
const DECL_NET_SHUTDOWN_WRITE: &str = "declare ptr @ty_net_stream_shutdown_write(ptr) nounwind";
const DECL_NET_PEER_ADDR: &str = "declare ptr @ty_net_stream_peer_addr(ptr, ptr) nounwind";
const DECL_NET_STREAM_CLOSE: &str = "declare void @ty_net_stream_close(ptr) nounwind";
const DECL_NET_POLLER_REG_LISTENER: &str =
    "declare ptr @ty_net_poller_register_listener(ptr, ptr, i64) nounwind";
const DECL_NET_POLLER_REG: &str =
    "declare ptr @ty_net_poller_register(ptr, ptr, i64, i8, i8) nounwind";
const DECL_NET_POLLER_MODIFY: &str = "declare ptr @ty_net_poller_modify(ptr, i64, i8, i8) nounwind";
const DECL_NET_POLLER_UNREG: &str = "declare void @ty_net_poller_unregister(ptr, i64) nounwind";
const DECL_NET_POLLER_WAIT: &str = "declare ptr @ty_net_poller_wait(ptr, i64, ptr) nounwind";
const DECL_NET_POLLER_CLOSE: &str = "declare void @ty_net_poller_close(ptr) nounwind";
const DECL_NET_EVENT_TOKEN: &str = "declare i64 @ty_net_event_token(ptr) nounwind";
const DECL_NET_EVENT_READABLE: &str = "declare i8 @ty_net_event_is_readable(ptr) nounwind";
const DECL_NET_EVENT_WRITABLE: &str = "declare i8 @ty_net_event_is_writable(ptr) nounwind";

impl<'p> Emitter<'p> {
    /// Emits a call to a `std.net` free function or opaque method.
    pub(super) fn emit_net_call(
        &mut self,
        func: &'p hir::Function,
        net_fn: hir::NetFn,
        args: &[hir::Expr],
        ty: TypeId,
    ) -> String {
        use hir::NetFn as N;
        let ptr_call = |this: &mut Self, decl, sym| {
            this.std_ptr_call(func, args, PtrCallSpec::fallible(decl, sym, ty))
        };
        match net_fn {
            N::Listen => ptr_call(self, DECL_NET_LISTEN, "ty_net_listen"),
            N::Connect => self.emit_net_ptr_i64_out(
                func,
                &args[0],
                &args[1],
                ty,
                DECL_NET_CONNECT,
                "ty_net_connect",
            ),
            N::Poller => ptr_call(self, DECL_NET_POLLER_NEW, "ty_net_poller_new"),
            N::ListenerAccept => ptr_call(self, DECL_NET_ACCEPT, "ty_net_listener_accept"),
            N::ListenerLocalAddr => {
                ptr_call(self, DECL_NET_LOCAL_ADDR, "ty_net_listener_local_addr")
            }
            N::ListenerClose => {
                self.std_void_call(func, args, DECL_NET_LISTENER_CLOSE, "ty_net_listener_close")
            }
            N::StreamReadInto => self.emit_net_read_into(func, &args[0], &args[1], &args[2], ty),
            N::StreamWrite => self.emit_net_write_from(func, args, ty, false),
            N::StreamWriteFrom => self.emit_net_write_from(func, args, ty, true),
            N::StreamShutdownWrite => self.std_fallible_unit_call(
                func,
                args,
                ty,
                DECL_NET_SHUTDOWN_WRITE,
                "ty_net_stream_shutdown_write",
            ),
            N::StreamPeerAddr => ptr_call(self, DECL_NET_PEER_ADDR, "ty_net_stream_peer_addr"),
            N::StreamClose => {
                self.std_void_call(func, args, DECL_NET_STREAM_CLOSE, "ty_net_stream_close")
            }
            N::PollerRegisterListener => {
                self.emit_poller_register_listener(func, &args[0], &args[1], &args[2], ty)
            }
            N::PollerRegister => self.emit_poller_register(func, args, ty),
            N::PollerModify => self.emit_poller_modify(func, args, ty),
            N::PollerUnregister => self.emit_poller_unregister(func, &args[0], &args[1]),
            N::PollerWait => self.emit_net_ptr_i64_out(
                func,
                &args[0],
                &args[1],
                ty,
                DECL_NET_POLLER_WAIT,
                "ty_net_poller_wait",
            ),
            N::PollerClose => {
                self.std_void_call(func, args, DECL_NET_POLLER_CLOSE, "ty_net_poller_close")
            }
            N::EventToken => self.emit_event_token(func, &args[0]),
            N::EventIsReadable => self.emit_event_flag(
                func,
                &args[0],
                DECL_NET_EVENT_READABLE,
                "ty_net_event_is_readable",
            ),
            N::EventIsWritable => self.emit_event_flag(
                func,
                &args[0],
                DECL_NET_EVENT_WRITABLE,
                "ty_net_event_is_writable",
            ),
        }
    }

    fn zext_bool_to_i8(&mut self, func: &'p hir::Function, arg: &hir::Expr) -> String {
        let val = self.expr(func, arg);
        let wide = self.fresh();
        self.emit(&format!("{wide} = zext i1 {val} to i8"));
        wide
    }

    fn emit_net_ptr_i64_out(
        &mut self,
        func: &'p hir::Function,
        ptr_arg: &hir::Expr,
        int_arg: &hir::Expr,
        ty: TypeId,
        decl: &'static str,
        symbol: &str,
    ) -> String {
        let first = self.expr(func, ptr_arg);
        let second = self.expr(func, int_arg);
        self.decls.insert(decl);
        let slot = self.scratch("ptr", 8);
        self.emit(&format!("store ptr null, ptr {slot}, align 8"));
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @{symbol}(ptr {first}, i64 {second}, ptr {slot})"
        ));
        self.fallible_result(ty, "ptr", &slot, error)
    }

    fn emit_net_read_into(
        &mut self,
        func: &'p hir::Function,
        stream_arg: &hir::Expr,
        buf_arg: &hir::Expr,
        max_arg: &hir::Expr,
        ty: TypeId,
    ) -> String {
        let stream = self.expr(func, stream_arg);
        let buf = self.expr(func, buf_arg);
        let max = self.expr(func, max_arg);
        self.decls.insert(DECL_NET_READ_INTO);
        let slot = self.scratch("i64", 8);
        self.emit(&format!("store i64 0, ptr {slot}, align 8"));
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @ty_net_stream_read_into(ptr {stream}, ptr {buf}, i64 {max}, ptr {slot})"
        ));
        self.fallible_result(ty, "i64", &slot, error)
    }

    fn emit_net_write_from(
        &mut self,
        func: &'p hir::Function,
        args: &[hir::Expr],
        ty: TypeId,
        has_start: bool,
    ) -> String {
        let stream = self.expr(func, &args[0]);
        let data = self.expr(func, &args[1]);
        let (ptr, len) = self.bytes_arg_parts(args[1].ty, &data);
        let start = if has_start {
            self.expr(func, &args[2])
        } else {
            "0".to_string()
        };
        self.decls.insert(DECL_NET_WRITE_FROM);
        let slot = self.scratch("i64", 8);
        self.emit(&format!("store i64 0, ptr {slot}, align 8"));
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @ty_net_stream_write_from(ptr {stream}, ptr {ptr}, i64 {len}, i64 {start}, ptr {slot})"
        ));
        self.fallible_result(ty, "i64", &slot, error)
    }

    fn emit_poller_register_listener(
        &mut self,
        func: &'p hir::Function,
        poller_arg: &hir::Expr,
        ln_arg: &hir::Expr,
        token_arg: &hir::Expr,
        ty: TypeId,
    ) -> String {
        let p = self.expr(func, poller_arg);
        let ln = self.expr(func, ln_arg);
        let token = self.expr(func, token_arg);
        self.decls.insert(DECL_NET_POLLER_REG_LISTENER);
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @ty_net_poller_register_listener(ptr {p}, ptr {ln}, i64 {token})"
        ));
        self.fallible_unit_result(ty, error)
    }

    fn emit_poller_register(
        &mut self,
        func: &'p hir::Function,
        args: &[hir::Expr],
        ty: TypeId,
    ) -> String {
        let p = self.expr(func, &args[0]);
        let s = self.expr(func, &args[1]);
        let token = self.expr(func, &args[2]);
        let readable = self.zext_bool_to_i8(func, &args[3]);
        let writable = self.zext_bool_to_i8(func, &args[4]);
        self.decls.insert(DECL_NET_POLLER_REG);
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @ty_net_poller_register(ptr {p}, ptr {s}, i64 {token}, i8 {readable}, i8 {writable})"
        ));
        self.fallible_unit_result(ty, error)
    }

    fn emit_poller_modify(
        &mut self,
        func: &'p hir::Function,
        args: &[hir::Expr],
        ty: TypeId,
    ) -> String {
        let p = self.expr(func, &args[0]);
        let token = self.expr(func, &args[1]);
        let readable = self.zext_bool_to_i8(func, &args[2]);
        let writable = self.zext_bool_to_i8(func, &args[3]);
        self.decls.insert(DECL_NET_POLLER_MODIFY);
        let error = self.fresh();
        self.emit(&format!(
            "{error} = call ptr @ty_net_poller_modify(ptr {p}, i64 {token}, i8 {readable}, i8 {writable})"
        ));
        self.fallible_unit_result(ty, error)
    }

    fn emit_poller_unregister(
        &mut self,
        func: &'p hir::Function,
        poller_arg: &hir::Expr,
        token_arg: &hir::Expr,
    ) -> String {
        let p = self.expr(func, poller_arg);
        let token = self.expr(func, token_arg);
        self.decls.insert(DECL_NET_POLLER_UNREG);
        self.emit(&format!(
            "call void @ty_net_poller_unregister(ptr {p}, i64 {token})"
        ));
        String::new()
    }

    fn emit_event_token(&mut self, func: &'p hir::Function, ev_arg: &hir::Expr) -> String {
        let ev = self.expr(func, ev_arg);
        self.decls.insert(DECL_NET_EVENT_TOKEN);
        let out = self.fresh();
        self.emit(&format!("{out} = call i64 @ty_net_event_token(ptr {ev})"));
        out
    }

    fn emit_event_flag(
        &mut self,
        func: &'p hir::Function,
        ev_arg: &hir::Expr,
        decl: &'static str,
        symbol: &str,
    ) -> String {
        let ev = self.expr(func, ev_arg);
        self.decls.insert(decl);
        let raw = self.fresh();
        self.emit(&format!("{raw} = call i8 @{symbol}(ptr {ev})"));
        self.binop("icmp ne", "i8", &raw, "0")
    }
}
