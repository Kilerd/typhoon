//! The host imports themselves, under `wasmtime` and under the real
//! `loader.js` in Node.js, driven by a hand-built stand-in for the runtime
//! module so that a test controls every call (RFC-0006 §4.9, §4.11):
//!
//! * addresses at and above 2 GiB, which reach the host as negative `i32`s,
//!   for `host_arg_copy`, `host_read` and `host_write`;
//! * a UTF-8 character whose bytes arrive in two `host_write` calls, which
//!   the loader's streaming decoder must put back together;
//! * the paths the wasmtime host lets `host_open` reach: anywhere inside the
//!   case directory, and nowhere outside it, through `..` or a link, even a
//!   link to a missing file or one that a later `..` leads back (§4.12 #4);
//!   a link loop inside it is an error of the program, not of the test.

mod common;

use std::process::Command;

use wasm_encoder::{
    CodeSection, ConstExpr, DataSection, EntityType, ExportKind, ExportSection, Function,
    FunctionSection, ImportSection, Instruction, MemorySection, MemoryType, Module, TypeSection,
    ValType,
};

use common::wasm::{WasmInput, run_with_runtime};
use common::{Scratch, require_or_detect_node};

/// The first address above 2 GiB: `i32::MIN` as a wasm32 address.
const HIGH: i32 = i32::MIN;
/// Where the data segment `a台b\n` lives.
const LOW: i32 = 1024;
/// `a台b\n`, with `台` as `e5 8f b0`.
const TEXT: &[u8] = b"a\xe5\x8f\xb0b\n";
/// One page past 2 GiB, so that `HIGH` and the bytes after it are in bounds.
const PAGES: u64 = (1 << 15) + 1;

/// What the stand-in runtime prints for the argument `ab` and the input
/// `xyz\n`.
const EXPECTED: &str = "ab\nxyz\na台b\n";

/// The calls the stand-in runtime's `run` makes, in order:
///
/// 1. `host_arg_copy(0, HIGH)`, then `host_write(1, HIGH, 2)`: the argument;
/// 2. `host_write(1, LOW + 5, 1)`: a newline;
/// 3. `host_write(1, HIGH + 16, host_read(0, HIGH + 16, 8))`: standard input;
/// 4. `host_write(1, LOW, 2)`, then `host_write(1, LOW + 2, 4)`: `a台b\n`,
///    with `台` split after its first byte.
fn run_body() -> Function {
    const WRITE: u32 = 0;
    const READ: u32 = 1;
    const ARG_COPY: u32 = 2;
    let mut body = Function::new([]);
    call(&mut body, ARG_COPY, &[0, HIGH]);
    call(&mut body, WRITE, &[1, HIGH, 2]);
    call(&mut body, WRITE, &[1, LOW + 5, 1]);
    push(&mut body, &[1, HIGH + 16]);
    call(&mut body, READ, &[0, HIGH + 16, 8]);
    body.instruction(&Instruction::Call(WRITE));
    call(&mut body, WRITE, &[1, LOW, 2]);
    call(&mut body, WRITE, &[1, LOW + 2, 4]);
    body.instruction(&Instruction::End);
    body
}

/// Pushes constant `i32`s.
fn push(body: &mut Function, values: &[i32]) {
    for &value in values {
        body.instruction(&Instruction::I32Const(value));
    }
}

/// Calls `callee` with constant arguments, after whatever is on the stack.
fn call(body: &mut Function, callee: u32, args: &[i32]) {
    push(body, args);
    body.instruction(&Instruction::Call(callee));
}

/// A module that stands in for `typhoon_rt.wasm`: it imports three host
/// functions, owns and exports a memory of just over 2 GiB holding `TEXT`
/// at `LOW`, and exports `run`.
fn stand_in_runtime() -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function([ValType::I32; 3], []);
    types.ty().function([ValType::I32; 3], [ValType::I32]);
    types.ty().function([ValType::I32; 2], []);
    types.ty().function([], []);

    let mut imports = ImportSection::new();
    imports.import("env", "host_write", EntityType::Function(0));
    imports.import("env", "host_read", EntityType::Function(1));
    imports.import("env", "host_arg_copy", EntityType::Function(2));

    let mut functions = FunctionSection::new();
    functions.function(3);

    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: PAGES,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });

    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("run", ExportKind::Func, 3);

    let mut code = CodeSection::new();
    code.function(&run_body());

    let mut data = DataSection::new();
    data.active(0, &ConstExpr::i32_const(LOW), TEXT.iter().copied());

    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&functions)
        .section(&memories)
        .section(&exports)
        .section(&code)
        .section(&data);
    module.finish()
}

