//! Running a compiled Typhoon program on the wasm backend, under `wasmtime`.
//!
//! This is the test-side twin of `crates/driver/assets/loader.js`: it provides
//! the same fourteen host imports (`host_write`, `host_exit`, `host_read`,
//! `host_open`, `host_close`, `host_args_count`, `host_arg_len`,
//! `host_arg_copy`, `host_env_get`, `host_clock`, `host_write_file`,
//! `host_list_dir`, `host_stat`, `host_take`), instantiates the runtime module,
//! then the program module with the runtime's exports, and calls `_start`. If
//! the two ever disagree, the golden suite and the browser would disagree too
//! — so they are deliberately spelled the same way.

#[cfg(not(unix))]
compile_error!("wasmtime test host requires a Unix host for checked file writes and raw dir names");

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use wasmtime::{Caller, Engine, Extern, Linker, Module, Store};

/// Host error codes shared with `crates/runtime/src/io.rs` (RFC-0006 §4.9 #1,
/// RFC-0010 §4.13 #1).
const HOST_ERR_NOT_FOUND: i32 = -1;
const HOST_ERR_PERMISSION_DENIED: i32 = -2;
const HOST_ERR_IS_A_DIRECTORY: i32 = -3;
const HOST_ERR_NOT_SUPPORTED: i32 = -4;
const HOST_ERR_OTHER: i32 = -5;
const HOST_ERR_TOO_LONG: i32 = -6;

/// Maps an OS error to Typhoon's fixed host error code (RFC-0006 §4.5 #4).
fn map_io_error(err: &io::Error) -> i32 {
    match err.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => HOST_ERR_NOT_FOUND,
        io::ErrorKind::PermissionDenied => HOST_ERR_PERMISSION_DENIED,
        io::ErrorKind::IsADirectory => HOST_ERR_IS_A_DIRECTORY,
        _ => HOST_ERR_OTHER,
    }
}

/// Why a wasm run ended, read from `ty_rt_exit_reason` (RFC-0010 §4.12 #3, §4.13 #5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // Not every integration test binary inspects `exit_reason`.
pub enum ExitReason {
    Return,
    Exit,
    Error,
    Panic,
    Trap,
    Unknown,
}

fn decode_exit_reason(code: Option<i32>) -> ExitReason {
    match code {
        Some(0) => ExitReason::Return,
        Some(1) => ExitReason::Exit,
        Some(2) => ExitReason::Error,
        Some(3) => ExitReason::Panic,
        _ => ExitReason::Unknown,
    }
}

/// Inputs supplied to a wasm run (RFC-0006 §4.12 #4, RFC-0010 §4.13 #8).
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
    /// Environment variables exposed through `host_env_get` (raw bytes).
    pub env: Vec<(Vec<u8>, Vec<u8>)>,
    /// Fixed `(wall_ns, monotonic_ns)` clock readings for deterministic clock tests.
    pub fixed_clocks: Option<(i64, i64)>,
    /// Forces `host_env_get` to return `-6` (too long) to test OOM handling.
    pub force_env_too_long: bool,
    /// Forces `host_list_dir` to return `-6` (too long) to test OOM handling.
    pub force_list_dir_too_long: bool,
}

/// What a program printed and how it ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WasmOutput {
    /// Exit status: 0 normally, 101 for a panic, 134 for a trap.
    pub status: i32,
    /// Captured standard output, byte for byte.
    pub stdout: Vec<u8>,
    /// Captured standard error, byte for byte.
    pub stderr: Vec<u8>,
    /// Why the run ended, read from `ty_rt_exit_reason` (RFC-0010 §4.13 #5).
    #[allow(dead_code)]
    pub exit_reason: ExitReason,
}

#[allow(dead_code)] // Not every integration test binary calls every helper.
impl WasmOutput {
    /// Standard output as text.
    ///
    /// # Panics
    ///
    /// When it is not UTF-8, showing the bytes.
    pub fn stdout_text(&self) -> &str {
        utf8("stdout", &self.stdout)
    }

