//! Running a compiled Typhoon program on the wasm backend, under `wasmtime`.
//!
//! This is the test-side twin of `crates/driver/assets/loader.js`: it provides
//! the same eight host imports (`host_write`, `host_exit`, `host_read`,
//! `host_open`, `host_close`, `host_args_count`, `host_arg_len`,
//! `host_arg_copy`), instantiates the runtime module, then the program module
//! with the runtime's exports, and calls `_start`. If the two ever disagree,
//! the golden suite and the browser would disagree too — so they are
//! deliberately spelled the same way.

use std::collections::HashMap;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

/// Host error codes shared with `crates/runtime/src/io.rs` (RFC-0006 §4.9 #1).
const HOST_ERR_NOT_FOUND: i32 = -1;
const HOST_ERR_PERMISSION_DENIED: i32 = -2;
const HOST_ERR_IS_A_DIRECTORY: i32 = -3;
const HOST_ERR_NOT_SUPPORTED: i32 = -4;
const HOST_ERR_OTHER: i32 = -5;

/// Maps an OS error to Typhoon's fixed host error code (RFC-0006 §4.5 #4).
fn map_io_error(err: &io::Error) -> i32 {
    match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => HOST_ERR_NOT_FOUND,
        io::ErrorKind::PermissionDenied => HOST_ERR_PERMISSION_DENIED,
        io::ErrorKind::IsADirectory => HOST_ERR_IS_A_DIRECTORY,
        _ => HOST_ERR_OTHER,
    }
}

/// Inputs supplied to a wasm run (RFC-0006 §4.12 #4).
#[derive(Debug, Default, Clone)]
pub struct WasmInput {
    /// Raw argument byte sequences after the program name.
    pub args: Vec<Vec<u8>>,
    /// Raw bytes served on standard input (`fd == 0`).
    pub stdin: Vec<u8>,
    /// Case directory against which relative `host_open` paths resolve.
    /// When `None`, `host_open` returns `not supported on this host` (`-4`).
    pub root_dir: Option<PathBuf>,
    /// Optional cap on how large linear memory may grow.
    pub memory_limit: Option<usize>,
}

/// What a program printed and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmOutput {
    /// Exit status: 0 normally, 101 for a panic, 134 for a trap.
    pub status: i32,
    /// Captured standard output.
    pub stdout: String,
    /// Captured standard error.
    pub stderr: String,
}

/// Exit code the loader reports when the module traps instead of exiting.
pub const TRAP_EXIT_CODE: i32 = 134;

/// The per-run host state.
struct Host {
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    exit: Option<i32>,
    /// How far the linear memory may grow, when the run is budgeted.
    memory_limit: Option<usize>,
    args: Vec<Vec<u8>>,
    stdin: Vec<u8>,
    stdin_pos: usize,
    root_dir: Option<PathBuf>,
    files: HashMap<i32, std::fs::File>,
    next_fd: i32,
    /// A harness violation (e.g. a golden case trying to escape its directory).
    harness_error: Option<String>,
}

/// The memory budget of a run, so that a test can watch the wasm backend hit
/// the limit v1 has no collector to avoid.
impl wasmtime::ResourceLimiter for Host {
    fn memory_growing(
        &mut self,
        _current: usize,
        desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(self.memory_limit.is_none_or(|limit| desired <= limit))
    }

    fn table_growing(
        &mut self,
        _current: usize,
        _desired: usize,
        _maximum: Option<usize>,
    ) -> wasmtime::Result<bool> {
        Ok(true)
    }
}

/// The error `host_exit` returns to unwind out of wasm, the way the JS loader
/// throws a sentinel.
#[derive(Debug)]
struct ExitSignal(i32);

impl std::fmt::Display for ExitSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "typhoon: exit {}", self.0)
    }
}

impl std::error::Error for ExitSignal {}