/// A program whose `_start` calls the runtime's `run`.
fn program() -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function([], []);
    let mut imports = ImportSection::new();
    imports.import("env", "run", EntityType::Function(0));
    let mut functions = FunctionSection::new();
    functions.function(0);
    let mut exports = ExportSection::new();
    exports.export(typhoon_codegen_wasm::START_EXPORT, ExportKind::Func, 1);
    let mut start = Function::new([]);
    start.instruction(&Instruction::Call(0));
    start.instruction(&Instruction::End);
    let mut code = CodeSection::new();
    code.function(&start);

    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&functions)
        .section(&exports)
        .section(&code);
    module.finish()
}

#[test]
fn wasmtime_host_reads_addresses_above_2_gib_as_unsigned() {
    let out = run_with_runtime(
        &stand_in_runtime(),
        &program(),
        WasmInput {
            args: vec![b"ab".to_vec()],
            stdin: b"xyz\n".to_vec(),
            ..WasmInput::default()
        },
    )
    .expect("the stand-in runtime runs");
    assert_eq!(
        (out.status, out.stdout_text(), out.stderr_text()),
        (0, EXPECTED, "")
    );
}

/// Runs the stand-in runtime under `loader.js` and prints the exit code and
/// every piece of text the loader handed to its `stdout` callback.
const NODE_DRIVER: &str = r#"
import { readFileSync } from "node:fs";
import { runTyphoon } from "./loader.mjs";

const [runtime, program] = process.argv.slice(2).map((path) => readFileSync(path));
const chunks = [];
const { exitCode } = await runTyphoon({
  runtime,
  program,
  stdout: (text) => chunks.push(text),
  stderr: (text) => chunks.push(`stderr: ${text}`),
  args: ["ab"],
  stdin: "xyz\n",
});
process.stdout.write(JSON.stringify({ exitCode, chunks }));
"#;

