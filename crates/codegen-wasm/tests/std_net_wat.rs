//! WAT tests for RFC-0013 `IoError.would_block()` inlining on WebAssembly
//! (§4.9 #1, #3).

#[test]
fn io_error_would_block_is_inlined_without_runtime_import() {
    let src = "\
import std.fs;

fn main() {
    let r = fs.read_text(\"missing.txt\");
    if r is Err {
        print(r.would_block());
    }
}
";
    let wasm = typhoon_codegen_wasm::compile_to_wasm("wb.ty", src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let wat = wasmprinter::print_bytes(&wasm).expect("valid wasm prints");
    assert!(
        !wat.contains("would_block"),
        "would_block must not import any runtime function:\n{wat}"
    );
    let main_idx = wat.find("$ty_user_main").expect("main func");
    let main_body = &wat[main_idx..];
    assert!(
        main_body.contains("i64.load")
            && main_body.contains("i64.const 7")
            && main_body.contains("i64.eq"),
        "expected inline i64.load / i64.const 7 / i64.eq:\n{main_body}"
    );
}

#[test]
fn poller_is_rejected_on_wasm_with_std_net_help() {
    let src = "\
import std.net;

fn main() {
    let _ = net.poller();
}
";
    let errs = typhoon_codegen_wasm::compile_to_wasm("poller.ty", src)
        .expect_err("std.net.poller must fail on wasm");
    let joined = errs.join("\n");
    assert!(
        joined.contains("only available on the native target")
            && joined.contains("network sockets"),
        "unexpected wasm diagnostic:\n{joined}"
    );
}