/// The engine and the compiled runtime module, built once for the whole test
/// binary: compiling the runtime for every case would dominate the run time.
fn runtime() -> &'static (Engine, Module) {
    static RUNTIME: OnceLock<(Engine, Module)> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        let engine = Engine::default();
        let bytes = typhoon_driver::wasm::runtime_module()
            .unwrap_or_else(|err| panic!("no wasm runtime available: {err}"));
        let module = Module::new(&engine, bytes).expect("the runtime module is valid");
        (engine, module)
    })
}

/// Whether this build can run wasm programs at all.
pub fn is_available() -> bool {
    typhoon_driver::wasm::is_available()
}

/// Runs a compiled Typhoon wasm module and captures its output.
///
/// # Errors
///
/// A message when the module cannot be compiled or instantiated — a mismatched
/// import, an invalid module, an engine error.
#[allow(dead_code)] // Not every integration test binary calls every helper.
pub fn run_wasm(program: &[u8]) -> Result<WasmOutput, String> {
    run_wasm_with_io(program, WasmInput::default())
}

/// Runs a compiled Typhoon wasm module with a cap on how large its linear
/// memory may grow.
///
/// # Errors
///
/// As [`run_wasm`].
#[allow(dead_code)] // Only memory-budget tests call this helper.
pub fn run_wasm_with_limit(
    program: &[u8],
    memory_limit: Option<usize>,
) -> Result<WasmOutput, String> {
    run_wasm_with_io(
        program,
        WasmInput {
            memory_limit,
            ..WasmInput::default()
        },
    )
}

/// Validates that `rel` stays inside the case root directory (RFC-0006 §4.12 #4).
fn check_contained_path(raw: &str) -> Result<&Path, String> {
    let path = Path::new(raw);
    if path.is_absolute() {
        return Err(format!(
            "host_open rejected absolute path `{raw}` outside the case directory"
        ));
    }
    for comp in path.components() {
        if matches!(
            comp,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(format!(
                "host_open rejected path `{raw}` that leaves the case directory"
            ));
        }
    }
    Ok(path)
}

fn export_memory(caller: &mut Caller<'_, Host>) -> Result<wasmtime::Memory, wasmtime::Error> {
    match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => Ok(memory),
        _ => Err(wasmtime::Error::msg("the runtime exports no memory")),
    }
}