#[test]
fn loader_reads_addresses_above_2_gib_and_joins_a_split_character() {
    if !require_or_detect_node() {
        return;
    }
    let scratch = Scratch::new("host-imports");
    let files = [
        (
            "loader.mjs",
            typhoon_driver::wasm::LOADER_JS.as_bytes().to_vec(),
        ),
        ("driver.mjs", NODE_DRIVER.as_bytes().to_vec()),
        ("runtime.wasm", stand_in_runtime()),
        ("program.wasm", program()),
    ];
    for (name, bytes) in &files {
        std::fs::write(scratch.join(name), bytes).expect("write a scratch file");
    }
    let out = Command::new("node")
        .args(["driver.mjs", "runtime.wasm", "program.wasm"])
        .current_dir(scratch.path())
        .output()
        .expect("run node");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    // `台` reaches the loader in two writes and comes out whole with the
    // second: the decoder held its first byte back instead of writing U+FFFD.
    let expected = r#"{"exitCode":0,"chunks":["ab","\n","xyz\n","a","台b\n"]}"#;
    assert_eq!(
        out.stdout,
        expected.as_bytes(),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
fn guest_addresses_and_lengths_are_unsigned() {
    use common::wasm::guest_usize;
    assert_eq!(guest_usize(HIGH), 0x8000_0000);
    assert_eq!(guest_usize(-1), 0xFFFF_FFFF);
    assert_eq!(guest_usize(LOW), 1024);
}

#[test]
fn host_open_paths_must_stay_in_the_case_directory() {
    use common::wasm::{PathError, check_contained_path};

    let scratch = Scratch::new("contained-path");
    let root = scratch.join("case");
    std::fs::create_dir_all(root.join("sub")).expect("create the case directory");
    std::fs::write(root.join("a.txt"), "inside").expect("write a fixture");
    let inside = [
        "a.txt",
        "sub/../a.txt",
        "./sub/missing.txt",
        "sub/..",
        "missing.txt",
    ];
    for path in inside {
        assert_eq!(check_contained_path(&root, path), Ok(()), "{path}");
    }
    for path in ["..", "../a.txt", "sub/../../a.txt", "/etc/hosts"] {
        let checked = check_contained_path(&root, path);
        assert!(matches!(checked, Err(PathError::Harness(_))), "{path}");
    }
}

/// Links are followed where they stand: a link may lead anywhere inside the
/// case directory, but not outside it, even to a file that does not exist or
/// on a detour that a later component leads back in. Links that loop inside
/// it are no fault of the test: the program gets `other error`.
#[cfg(unix)]
#[test]
fn host_open_follows_links_one_component_at_a_time() {
    use std::os::unix::fs::symlink;
    use std::path::Path;

    use common::wasm::{PathError, check_contained_path};

    let scratch = Scratch::new("contained-links");
    let root = scratch.join("case");
    std::fs::create_dir_all(root.join("sub")).expect("create the case directory");
    std::fs::write(root.join("a.txt"), "inside").expect("write a fixture");
    std::fs::write(scratch.join("secret.txt"), "outside").expect("write a file");
    let (near, far, gone) = (
        root.join("a.txt"),
        scratch.join("secret.txt"),
        scratch.join("missing.txt"),
    );
    let links: [(&Path, &str); 12] = [
        (&near, "near.txt"),
        (Path::new("a.txt"), "rel_near.txt"),
        (Path::new("sub"), "subl"),
        (Path::new("missing.txt"), "soon.txt"),
        (&far, "far.txt"),
        (scratch.path(), "up"),
        (Path::new("../missing.txt"), "gone.txt"),
        (&gone, "gone_abs.txt"),
        (Path::new("../case"), "back"),
        (Path::new("loop"), "loop"),
        (Path::new("pong"), "ping"),
        (Path::new("ping"), "pong"),
    ];
    for (target, name) in links {
        symlink(target, root.join(name)).expect("create a link");
    }
    for path in [
        "near.txt",
        "rel_near.txt",
        "subl/../a.txt",
        "subl/x",
        "soon.txt",
    ] {
        assert_eq!(check_contained_path(&root, path), Ok(()), "{path}");
    }
    let outside = [
        "far.txt",
        "up/secret.txt",
        "up/missing.txt",
        "up/case/a.txt",
        "gone.txt",
        "gone_abs.txt",
        "back/a.txt",
    ];
    for path in outside {
        let checked = check_contained_path(&root, path);
        assert!(matches!(checked, Err(PathError::Harness(_))), "{path}");
    }
    for path in ["loop", "loop/a.txt", "ping", "sub/../pong"] {
        let checked = check_contained_path(&root, path);
        assert_eq!(checked, Err(PathError::Unresolvable), "{path}");
    }
}

/// A stand-in runtime testing `host_env_get` and `host_take` with addresses
/// above 2 GiB (RFC-0010 §4.13 #3, #8, §4.20 #3):
///
/// 1. writes `"KEY"` at `HIGH`, calls `host_env_get(HIGH, 3)` -> returns 2;
/// 2. calls `host_take(HIGH + 16, 2)` and prints those 2 bytes to stdout;
/// 3. writes `"EMPTY"` at `HIGH + 32`, calls `host_env_get(HIGH + 32, 5)` -> returns 0;
/// 4. calls `host_take(HIGH + 64, 0)` (must consume the empty pending result without trapping);
/// 5. prints `"ok\n"` from `LOW`.
fn env_high_addr_runtime() -> Vec<u8> {
    const WRITE: u32 = 0;
    const ENV_GET: u32 = 1;
    const TAKE: u32 = 2;

    let mut types = TypeSection::new();
    types.ty().function([ValType::I32; 3], []); // host_write
    types.ty().function([ValType::I32; 2], [ValType::I32]); // host_env_get
    types.ty().function([ValType::I32; 1], []); // host_take
    types.ty().function([], []); // run

    let mut imports = ImportSection::new();
    imports.import("env", "host_write", EntityType::Function(0));
    imports.import("env", "host_env_get", EntityType::Function(1));
    imports.import("env", "host_take", EntityType::Function(2));

    let mut functions = FunctionSection::new();
    functions.function(3);

    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: PAGES,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });

    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("run", ExportKind::Func, 3);

    let mut body = Function::new([(1, ValType::I32)]);
    // Lookup "KEY" at HIGH -> len stored in local 0, then host_take(HIGH+16), host_write(1, HIGH+16, len).
    call(&mut body, ENV_GET, &[HIGH, 3]);
    body.instruction(&Instruction::LocalSet(0));
    call(&mut body, TAKE, &[HIGH + 16]);
    push(&mut body, &[1, HIGH + 16]);
    body.instruction(&Instruction::LocalGet(0));
    body.instruction(&Instruction::Call(WRITE));
    // Lookup "EMPTY" at HIGH+32 -> returns 0; call host_take(HIGH+64).
    call(&mut body, ENV_GET, &[HIGH + 32, 5]);
    body.instruction(&Instruction::Drop);
    call(&mut body, TAKE, &[HIGH + 64]);
    // Write "ok\n" from LOW.
    call(&mut body, WRITE, &[1, LOW, 3]);
    body.instruction(&Instruction::End);

    let mut code = CodeSection::new();
    code.function(&body);

    let mut data = DataSection::new();
    data.active(0, &ConstExpr::i32_const(LOW), b"ok\n".iter().copied());
    data.active(0, &ConstExpr::i32_const(HIGH), b"KEY".iter().copied());
    data.active(
        0,
        &ConstExpr::i32_const(HIGH + 32),
        b"EMPTY".iter().copied(),
    );

    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&functions)
        .section(&memories)
        .section(&exports)
        .section(&code)
        .section(&data);
    module.finish()
}