    /// Standard error as text.
    ///
    /// # Panics
    ///
    /// When it is not UTF-8, showing the bytes.
    pub fn stderr_text(&self) -> &str {
        utf8("stderr", &self.stderr)
    }
}

/// Decodes captured output strictly, so that a stray byte is never mistaken
/// for the U+FFFD a lossy decoding would show.
fn utf8<'a>(stream: &str, bytes: &'a [u8]) -> &'a str {
    std::str::from_utf8(bytes)
        .unwrap_or_else(|_| panic!("{stream} is not UTF-8: b\"{}\"", bytes.escape_ascii()))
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
    /// Environment variables exposed through `host_env_get`.
    env: HashMap<Vec<u8>, Vec<u8>>,
    /// Pending result held between `host_env_get` and `host_take`.
    pending_result: Option<Vec<u8>>,
    /// Monotonic clock epoch for this run.
    started_at: std::time::Instant,
    /// Optional fixed `(wall_ns, monotonic_ns)` override.
    fixed_clocks: Option<(i64, i64)>,
    /// When true, `host_env_get` returns `-6` without staging a pending result.
    force_env_too_long: bool,
    /// When true, `host_list_dir` returns `-6` without staging a pending result.
    force_list_dir_too_long: bool,
    /// A harness violation (e.g. a golden case trying to escape its directory).
    harness_error: Option<String>,
}