/// Wires the eight `env.host_*` imports onto `linker` (RFC-0006 §4.9 #1).
fn define_host_imports(linker: &mut Linker<Host>) -> Result<(), String> {
    linker
        .func_wrap(
            "env",
            "host_write",
            |mut caller: Caller<'_, Host>, fd: i32, ptr: i32, len: i32| {
                if len <= 0 {
                    return Ok(());
                }
                let memory = export_memory(&mut caller)?;
                let mut bytes = vec![0u8; len as usize];
                memory
                    .read(&mut caller, ptr as usize, &mut bytes)
                    .map_err(|err| wasmtime::Error::msg(format!("bad host_write: {err}")))?;
                if fd == 2 {
                    caller.data_mut().stderr.extend_from_slice(&bytes);
                } else {
                    caller.data_mut().stdout.extend_from_slice(&bytes);
                }
                Ok(())
            },
        )
        .map_err(|err| err.to_string())?;

    linker
        .func_wrap(
            "env",
            "host_exit",
            |mut caller: Caller<'_, Host>, code: i32| -> Result<(), wasmtime::Error> {
                caller.data_mut().exit = Some(code);
                Err(wasmtime::Error::new(ExitSignal(code)))
            },
        )
        .map_err(|err| err.to_string())?;

    linker
        .func_wrap(
            "env",
            "host_read",
            |mut caller: Caller<'_, Host>,
             fd: i32,
             ptr: i32,
             len: i32|
             -> Result<i32, wasmtime::Error> {
                if len <= 0 {
                    return Ok(0);
                }
                let memory = export_memory(&mut caller)?;
                if fd == 0 {
                    let data = {
                        let host = caller.data_mut();
                        if host.stdin_pos >= host.stdin.len() {
                            return Ok(0);
                        }
                        let n = (len as usize).min(host.stdin.len() - host.stdin_pos);
                        let slice = host.stdin[host.stdin_pos..host.stdin_pos + n].to_vec();
                        host.stdin_pos += n;
                        slice
                    };
                    memory
                        .write(&mut caller, ptr as usize, &data)
                        .map_err(|err| wasmtime::Error::msg(format!("bad host_read: {err}")))?;
                    return Ok(data.len() as i32);
                }
                let mut buf = vec![0u8; len as usize];
                let outcome = {
                    let Some(file) = caller.data_mut().files.get_mut(&fd) else {
                        return Ok(HOST_ERR_OTHER);
                    };
                    loop {
                        match file.read(&mut buf) {
                            Ok(n) => break Ok(n),
                            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                            Err(err) => break Err(map_io_error(&err)),
                        }
                    }
                };
                match outcome {
                    Ok(0) => Ok(0),
                    Ok(n) => {
                        memory
                            .write(&mut caller, ptr as usize, &buf[..n])
                            .map_err(|err| wasmtime::Error::msg(format!("bad host_read: {err}")))?;
                        Ok(n as i32)
                    }
                    Err(code) => Ok(code),
                }
            },
        )
        .map_err(|err| err.to_string())?;

    linker
        .func_wrap(
            "env",
            "host_open",
            |mut caller: Caller<'_, Host>, ptr: i32, len: i32| -> Result<i32, wasmtime::Error> {
                let Some(root) = caller.data().root_dir.clone() else {
                    return Ok(HOST_ERR_NOT_SUPPORTED);
                };
                if len < 0 {
                    return Ok(HOST_ERR_OTHER);
                }
                let memory = export_memory(&mut caller)?;
                let mut raw = vec![0u8; len as usize];
                if len > 0 {
                    memory
                        .read(&mut caller, ptr as usize, &mut raw)
                        .map_err(|err| wasmtime::Error::msg(format!("bad host_open: {err}")))?;
                }
                let path_str = match std::str::from_utf8(&raw) {
                    Ok(s) => s,
                    Err(_) => return Ok(HOST_ERR_NOT_FOUND),
                };
                let rel = match check_contained_path(path_str) {
                    Ok(rel) => rel,
                    Err(msg) => {
                        caller.data_mut().harness_error = Some(msg.clone());
                        return Err(wasmtime::Error::msg(msg));
                    }
                };
                match std::fs::File::open(root.join(rel)) {
                    Ok(file) => {
                        let host = caller.data_mut();
                        let fd = host.next_fd;
                        host.next_fd += 1;
                        host.files.insert(fd, file);
                        Ok(fd)
                    }
                    Err(err) => Ok(map_io_error(&err)),
                }
            },
        )
        .map_err(|err| err.to_string())?;

    linker
        .func_wrap(
            "env",
            "host_close",
            |mut caller: Caller<'_, Host>, fd: i32| {
                caller.data_mut().files.remove(&fd);
            },
        )
        .map_err(|err| err.to_string())?;

    linker
        .func_wrap(
            "env",
            "host_args_count",
            |caller: Caller<'_, Host>| -> i32 { caller.data().args.len() as i32 },
        )
        .map_err(|err| err.to_string())?;

    linker
        .func_wrap(
            "env",
            "host_arg_len",
            |caller: Caller<'_, Host>, index: i32| -> i32 {
                usize::try_from(index)
                    .ok()
                    .and_then(|i| caller.data().args.get(i))
                    .map_or(0, |a| a.len() as i32)
            },
        )
        .map_err(|err| err.to_string())?;

    linker
        .func_wrap(
            "env",
            "host_arg_copy",
            |mut caller: Caller<'_, Host>, index: i32, ptr: i32| -> Result<(), wasmtime::Error> {
                let bytes = usize::try_from(index)
                    .ok()
                    .and_then(|i| caller.data().args.get(i))
                    .cloned();
                let Some(bytes) = bytes else {
                    return Ok(());
                };
                if bytes.is_empty() {
                    return Ok(());
                }
                let memory = export_memory(&mut caller)?;
                memory
                    .write(&mut caller, ptr as usize, &bytes)
                    .map_err(|err| wasmtime::Error::msg(format!("bad host_arg_copy: {err}")))?;
                Ok(())
            },
        )
        .map_err(|err| err.to_string())?;

    Ok(())
}