/// Stand-in runtime that passes `ptr + len` overflowing 32-bit unsigned arithmetic
/// (past end of linear memory) to `host_env_get`, which must trap (RFC-0010 §4.13 #8).
fn env_oob_runtime() -> Vec<u8> {
    let mut types = TypeSection::new();
    types.ty().function([ValType::I32; 2], [ValType::I32]);
    types.ty().function([], []);

    let mut imports = ImportSection::new();
    imports.import("env", "host_env_get", EntityType::Function(0));

    let mut functions = FunctionSection::new();
    functions.function(1);

    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: 1,
        maximum: Some(1),
        memory64: false,
        shared: false,
        page_size_log2: None,
    });

    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("run", ExportKind::Func, 1);

    let mut body = Function::new([]);
    // 0xFFFF_FFF0 + 0x20 wraps to 0x10 in u32, must be rejected as out-of-bounds.
    call(&mut body, 0, &[-16, 32]);
    body.instruction(&Instruction::Drop);
    body.instruction(&Instruction::End);

    let mut code = CodeSection::new();
    code.function(&body);

    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&functions)
        .section(&memories)
        .section(&exports)
        .section(&code);
    module.finish()
}

#[test]
fn wasmtime_host_env_get_and_take_above_2_gib_and_empty_pending() {
    let out = run_with_runtime(
        &env_high_addr_runtime(),
        &program(),
        WasmInput {
            env: vec![
                (b"KEY".to_vec(), b"hi".to_vec()),
                (b"EMPTY".to_vec(), Vec::new()),
            ],
            ..WasmInput::default()
        },
    )
    .expect("stand-in env runtime runs");
    assert_eq!(
        (out.status, out.stdout_text(), out.stderr_text()),
        (0, "hiok\n", "")
    );
}

#[test]
fn wasmtime_host_env_get_rejects_wrapping_out_of_bounds_slice() {
    let out = run_with_runtime(&env_oob_runtime(), &program(), WasmInput::default())
        .expect("stand-in oob runtime runs");
    assert_eq!(out.status, common::wasm::TRAP_EXIT_CODE);
    assert_eq!(out.exit_reason, common::wasm::ExitReason::Trap);
}