impl Host {
    fn from_input(input: WasmInput) -> Self {
        Self {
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
            env: input.env.into_iter().collect(),
            pending_result: None,
            started_at: std::time::Instant::now(),
            fixed_clocks: input.fixed_clocks,
            force_env_too_long: input.force_env_too_long,
            force_list_dir_too_long: input.force_list_dir_too_long,
            harness_error: None,
        }
    }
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
///
/// # Panics
///
/// When `TYPHOON_REQUIRE_WASM=1` is set, as CI sets it, and the build has no
/// runtime module: the wasm half of a test must then fail, not be skipped.
pub fn is_available() -> bool {
    let available = typhoon_driver::wasm::is_available();
    let required = std::env::var("TYPHOON_REQUIRE_WASM").as_deref() == Ok("1");
    assert!(
        available || !required,
        "TYPHOON_REQUIRE_WASM=1 is set, but this build has no wasm runtime module"
    );
    available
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

/// The address or length a wasm32 `i32` argument stands for. The host
/// receives it signed; reading it as unsigned keeps addresses at and above
/// 2 GiB positive, as `loader.js` does with `>>> 0`.
pub fn guest_usize(value: i32) -> usize {
    value as u32 as usize
}

/// How many symbolic links one path may pass through, as on Linux.
const MAX_LINKS: usize = 40;

/// One step of a relative path: `..`, or into the entry `name`.
enum Step {
    Up,
    Name(OsString),
}

/// The steps of a relative path, without its `.` components; `None` for an
/// absolute path.
fn steps(path: &Path) -> Option<VecDeque<Step>> {
    path.components()
        .filter_map(|comp| match comp {
            Component::CurDir => None,
            Component::ParentDir => Some(Some(Step::Up)),
            Component::Normal(name) => Some(Some(Step::Name(name.to_os_string()))),
            Component::RootDir | Component::Prefix(_) => Some(None),
        })
        .collect()
}

/// Why `check_contained_path` does not let a program open a path.
#[derive(Debug, PartialEq, Eq)]
pub enum PathError {
    /// A fault of the test, which fails the run: the path leaves the case
    /// directory (RFC-0006 §4.12 #4), or the directory cannot be resolved.
    Harness(String),
    /// A link on the path cannot be followed: links loop, the path passes
    /// more than `MAX_LINKS` of them, or one cannot be read. Natively the
    /// open fails (`ELOOP`), so the program gets `other error`.
    Unresolvable,
}

/// Checks that `raw`, a path a program opens, stays inside the case directory
/// `root` at every step (RFC-0006 §4.12 #4).
///
/// The path is walked from the case directory one component at a time, and
/// a symbolic link is replaced where it stands by its target, whether that
/// exists or not; an absolute target must lie under the case directory. So
/// `sub/../a.txt` passes, while `../a.txt`, a link to a file outside the
/// directory (even one that does not exist) and a link out of the directory
/// that a later `..` would lead back into all fail. A missing file inside the
/// directory passes, and opening it reports `not found`. The caller opens
/// `raw` as written, so the operating system reports what it would for the
/// native binary. A link that cannot be followed, a loop above all, is not
/// a fault of the test: the native binary gets an error for it too.
pub fn check_contained_path(root: &Path, raw: &str) -> Result<(), PathError> {
    check_contained_path_for("host_open", root, raw)
}

/// Like [`check_contained_path`], tagging harness error messages with `import`.
fn check_contained_path_for(import: &str, root: &Path, raw: &str) -> Result<(), PathError> {
    let leaves = || {
        PathError::Harness(format!(
            "{import} rejected path `{raw}` that leaves the case directory"
        ))
    };
    let Some(mut pending) = steps(Path::new(raw)) else {
        return Err(PathError::Harness(format!(
            "{import} rejected absolute path `{raw}` outside the case directory"
        )));
    };
    let real_root = root
        .canonicalize()
        .map_err(|err| PathError::Harness(format!("cannot resolve the case directory: {err}")))?;
    let mut here = real_root.clone();
    let mut links = 0;
    while let Some(step) = pending.pop_front() {
        let name = match step {
            Step::Up if here == real_root => return Err(leaves()),
            Step::Up => {
                here.pop();
                continue;
            }
            Step::Name(name) => name,
        };
        let next = here.join(&name);
        let is_link = std::fs::symlink_metadata(&next).is_ok_and(|meta| meta.is_symlink());
        if !is_link {
            here = next;
            continue;
        }
        links += 1;
        if links > MAX_LINKS {
            return Err(PathError::Unresolvable);
        }
        let target = std::fs::read_link(&next).map_err(|_| PathError::Unresolvable)?;
        // A relative target is relative to the link's directory, `here`.
        let target = if target.is_absolute() {
            let inside = target
                .strip_prefix(&real_root)
                .or_else(|_| target.strip_prefix(root))
                .map_err(|_| leaves())?;
            here = real_root.clone();
            inside.to_path_buf()
        } else {
            target
        };
        let mut resolved = steps(&target).ok_or_else(leaves)?;
        resolved.append(&mut pending);
        pending = resolved;
    }
    Ok(())
}

fn export_memory(caller: &mut Caller<'_, Host>) -> Result<wasmtime::Memory, wasmtime::Error> {
    match caller.get_export("memory") {
        Some(Extern::Memory(memory)) => Ok(memory),
        _ => Err(wasmtime::Error::msg("the runtime exports no memory")),
    }
}

/// Checks that `ptr..ptr + len` fits inside `memory` without overflow
/// (RFC-0010 §4.13 #1).
fn checked_guest_start(
    memory: &wasmtime::Memory,
    caller: &Caller<'_, Host>,
    import: &str,
    ptr: i32,
    len: usize,
) -> wasmtime::Result<usize> {
    let start = guest_usize(ptr);
    let end = start
        .checked_add(len)
        .ok_or_else(|| wasmtime::Error::msg(format!("bad {import}: address overflow")))?;
    let limit = memory.data_size(caller);
    if end > limit {
        return Err(wasmtime::Error::msg(format!(
            "bad {import}: out of bounds ({start}..{end} > {limit})"
        )));
    }
    Ok(start)
}

/// Checks that `ptr..ptr + len` fits inside the runtime's linear memory
/// without copying any bytes (RFC-0010 §4.13 #1).
fn check_guest_bounds(
    caller: &mut Caller<'_, Host>,
    import: &str,
    ptr: i32,
    len: usize,
) -> wasmtime::Result<()> {
    let memory = export_memory(caller)?;
    let _ = checked_guest_start(&memory, caller, import, ptr, len)?;
    Ok(())
}

/// Copies `len` bytes of linear memory at the wasm32 address `ptr`.
fn read_guest(
    caller: &mut Caller<'_, Host>,
    import: &str,
    ptr: i32,
    len: usize,
) -> wasmtime::Result<Vec<u8>> {
    let memory = export_memory(caller)?;
    let start = checked_guest_start(&memory, caller, import, ptr, len)?;
    let mut bytes = vec![0u8; len];
    if len > 0 {
        memory
            .read(caller, start, &mut bytes)
            .map_err(|err| wasmtime::Error::msg(format!("bad {import}: {err}")))?;
    }
    Ok(bytes)
}

/// Copies `bytes` into linear memory at the wasm32 address `ptr`.
fn write_guest(
    caller: &mut Caller<'_, Host>,
    import: &str,
    ptr: i32,
    bytes: &[u8],
) -> wasmtime::Result<()> {
    let memory = export_memory(caller)?;
    let start = checked_guest_start(&memory, caller, import, ptr, bytes.len())?;
    if !bytes.is_empty() {
        memory
            .write(caller, start, bytes)
            .map_err(|err| wasmtime::Error::msg(format!("bad {import}: {err}")))?;
    }
    Ok(())
}

impl Host {
    /// Up to `len` bytes of descriptor `fd`, or a host error code.
    fn read(&mut self, fd: i32, len: usize) -> Result<Vec<u8>, i32> {
        if fd == 0 {
            let rest = self.stdin.get(self.stdin_pos..).unwrap_or_default();
            let data = rest[..len.min(rest.len())].to_vec();
            self.stdin_pos += data.len();
            return Ok(data);
        }
        let file = self.files.get_mut(&fd).ok_or(HOST_ERR_OTHER)?;
        let mut buf = vec![0u8; len];
        loop {
            match file.read(&mut buf) {
                Ok(n) => {
                    buf.truncate(n);
                    return Ok(buf);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(map_io_error(&err)),
            }
        }
    }

    /// Opens `path` below `root` for reading and returns its descriptor, or a
    /// host error code.
    fn open(&mut self, root: &Path, path: &str) -> i32 {
        match std::fs::File::open(root.join(path)) {
            Ok(file) => {
                let fd = self.next_fd;
                self.next_fd += 1;
                self.files.insert(fd, file);
                fd
            }
            Err(err) => map_io_error(&err),
        }
    }
}

/// `host_write(fd, ptr, len)`: appends to the captured stdout or stderr.
fn host_write(mut caller: Caller<'_, Host>, fd: i32, ptr: i32, len: i32) -> wasmtime::Result<()> {
    let bytes = read_guest(&mut caller, "host_write", ptr, guest_usize(len))?;
    if bytes.is_empty() {
        return Ok(());
    }
    let host = caller.data_mut();
    let sink = if fd == 2 {
        &mut host.stderr
    } else {
        &mut host.stdout
    };
    sink.extend_from_slice(&bytes);
    Ok(())
}

/// `host_exit(code)`: unwinds out of wasm, as the JS loader throws.
fn host_exit(mut caller: Caller<'_, Host>, code: i32) -> wasmtime::Result<()> {
    caller.data_mut().exit = Some(code);
    Err(wasmtime::Error::new(ExitSignal(code)))
}

/// `host_read(fd, ptr, len)`: standard input or an opened file.
fn host_read(mut caller: Caller<'_, Host>, fd: i32, ptr: i32, len: i32) -> wasmtime::Result<i32> {
    let raw_len = guest_usize(len);
    check_guest_bounds(&mut caller, "host_read", ptr, raw_len)?;
    // The count read comes back as an `i32`, so read at most `i32::MAX`.
    let len = raw_len.min(i32::MAX as usize);
    if len == 0 {
        return Ok(0);
    }
    let data = match caller.data_mut().read(fd, len) {
        Ok(data) => data,
        Err(code) => return Ok(code),
    };
    write_guest(&mut caller, "host_read", ptr, &data)?;
    // At most `len`, which is at most `i32::MAX`.
    Ok(data.len() as i32)
}

/// `host_open(ptr, len)`: a file below the case directory.
fn host_open(mut caller: Caller<'_, Host>, ptr: i32, len: i32) -> wasmtime::Result<i32> {
    let raw = read_guest(&mut caller, "host_open", ptr, guest_usize(len))?;
    let Some(root) = caller.data().root_dir.clone() else {
        return Ok(HOST_ERR_NOT_SUPPORTED);
    };
    let Ok(path) = String::from_utf8(raw) else {
        return Ok(HOST_ERR_NOT_FOUND);
    };
    // RFC-0010 §4.8 #4, §4.13 #8: the empty path must never reach the host.
    if path.is_empty() {
        let msg = "host_open: empty path must be rejected before calling the host".to_string();
        caller.data_mut().harness_error = Some(msg.clone());
        return Err(wasmtime::Error::msg(msg));
    }
    match check_contained_path(&root, &path) {
        Ok(()) => Ok(caller.data_mut().open(&root, &path)),
        Err(PathError::Unresolvable) => Ok(HOST_ERR_OTHER),
        Err(PathError::Harness(msg)) => {
            caller.data_mut().harness_error = Some(msg.clone());
            Err(wasmtime::Error::msg(msg))
        }
    }
}

/// `host_close(fd)`.
fn host_close(mut caller: Caller<'_, Host>, fd: i32) {
    caller.data_mut().files.remove(&fd);
}

/// `host_args_count()`.
fn host_args_count(caller: Caller<'_, Host>) -> i32 {
    caller.data().args.len() as i32
}

/// `host_arg_len(i)`: 0 for an index out of range.
fn host_arg_len(caller: Caller<'_, Host>, index: i32) -> i32 {
    usize::try_from(index)
        .ok()
        .and_then(|i| caller.data().args.get(i))
        .map_or(0, |a| a.len() as i32)
}

/// `host_arg_copy(i, ptr)`: bounds-checks `ptr` even when `i` is out of range
/// or the argument is empty (RFC-0010 §4.13 #1).
fn host_arg_copy(mut caller: Caller<'_, Host>, index: i32, ptr: i32) -> wasmtime::Result<()> {
    let bytes = usize::try_from(index)
        .ok()
        .and_then(|i| caller.data().args.get(i))
        .cloned()
        .unwrap_or_default();
    check_guest_bounds(&mut caller, "host_arg_copy", ptr, bytes.len())?;
    if bytes.is_empty() {
        return Ok(());
    }
    write_guest(&mut caller, "host_arg_copy", ptr, &bytes)
}

/// `host_env_get(ptr, len)`: looks up an environment variable and holds its
/// raw bytes as the pending result (RFC-0010 §4.13 #1–#2).
fn host_env_get(mut caller: Caller<'_, Host>, ptr: i32, len: i32) -> wasmtime::Result<i32> {
    let name = read_guest(&mut caller, "host_env_get", ptr, guest_usize(len))?;
    let host = caller.data_mut();
    if host.force_env_too_long {
        host.pending_result = None;
        return Ok(HOST_ERR_TOO_LONG);
    }
    let Some(value) = host.env.get(&name).cloned() else {
        return Ok(HOST_ERR_NOT_FOUND);
    };
    let Ok(len_i32) = i32::try_from(value.len()) else {
        host.pending_result = None;
        return Ok(HOST_ERR_TOO_LONG);
    };
    host.pending_result = Some(value);
    Ok(len_i32)
}

/// `host_clock(clock)`: reads clock 0 (wall) or 1 (monotonic) in nanoseconds
/// (RFC-0010 §4.13 #1).
fn host_clock(caller: Caller<'_, Host>, clock: i32) -> i64 {
    let host = caller.data();
    if let Some((wall, mono)) = host.fixed_clocks {
        return if clock == 0 { wall } else { mono };
    }
    if clock == 0 {
        match std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            Ok(d) => d.as_nanos() as i64,
            Err(e) => -(e.duration().as_nanos() as i64),
        }
    } else {
        host.started_at.elapsed().as_nanos() as i64
    }
}

/// Resolves a guest path string for a file-system host import, verifying it
/// stays inside `root_dir` (RFC-0006 §4.12 #4, RFC-0010 §4.13 #8).
fn resolve_host_fs_path(
    caller: &mut Caller<'_, Host>,
    import: &str,
    ptr: i32,
    len: i32,
) -> wasmtime::Result<Result<PathBuf, i32>> {
    let raw = read_guest(caller, import, ptr, guest_usize(len))?;
    let Some(root) = caller.data().root_dir.clone() else {
        return Ok(Err(HOST_ERR_NOT_SUPPORTED));
    };
    let Ok(path) = String::from_utf8(raw) else {
        return Ok(Err(HOST_ERR_NOT_FOUND));
    };
    // RFC-0010 §4.8 #4, §4.13 #8: the empty path must never reach the host.
    if path.is_empty() {
        let msg = format!("{import}: empty path must be rejected before calling the host");
        caller.data_mut().harness_error = Some(msg.clone());
        return Err(wasmtime::Error::msg(msg));
    }
    match check_contained_path_for(import, &root, &path) {
        Ok(()) => Ok(Ok(root.join(path))),
        Err(PathError::Unresolvable) => Ok(Err(HOST_ERR_OTHER)),
        Err(PathError::Harness(msg)) => {
            caller.data_mut().harness_error = Some(msg.clone());
            Err(wasmtime::Error::msg(msg))
        }
    }
}

/// Writes `data` to `target` with explicit checked `open` / `write` / `close`
/// per RFC-0010 §4.8 #6 and §4.13 #8.
fn write_file_checked(target: &Path, data: &[u8]) -> i32 {
    use std::os::unix::ffi::OsStrExt;
    let raw = target.as_os_str().as_bytes();
    if raw.contains(&0) {
        return HOST_ERR_NOT_FOUND;
    }
    let mut c_path = Vec::with_capacity(raw.len() + 1);
    c_path.extend_from_slice(raw);
    c_path.push(0);
    let fd = loop {
        // SAFETY: `c_path` is a valid NUL-terminated path with no interior NULs.
        let fd = unsafe {
            libc::open(
                c_path.as_ptr().cast(),
                libc::O_WRONLY | libc::O_CREAT | libc::O_TRUNC | libc::O_CLOEXEC,
                0o666 as libc::c_uint,
            )
        };
        if fd >= 0 {
            break fd;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        return map_io_error(&err);
    };

    #[cfg(target_os = "macos")]
    const MAX_WRITE_CHUNK: usize = (libc::c_int::MAX - 1) as usize;
    #[cfg(not(target_os = "macos"))]
    const MAX_WRITE_CHUNK: usize = isize::MAX as usize;

    let mut remaining = data;
    let mut write_err = None;
    while !remaining.is_empty() {
        let chunk = remaining.len().min(MAX_WRITE_CHUNK);
        // SAFETY: `fd` is open for writing and `remaining` has `chunk` bytes.
        let n = unsafe { libc::write(fd, remaining.as_ptr().cast(), chunk) };
        if n > 0 {
            remaining = &remaining[n as usize..];
            continue;
        }
        if n == 0 {
            write_err = Some(HOST_ERR_OTHER);
            break;
        }
        let err = io::Error::last_os_error();
        if err.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        write_err = Some(map_io_error(&err));
        break;
    }

    // SAFETY: `fd` was opened above and is closed exactly once here.
    let close_rc = unsafe { libc::close(fd) };
    if let Some(code) = write_err {
        return code;
    }
    if close_rc != 0 {
        return map_io_error(&io::Error::last_os_error());
    }
    0
}

/// `host_write_file(path_ptr, path_len, data_ptr, data_len)` (RFC-0010 §4.13 #1, #8).
fn host_write_file(
    mut caller: Caller<'_, Host>,
    path_ptr: i32,
    path_len: i32,
    data_ptr: i32,
    data_len: i32,
) -> wasmtime::Result<i32> {
    check_guest_bounds(
        &mut caller,
        "host_write_file",
        data_ptr,
        guest_usize(data_len),
    )?;
    let target = match resolve_host_fs_path(&mut caller, "host_write_file", path_ptr, path_len)? {
        Ok(path) => path,
        Err(code) => return Ok(code),
    };
    let data = read_guest(
        &mut caller,
        "host_write_file",
        data_ptr,
        guest_usize(data_len),
    )?;
    Ok(write_file_checked(&target, &data))
}

/// `host_list_dir(ptr, len)`: reads raw entry names separated by NUL bytes and
/// stages them as the pending result (RFC-0010 §4.13 #1–#2, #8).
fn host_list_dir(mut caller: Caller<'_, Host>, ptr: i32, len: i32) -> wasmtime::Result<i32> {
    if caller.data().force_list_dir_too_long {
        let _ = read_guest(&mut caller, "host_list_dir", ptr, guest_usize(len))?;
        caller.data_mut().pending_result = None;
        return Ok(HOST_ERR_TOO_LONG);
    }
    let target = match resolve_host_fs_path(&mut caller, "host_list_dir", ptr, len)? {
        Ok(path) => path,
        Err(code) => return Ok(code),
    };
    let entries = match std::fs::read_dir(&target) {
        Ok(entries) => entries,
        Err(err) => return Ok(map_io_error(&err)),
    };
    let mut packed = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(err) => return Ok(map_io_error(&err)),
        };
        let name = entry.file_name();
        use std::os::unix::ffi::OsStrExt;
        let raw = name.as_bytes();
        packed.extend_from_slice(raw);
        packed.push(0);
    }
    let Ok(len_i32) = i32::try_from(packed.len()) else {
        caller.data_mut().pending_result = None;
        return Ok(HOST_ERR_TOO_LONG);
    };
    caller.data_mut().pending_result = Some(packed);
    Ok(len_i32)
}

/// `host_stat(ptr, len)`: returns `1` for file, `2` for dir, `3` for other, or
/// a negative host error code (RFC-0010 §4.13 #1, #8).
fn host_stat(mut caller: Caller<'_, Host>, ptr: i32, len: i32) -> wasmtime::Result<i32> {
    let target = match resolve_host_fs_path(&mut caller, "host_stat", ptr, len)? {
        Ok(path) => path,
        Err(code) => return Ok(code),
    };
    match std::fs::metadata(&target) {
        Ok(meta) if meta.is_file() => Ok(1),
        Ok(meta) if meta.is_dir() => Ok(2),
        Ok(_) => Ok(3),
        Err(err) => Ok(map_io_error(&err)),
    }
}

/// `host_take(ptr)`: copies the pending result into guest memory and clears it;
/// traps when no result is pending (RFC-0010 §4.13 #1–#2).
fn host_take(mut caller: Caller<'_, Host>, ptr: i32) -> wasmtime::Result<()> {
    let Some(data) = caller.data_mut().pending_result.take() else {
        return Err(wasmtime::Error::msg(
            "bad host_take: called with no pending result",
        ));
    };
    write_guest(&mut caller, "host_take", ptr, &data)
}

/// Wires the `env.host_*` imports onto `linker` (RFC-0006 §4.9 #1, RFC-0010 §4.13 #1).
fn define_host_imports(linker: &mut Linker<Host>) -> Result<(), String> {
    let wired = |result: wasmtime::Result<&mut Linker<Host>>| {
        result.map(|_| ()).map_err(|err| err.to_string())
    };
    wired(linker.func_wrap("env", "host_write", host_write))?;
    wired(linker.func_wrap("env", "host_exit", host_exit))?;
    wired(linker.func_wrap("env", "host_read", host_read))?;
    wired(linker.func_wrap("env", "host_open", host_open))?;
    wired(linker.func_wrap("env", "host_close", host_close))?;
    wired(linker.func_wrap("env", "host_args_count", host_args_count))?;
    wired(linker.func_wrap("env", "host_arg_len", host_arg_len))?;
    wired(linker.func_wrap("env", "host_arg_copy", host_arg_copy))?;
    wired(linker.func_wrap("env", "host_env_get", host_env_get))?;
    wired(linker.func_wrap("env", "host_clock", host_clock))?;
    wired(linker.func_wrap("env", "host_write_file", host_write_file))?;
    wired(linker.func_wrap("env", "host_list_dir", host_list_dir))?;
    wired(linker.func_wrap("env", "host_stat", host_stat))?;
    wired(linker.func_wrap("env", "host_take", host_take))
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
    run_on(engine, runtime_module, program, input)
}

/// Runs `program` against `runtime`, a stand-in for the Typhoon runtime
/// module, with the same host imports a real run gets.
///
/// # Errors
///
/// As [`run_wasm_with_io`].
#[allow(dead_code)] // Only the host import tests call this helper.
pub fn run_with_runtime(
    runtime: &[u8],
    program: &[u8],
    input: WasmInput,
) -> Result<WasmOutput, String> {
    let engine = Engine::default();
    let runtime_module =
        Module::new(&engine, runtime).map_err(|err| format!("invalid runtime module: {err:?}"))?;
    run_on(&engine, &runtime_module, program, input)
}

/// Resolves `_start`'s outcome into `(status, exit_reason)`, appending a trap
/// line to `store`'s stderr when the trap did not come from `host_exit`.
fn resolve_run_outcome(
    store: &mut Store<Host>,
    runtime_instance: &wasmtime::Instance,
    outcome: Result<(), wasmtime::Error>,
) -> Result<(i32, ExitReason), String> {
    if let Some(err) = store.data().harness_error.clone() {
        return Err(err);
    }
    let Err(err) = outcome else {
        return Ok((0, ExitReason::Return));
    };
    if let Some(code) = store.data().exit {
        let reason_code = runtime_instance
            .get_typed_func::<(), i32>(&mut *store, "ty_rt_exit_reason")
            .ok()
            .and_then(|f| f.call(&mut *store, ()).ok());
        return Ok((code, decode_exit_reason(reason_code)));
    }
    // A trap that is not our exit signal: report it the way the JS loader does,
    // with the message on stderr. The trap code alone (`unreachable`, `out of
    // bounds memory access`, …) is what a browser shows too; the wasm backtrace
    // under it would bury it.
    let message = match err.downcast_ref::<wasmtime::Trap>() {
        Some(trap) => format!("trap: {trap}\n"),
        None => format!("trap: {err}\n"),
    };
    store
        .data_mut()
        .stderr
        .extend_from_slice(message.as_bytes());
    Ok((TRAP_EXIT_CODE, ExitReason::Trap))
}

/// Instantiates `runtime_module` with the host imports, then `program` with
/// the runtime's exports, and calls `_start`.
fn run_on(
    engine: &Engine,
    runtime_module: &Module,
    program: &[u8],
    input: WasmInput,
) -> Result<WasmOutput, String> {
    let program_module =
        Module::new(engine, program).map_err(|err| format!("invalid program module: {err:?}"))?;

    let mut store = Store::new(engine, Host::from_input(input));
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
    let (status, exit_reason) = resolve_run_outcome(&mut store, &runtime_instance, outcome)?;
    let host = store.into_data();
    Ok(WasmOutput {
        status,
        stdout: host.stdout,
        stderr: host.stderr,
        exit_reason,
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