/// Runs a compiled Typhoon wasm module with explicit arguments, standard input,
/// and working directory (RFC-0006 §4.12 #4).
///
/// # Errors
///
/// A message when the module cannot be compiled/instantiated, or when a golden
/// case violates the sandboxed `host_open` path rule.
pub fn run_wasm_with_io(program: &[u8], input: WasmInput) -> Result<WasmOutput, String> {
    let (engine, runtime_module) = runtime();
    let program_module =
        Module::new(engine, program).map_err(|err| format!("invalid program module: {err:?}"))?;

    let mut store = Store::new(
        engine,
        Host {
            stdout: Vec::new(),
            stderr: Vec::new(),
            exit: None,
            memory_limit: input.memory_limit,
            args: input.args,
            stdin: input.stdin,
            stdin_pos: 0,
            root_dir: input.root_dir,
            files: HashMap::new(),
            next_fd: 3,
            harness_error: None,
        },
    );
    store.limiter(|host| host);

    let mut linker: Linker<Host> = Linker::new(engine);
    define_host_imports(&mut linker)?;

    let runtime_instance = linker
        .instantiate(&mut store, runtime_module)
        .map_err(|err| format!("cannot instantiate the runtime: {err:?}"))?;

    // Everything the runtime exports becomes an `env.*` import for the program,
    // exactly as the JS loader hands it `runtimeInstance.exports`.
    let exports: Vec<(String, Extern)> = runtime_instance
        .exports(&mut store)
        .map(|export| (export.name().to_string(), export.into_extern()))
        .collect();
    for (name, item) in exports {
        linker
            .define(&mut store, "env", &name, item)
            .map_err(|err| format!("cannot define env.{name}: {err}"))?;
    }

    let instance = linker
        .instantiate(&mut store, &program_module)
        .map_err(|err| format!("cannot instantiate the program: {err:?}"))?;
    let start = instance
        .get_typed_func::<(), ()>(&mut store, typhoon_codegen_wasm::START_EXPORT)
        .map_err(|err| format!("the program exports no _start: {err}"))?;

    let outcome = start.call(&mut store, ());
    if let Some(err) = store.data().harness_error.clone() {
        return Err(err);
    }
    let mut status = 0;
    if let Err(err) = outcome {
        match store.data().exit {
            Some(code) => status = code,
            None => {
                // A trap that is not our exit signal: report it the way the JS
                // loader does, with the message on stderr. The trap code alone
                // (`unreachable`, `out of bounds memory access`, …) is what a
                // browser shows too; the wasm backtrace under it would bury it.
                status = TRAP_EXIT_CODE;
                let message = match err.downcast_ref::<wasmtime::Trap>() {
                    Some(trap) => format!("trap: {trap}\n"),
                    None => format!("trap: {err}\n"),
                };
                store
                    .data_mut()
                    .stderr
                    .extend_from_slice(message.as_bytes());
            }
        }
    }

    let host = store.data();
    Ok(WasmOutput {
        status,
        stdout: String::from_utf8_lossy(&host.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&host.stderr).into_owned(),
    })
}

/// Compiles Typhoon source and runs it on the wasm backend.
///
/// # Errors
///
/// The rendered diagnostics if it does not compile, or the engine's message if
/// it cannot run.
#[allow(dead_code)] // Not every integration test binary calls every helper.
pub fn compile_and_run(name: &str, source: &str) -> Result<WasmOutput, String> {
    let module = typhoon_codegen_wasm::compile_to_wasm(name, source)
        .map_err(|diagnostics| diagnostics.join("\n"))?;
    run_wasm(&module)
}