#[test]
fn wasmtime_env_get_too_long_panics_out_of_memory() {
    if !common::wasm::is_available() {
        return;
    }
    let src = r#"
import std.env

fn main() {
    print(env.get("BIG"))
}
"#;
    let wasm_bytes =
        typhoon_driver::wasm::compile_to_wasm("env_oom.ty", src).expect("wasm compiles");
    let out = common::wasm::run_wasm_with_io(
        &wasm_bytes,
        WasmInput {
            force_env_too_long: true,
            ..WasmInput::default()
        },
    )
    .expect("wasmtime runs");
    assert_eq!(out.status, 101);
    assert_eq!(out.exit_reason, common::wasm::ExitReason::Panic);
    assert_eq!(out.stdout, b"");
    assert_eq!(out.stderr_text(), "panic: out of memory\n");
}

#[test]
fn wasmtime_fixed_clocks_match_exact_time_conversions() {
    if !common::wasm::is_available() {
        return;
    }
    let src = r#"
import std.time

fn main() {
    print(time.time_ns())
    print(time.time())
    print(time.monotonic_ns())
    print(time.monotonic())
}
"#;
    let wasm_bytes =
        typhoon_driver::wasm::compile_to_wasm("fixed_clocks.ty", src).expect("wasm compiles");
    let wall_ns: i64 = -250_000_000;
    let mono_ns: i64 = 1_700_000_000_123_456_789;
    let out = common::wasm::run_wasm_with_io(
        &wasm_bytes,
        WasmInput {
            fixed_clocks: Some((wall_ns, mono_ns)),
            ..WasmInput::default()
        },
    )
    .expect("wasmtime runs");
    assert_eq!(out.status, 0);
    assert_eq!(out.stderr_text(), "");
    assert_eq!(
        out.stdout_text(),
        "-250000000\n-0.25\n1700000000123456789\n1700000000.1234567\n"
    );
}

/// Stand-in runtime calling `host_write_file`, `host_stat`, `host_list_dir`
/// (on an empty directory, returning 0), and `host_take` with addresses above
/// 2 GiB (RFC-0010 §4.13 #1–#2, §4.20 #3).
fn fs_high_addr_runtime() -> Vec<u8> {
    const WRITE: u32 = 0;
    const WRITE_FILE: u32 = 1;
    const LIST_DIR: u32 = 2;
    const STAT: u32 = 3;
    const TAKE: u32 = 4;

    let mut types = TypeSection::new();
    types.ty().function([ValType::I32; 3], []); // host_write
    types.ty().function([ValType::I32; 4], [ValType::I32]); // host_write_file
    types.ty().function([ValType::I32; 2], [ValType::I32]); // host_list_dir
    types.ty().function([ValType::I32; 2], [ValType::I32]); // host_stat
    types.ty().function([ValType::I32; 1], []); // host_take
    types.ty().function([], []); // run

    let mut imports = ImportSection::new();
    imports.import("env", "host_write", EntityType::Function(0));
    imports.import("env", "host_write_file", EntityType::Function(1));
    imports.import("env", "host_list_dir", EntityType::Function(2));
    imports.import("env", "host_stat", EntityType::Function(3));
    imports.import("env", "host_take", EntityType::Function(4));

    let mut functions = FunctionSection::new();
    functions.function(5);

    let mut memories = MemorySection::new();
    memories.memory(MemoryType {
        minimum: PAGES,
        maximum: None,
        memory64: false,
        shared: false,
        page_size_log2: None,
    });

    let mut exports = ExportSection::new();
    exports.export("memory", ExportKind::Memory, 0);
    exports.export("run", ExportKind::Func, 5);

    // Data at HIGH: "out.txt" (7), HIGH+16: "hello" (5), HIGH+32: "empty" (5).
    let mut body = Function::new([(1, ValType::I32)]);
    // 1. host_write_file("out.txt", "hello") == 0
    call(&mut body, WRITE_FILE, &[HIGH, 7, HIGH + 16, 5]);
    body.instruction(&Instruction::If(wasm_encoder::BlockType::Empty));
    body.instruction(&Instruction::Unreachable);
    body.instruction(&Instruction::End);
    // 2. host_stat("out.txt") == 1
    call(&mut body, STAT, &[HIGH, 7]);
    body.instruction(&Instruction::I32Const(1));
    body.instruction(&Instruction::I32Ne);
    body.instruction(&Instruction::If(wasm_encoder::BlockType::Empty));
    body.instruction(&Instruction::Unreachable);
    body.instruction(&Instruction::End);
    // 3. host_list_dir("empty") == 0, followed by host_take(HIGH+64)
    call(&mut body, LIST_DIR, &[HIGH + 32, 5]);
    body.instruction(&Instruction::LocalSet(0));
    body.instruction(&Instruction::LocalGet(0));
    body.instruction(&Instruction::If(wasm_encoder::BlockType::Empty));
    body.instruction(&Instruction::Unreachable);
    body.instruction(&Instruction::End);
    call(&mut body, TAKE, &[HIGH + 64]);
    // 4. Print "ok\n"
    call(&mut body, WRITE, &[1, LOW, 3]);
    body.instruction(&Instruction::End);

    let mut code = CodeSection::new();
    code.function(&body);

    let mut data = DataSection::new();
    data.active(0, &ConstExpr::i32_const(LOW), b"ok\n".iter().copied());
    data.active(0, &ConstExpr::i32_const(HIGH), b"out.txt".iter().copied());
    data.active(
        0,
        &ConstExpr::i32_const(HIGH + 16),
        b"hello".iter().copied(),
    );
    data.active(
        0,
        &ConstExpr::i32_const(HIGH + 32),
        b"empty".iter().copied(),
    );

    let mut module = Module::new();
    module
        .section(&types)
        .section(&imports)
        .section(&functions)
        .section(&memories)
        .section(&exports)
        .section(&code)
        .section(&data);
    module.finish()
}

