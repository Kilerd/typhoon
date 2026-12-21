//! LLVM IR tests for RFC-0013 `IoError.would_block()` inlining and zero-diff
//! unused `std.net` imports (§4.9 #1, #3).

#[test]
fn io_error_would_block_is_inlined_without_runtime_call() {
    let src = "\
import std.fs;

fn main() {
    let r = fs.read_text(\"missing.txt\");
    if r is Err {
        print(r.would_block());
    }
}
";
    let ir = typhoon_codegen::compile_to_llvm_ir("wb.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert!(
        !ir.contains("would_block"),
        "would_block must be inlined with no runtime declaration:\n{ir}"
    );
    assert!(
        ir.contains("load i64, ptr") && ir.contains("icmp eq i64") && ir.contains(", 7"),
        "expected inline load i64 + icmp eq ..., 7:\n{ir}"
    );
}

#[test]
fn unused_std_net_import_leaves_ir_unchanged() {
    let plain = typhoon_codegen::compile_to_llvm_ir("main.ty", "fn main() {\n    print(1);\n}\n")
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let with_net = typhoon_codegen::compile_to_llvm_ir(
        "main.ty",
        "import std.net;\n\nfn main() {\n    print(1);\n}\n",
    )
    .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert_eq!(with_net, plain);
}

#[test]
fn poller_and_poll_event_lower_to_expected_runtime_symbols() {
    let src = "\
import std.io;
import std.net;

fn check(ln: net.TcpListener, s: net.TcpStream) -> Result<None, io.IoError> {
    let p = net.poller()?;
    p.register_listener(ln, 1)?;
    p.register(s, 2, True, False)?;
    p.modify(2, True, True)?;
    for ev in p.wait(0)? {
        let _ = ev.token();
        let _ = ev.is_readable();
        let _ = ev.is_writable();
    }
    p.unregister(2);
    p.close();
    return Ok(None);
}

fn main() {}
";
    let ir = typhoon_codegen::compile_to_llvm_ir("poller.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    for sym in [
        "@ty_net_poller_new",
        "@ty_net_poller_register_listener",
        "@ty_net_poller_register",
        "@ty_net_poller_modify",
        "@ty_net_poller_unregister",
        "@ty_net_poller_wait",
        "@ty_net_poller_close",
        "@ty_net_event_token",
        "@ty_net_event_is_readable",
        "@ty_net_event_is_writable",
    ] {
        assert!(ir.contains(sym), "expected symbol `{sym}` in IR:\n{ir}");
    }
}