#[test]
fn wasmtime_host_fs_imports_handle_high_addresses_and_empty_list_dir() {
    let scratch = Scratch::new("fs-high-addr");
    std::fs::create_dir(scratch.join("empty")).expect("create empty dir");
    let out = run_with_runtime(
        &fs_high_addr_runtime(),
        &program(),
        WasmInput {
            root_dir: Some(scratch.path().to_path_buf()),
            ..WasmInput::default()
        },
    )
    .expect("stand-in fs runtime runs");
    assert_eq!(
        (out.status, out.stdout_text(), out.stderr_text()),
        (0, "ok\n", "")
    );
    assert_eq!(
        std::fs::read(scratch.join("out.txt")).expect("read out.txt"),
        b"hello"
    );
}

#[test]
fn wasmtime_list_dir_too_long_panics_out_of_memory() {
    if !common::wasm::is_available() {
        return;
    }
    let src = r#"
import std.fs

fn main() {
    let r = fs.list_dir(".")
    print(r)
}
"#;
    let wasm_bytes =
        typhoon_driver::wasm::compile_to_wasm("list_oom.ty", src).expect("wasm compiles");
    let out = common::wasm::run_wasm_with_io(
        &wasm_bytes,
        WasmInput {
            force_list_dir_too_long: true,
            ..WasmInput::default()
        },
    )
    .expect("wasmtime runs");
    assert_eq!(out.status, 101);
    assert_eq!(out.exit_reason, common::wasm::ExitReason::Panic);
    assert_eq!(out.stdout, b"");
    assert_eq!(out.stderr_text(), "panic: out of memory\n");
}

#[test]
fn wasmtime_fs_imports_reject_paths_escaping_case_directory() {
    if !common::wasm::is_available() {
        return;
    }
    let scratch = Scratch::new("fs-escape");
    let root = scratch.join("case");
    std::fs::create_dir(&root).expect("create case dir");
    for (name, src) in [
        (
            "write_escape",
            "import std.fs\nfn main() {\n    let _ = fs.write_text(\"../outside.txt\", \"x\")\n}\n",
        ),
        (
            "list_escape",
            "import std.fs\nfn main() {\n    let _ = fs.list_dir(\"..\")\n}\n",
        ),
        (
            "stat_escape",
            "import std.fs\nfn main() {\n    print(fs.exists(\"../outside.txt\"))\n}\n",
        ),
    ] {
        let wasm_bytes =
            typhoon_driver::wasm::compile_to_wasm(&format!("{name}.ty"), src).expect("compiles");
        let err = common::wasm::run_wasm_with_io(
            &wasm_bytes,
            WasmInput {
                root_dir: Some(root.clone()),
                ..WasmInput::default()
            },
        )
        .expect_err(&format!("{name} must be rejected by wasmtime host"));
        assert!(
            err.contains("leaves the case directory"),
            "{name}: unexpected error: {err}"
        );
    }
}
