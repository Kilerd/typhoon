//! Synchronous subprocess execution runtime (`std.process`, native only,
//! RFC-0017 §4.2–§4.6, §4.10).
//!
//! Provides the `ty_process_*` C-ABI entry points for `Command`, `Output`, and
//! `ExitStatus` using direct `libc::posix_spawn` / `libc::posix_spawnp`,
//! runtime-internal `poll(2)`, and `waitpid(2)`. Zero OS file descriptors or
//! child PIDs are stored inside GC-managed handles.

mod posix;

use std::ffi::{CString, c_char};
use std::os::fd::AsRawFd;
use std::ptr;

use crate::bytes::{bytes_from_slice, bytes_slice};
use crate::env::is_valid_env_name;
use crate::io::{IoErrKind, TyIoError, io_error_with_verb, succeed};
use crate::{
    TyList, bytes as raw_bytes, out_of_memory, str_bytes, ty_alloc, ty_alloc_atomic, ty_list_grow,
    ty_list_new, ty_rt_flush_stdout,
};

use posix::{
    FileActions, PollIoError, SigintGuard, SpawnAttr, build_envp, create_process_pipe, decode_code,
    decode_exit_code, decode_signal, decode_success, open_dev_null_readonly, poll_io,
    reap_after_error, spawn_child, wait_child,
};

// ---------------------------------------------------------------------------
// GC-managed handle layouts (RFC-0017 §4.10 #1)
// ---------------------------------------------------------------------------

/// Runtime layout of `std.process.Command` (GC-traced, holds no OS fds/PIDs).
#[repr(C)]
pub struct TyCommand {
    /// Program name or path (`str`, GC-traced).
    program: *mut u8,
    /// Configured arguments (`list<bytes>` of `*mut TyList` snapshots, GC-traced).
    args: *mut TyList,
    /// `1` once `stdin(...)` has been called, `0` otherwise.
    stdin_set: u8,
    /// `1` if `stdin_data` is a `str`, `0` if it is a `bytes` (`*mut TyList`).
    stdin_is_str: u8,
    /// Base GC pointer to `str` or snapshot `bytes`, or null when unset.
    stdin_data: *mut u8,
    /// `1` to inherit the parent environment, `0` after `env_clear()`.
    inherit_env: u8,
    /// Environment override names (`list<str>`, GC-traced).
    env_names: *mut TyList,
    /// Environment override values (`list<str>`, GC-traced), parallel to `env_names`.
    env_vals: *mut TyList,
}

/// Runtime layout of `std.process.Output` (GC-traced).
#[repr(C)]
pub struct TyOutput {
    status: *mut TyExitStatus,
    stdout: *mut TyList,
    stderr: *mut TyList,
}

/// Runtime layout of `std.process.ExitStatus` (pointer-free, atomic GC block).
#[repr(C)]
pub struct TyExitStatus {
    raw_status: i32,
}

// ---------------------------------------------------------------------------
// GC list and allocation helpers
// ---------------------------------------------------------------------------

const PTR_SIZE: i64 = size_of::<*mut u8>() as i64;

fn new_ptr_list() -> *mut TyList {
    ty_list_new(PTR_SIZE, 0, 0)
}

/// Appends one GC pointer `elem` to the traced pointer list `list`.
///
/// # Safety
///
/// `list` must be a well-formed pointer `TyList` allocated with element size
/// `PTR_SIZE`.
unsafe fn ptr_list_push(list: *mut TyList, elem: *mut u8) {
    // SAFETY: Caller guarantees `list` is a valid pointer-element `TyList`;
    // `ty_list_grow` ensures `cap > len` before writing `data[len]`.
    unsafe {
        let len = (*list).len;
        let next = len.checked_add(1).unwrap_or_else(|| out_of_memory());
        ty_list_grow(list, PTR_SIZE, 0, next);
        let slot = ((*list).data as *mut *mut u8).add(len as usize);
        ptr::write(slot, elem);
        (*list).len = next;
    }
}

/// Returns the stored pointers of `list` as a slice.
///
/// # Safety
///
/// `list` must be a well-formed pointer `TyList` with `len >= 0` valid pointers.
unsafe fn ptr_list_slice<'a>(list: *const TyList) -> &'a [*mut u8] {
    // SAFETY: Caller guarantees `list` is a valid pointer-element `TyList`.
    unsafe {
        let len = (*list).len.max(0) as usize;
        if len == 0 || (*list).data.is_null() {
            &[]
        } else {
            std::slice::from_raw_parts((*list).data as *const *mut u8, len)
        }
    }
}

fn alloc_exit_status(raw_status: i32) -> *mut TyExitStatus {
    let ptr = ty_alloc_atomic(size_of::<TyExitStatus>()) as *mut TyExitStatus;
    // SAFETY: `ty_alloc_atomic` returns a non-null 8-aligned writable block of
    // at least `size_of::<TyExitStatus>()` bytes.
    unsafe { ptr::write(ptr, TyExitStatus { raw_status }) };
    ptr
}

fn alloc_output(
    status: *mut TyExitStatus,
    stdout: *mut TyList,
    stderr: *mut TyList,
) -> *mut TyOutput {
    let ptr = ty_alloc(size_of::<TyOutput>()) as *mut TyOutput;
    // SAFETY: `ty_alloc` returns a non-null 8-aligned writable block of at
    // least `size_of::<TyOutput>()` bytes; child pointers remain live on stack.
    unsafe {
        ptr::write(
            ptr,
            TyOutput {
                status,
                stdout,
                stderr,
            },
        );
    }
    ptr
}

/// Reads the configured stdin bytes of `cmd`, or `&[]` when unset.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`].
unsafe fn cmd_stdin_bytes<'a>(cmd: *const TyCommand) -> &'a [u8] {
    // SAFETY: Caller guarantees `cmd` is valid; `stdin_data` is either a valid
    // `str` (when `stdin_is_str != 0`) or a valid `bytes` `TyList` (when `0`).
    unsafe {
        if (*cmd).stdin_set == 0 || (*cmd).stdin_data.is_null() {
            return &[];
        }
        if (*cmd).stdin_is_str != 0 {
            str_bytes((*cmd).stdin_data)
        } else {
            bytes_slice((*cmd).stdin_data as *const TyList)
        }
    }
}

// ---------------------------------------------------------------------------
// Pre-spawn validation and argv/envp preparation (RFC-0017 §4.3 #1–#2)
// ---------------------------------------------------------------------------

struct PreparedSpawn {
    program: CString,
    has_slash: bool,
    argv_storage: Vec<CString>,
    env_overrides: Vec<(Vec<u8>, Vec<u8>)>,
    inherit_env: bool,
}

fn validate_and_prepare(
    program_bytes: &[u8],
    args: &[&[u8]],
    env_pairs: &[(&[u8], &[u8])],
    inherit_env: bool,
) -> Result<PreparedSpawn, IoErrKind> {
    if program_bytes.is_empty() || program_bytes.contains(&0) {
        return Err(IoErrKind::NotFound);
    }
    let Ok(program) = CString::new(program_bytes) else {
        return Err(IoErrKind::NotFound);
    };
    let mut argv_storage = Vec::with_capacity(1 + args.len());
    argv_storage.push(program.clone());
    for &arg in args {
        let Ok(c_arg) = CString::new(arg) else {
            return Err(IoErrKind::Other);
        };
        argv_storage.push(c_arg);
    }
    let mut env_overrides = Vec::with_capacity(env_pairs.len());
    for &(name, val) in env_pairs {
        if !is_valid_env_name(name) || val.contains(&0) {
            return Err(IoErrKind::Other);
        }
        env_overrides.push((name.to_vec(), val.to_vec()));
    }
    Ok(PreparedSpawn {
        program,
        has_slash: program_bytes.contains(&b'/'),
        argv_storage,
        env_overrides,
        inherit_env,
    })
}

/// Extracts and validates all fields of `cmd` before any OS side effects.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`].
unsafe fn prepare_command(cmd: *const TyCommand) -> Result<PreparedSpawn, *mut TyIoError> {
    // SAFETY: Caller guarantees `cmd` and all its GC-managed fields are valid.
    let (program_bytes, arg_slices, env_slices, inherit_env) = unsafe {
        let prog = str_bytes((*cmd).program);
        let raw_args = ptr_list_slice((*cmd).args);
        let mut arg_slices = Vec::with_capacity(raw_args.len());
        for &p in raw_args {
            arg_slices.push(bytes_slice(p as *const TyList));
        }
        let raw_names = ptr_list_slice((*cmd).env_names);
        let raw_vals = ptr_list_slice((*cmd).env_vals);
        let count = raw_names.len().min(raw_vals.len());
        let mut env_slices = Vec::with_capacity(count);
        for i in 0..count {
            env_slices.push((str_bytes(raw_names[i]), str_bytes(raw_vals[i])));
        }
        (prog, arg_slices, env_slices, (*cmd).inherit_env != 0)
    };
    validate_and_prepare(program_bytes, &arg_slices, &env_slices, inherit_env)
        .map_err(|kind| io_error_with_verb("run", kind, program_bytes))
}

fn spawn_with_prepared(
    prepared: &PreparedSpawn,
    actions: &FileActions,
    attr: &SpawnAttr,
) -> Result<libc::pid_t, IoErrKind> {
    let mut argv_ptrs: Vec<*mut c_char> = prepared
        .argv_storage
        .iter()
        .map(|s| s.as_ptr().cast_mut())
        .collect();
    argv_ptrs.push(ptr::null_mut());
    let env_storage = build_envp(prepared.inherit_env, &prepared.env_overrides);
    spawn_child(
        &prepared.program,
        prepared.has_slash,
        argv_ptrs.as_ptr(),
        env_storage.as_ptr(),
        actions,
        attr,
    )
}

// ---------------------------------------------------------------------------
// Execution pipelines: `output()` and `status()` (RFC-0017 §4.2–§4.6)
// ---------------------------------------------------------------------------

fn run_output_impl(
    prepared: &PreparedSpawn,
    stdin_bytes: &[u8],
) -> Result<(i32, Vec<u8>, Vec<u8>), IoErrKind> {
    let mut actions = FileActions::new()?;
    let attr = SpawnAttr::new()?;

    let (parent_stdin, child_stdin, dev_null) = if stdin_bytes.is_empty() {
        let dev_null = open_dev_null_readonly()?;
        actions.add_redirect(dev_null.as_raw_fd(), 0, None)?;
        (None, None, Some(dev_null))
    } else {
        let (parent, child) = create_process_pipe(true)?;
        actions.add_redirect(child.as_raw_fd(), 0, Some(parent.as_raw_fd()))?;
        (Some(parent), Some(child), None)
    };
    let (parent_stdout, child_stdout) = create_process_pipe(false)?;
    actions.add_redirect(child_stdout.as_raw_fd(), 1, Some(parent_stdout.as_raw_fd()))?;
    let (parent_stderr, child_stderr) = create_process_pipe(false)?;
    actions.add_redirect(child_stderr.as_raw_fd(), 2, Some(parent_stderr.as_raw_fd()))?;

    ty_rt_flush_stdout();
    let pid = spawn_with_prepared(prepared, &actions, &attr)?;
    drop(child_stdin);
    drop(dev_null);
    drop(child_stdout);
    drop(child_stderr);

    let (stdout_buf, stderr_buf) = match poll_io(
        parent_stdin,
        stdin_bytes,
        Some(parent_stdout),
        Some(parent_stderr),
    ) {
        Ok(pair) => pair,
        Err(PollIoError::Io(kind)) => {
            reap_after_error(pid);
            return Err(kind);
        }
        Err(PollIoError::Oom) => {
            reap_after_error(pid);
            out_of_memory();
        }
    };
    let raw_status = wait_child(pid)?;
    Ok((raw_status, stdout_buf, stderr_buf))
}

fn run_status_impl(
    prepared: &PreparedSpawn,
    stdin_set: bool,
    stdin_bytes: &[u8],
) -> Result<i32, IoErrKind> {
    let mut actions = FileActions::new()?;
    let attr = SpawnAttr::new()?;

    let (parent_stdin, child_stdin, dev_null) = if !stdin_set {
        (None, None, None)
    } else if stdin_bytes.is_empty() {
        let dev_null = open_dev_null_readonly()?;
        actions.add_redirect(dev_null.as_raw_fd(), 0, None)?;
        (None, None, Some(dev_null))
    } else {
        let (parent, child) = create_process_pipe(true)?;
        actions.add_redirect(child.as_raw_fd(), 0, Some(parent.as_raw_fd()))?;
        (Some(parent), Some(child), None)
    };

    ty_rt_flush_stdout();
    let sigint_guard = SigintGuard::install()?;
    let pid = spawn_with_prepared(prepared, &actions, &attr)?;
    drop(child_stdin);
    drop(dev_null);

    if parent_stdin.is_some()
        && let Err(err) = poll_io(parent_stdin, stdin_bytes, None, None)
    {
        reap_after_error(pid);
        drop(sigint_guard);
        match err {
            PollIoError::Io(kind) => return Err(kind),
            PollIoError::Oom => out_of_memory(),
        }
    }
    let result = wait_child(pid);
    drop(sigint_guard);
    result
}

// ---------------------------------------------------------------------------
// C-ABI entry points (RFC-0017 §4.10 #2)
// ---------------------------------------------------------------------------

/// `std.process.command(program: str) -> Command`.
///
/// # Safety
///
/// `program` must point at a well-formed `str` value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_command(program: *mut u8) -> *mut TyCommand {
    let args = new_ptr_list();
    let env_names = new_ptr_list();
    let env_vals = new_ptr_list();
    let ptr = ty_alloc(size_of::<TyCommand>()) as *mut TyCommand;
    // SAFETY: `ty_alloc` returns a non-null 8-aligned writable block of at
    // least `size_of::<TyCommand>()` bytes; child pointers remain live on stack.
    unsafe {
        ptr::write(
            ptr,
            TyCommand {
                program,
                args,
                stdin_set: 0,
                stdin_is_str: 0,
                stdin_data: ptr::null_mut(),
                inherit_env: 1,
                env_names,
                env_vals,
            },
        );
    }
    ptr
}

/// `Command.arg(self, value: bytes | str) -> Command`, and
/// `Command.arg_bytes(self, arg: bytes) -> Command`.
///
/// Any byte is taken as it is. A NUL, which no argument of a process can hold,
/// is an error of `output()` and `status()`, before anything is started.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`], and `data` must point at `len`
/// readable bytes whenever `len > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_cmd_arg(
    cmd: *mut TyCommand,
    data: *const u8,
    len: i64,
) -> *mut TyCommand {
    // SAFETY: Caller guarantees `data` holds `len` readable bytes and `cmd` is valid.
    unsafe {
        let slice = raw_bytes(data, len.max(0) as usize);
        let snap = bytes_from_slice(slice);
        ptr_list_push((*cmd).args, snap.cast());
    }
    cmd
}

/// `Command.args(self, items: list<str>) -> Command`.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`] and `items` at a valid `list<str>`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_cmd_args(
    cmd: *mut TyCommand,
    items: *const TyList,
) -> *mut TyCommand {
    // SAFETY: Caller guarantees `cmd` and `items` (a `list<str>`) are valid.
    unsafe {
        for &s in ptr_list_slice(items) {
            let snap = bytes_from_slice(str_bytes(s));
            ptr_list_push((*cmd).args, snap.cast());
        }
    }
    cmd
}

/// `Command.args_bytes(self, args: list<bytes>) -> Command`: as if each item
/// were passed to [`ty_process_cmd_arg`] in turn.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`] and `items` at a valid
/// `list<bytes>`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_cmd_args_bytes(
    cmd: *mut TyCommand,
    items: *const TyList,
) -> *mut TyCommand {
    // SAFETY: Caller guarantees `cmd` and `items` (a `list<bytes>`) are valid.
    unsafe {
        for &item in ptr_list_slice(items) {
            let snap = bytes_from_slice(bytes_slice(item as *const TyList));
            ptr_list_push((*cmd).args, snap.cast());
        }
    }
    cmd
}

/// `Command.stdin(self, data: bytes | str) -> Command`.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`]; `val` must be a valid `str` when
/// `is_str != 0` or a valid `bytes` `TyList` when `is_str == 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_cmd_stdin(
    cmd: *mut TyCommand,
    val: *mut u8,
    is_str: u8,
) -> *mut TyCommand {
    // SAFETY: Caller guarantees `cmd` and `val` match the `is_str` contract.
    unsafe {
        (*cmd).stdin_set = 1;
        if is_str != 0 {
            (*cmd).stdin_is_str = 1;
            (*cmd).stdin_data = val;
        } else {
            let snap = bytes_from_slice(bytes_slice(val as *const TyList));
            (*cmd).stdin_is_str = 0;
            (*cmd).stdin_data = snap.cast();
        }
    }
    cmd
}

/// `Command.env(self, name: str, value: str) -> Command`.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`], and `name`/`val` at valid `str`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_cmd_env(
    cmd: *mut TyCommand,
    name: *mut u8,
    val: *mut u8,
) -> *mut TyCommand {
    // SAFETY: Caller guarantees `cmd`, `name`, and `val` are valid.
    // `env_names` and `env_vals` are parallel lists of identical length
    // maintained by `ty_process_command`, `ty_process_cmd_env`, and
    // `ty_process_cmd_env_clear`, so `pos < (*(*cmd).env_vals).len` holds
    // whenever `pos` is found in `names`.
    unsafe {
        let target = str_bytes(name);
        let names = ptr_list_slice((*cmd).env_names);
        if let Some(pos) = names.iter().position(|&n| str_bytes(n) == target) {
            let slot = ((*(*cmd).env_vals).data as *mut *mut u8).add(pos);
            ptr::write(slot, val);
        } else {
            ptr_list_push((*cmd).env_names, name);
            ptr_list_push((*cmd).env_vals, val);
        }
    }
    cmd
}

/// `Command.env_clear(self) -> Command`.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_cmd_env_clear(cmd: *mut TyCommand) -> *mut TyCommand {
    // SAFETY: Caller guarantees `cmd` and its internal lists are valid.
    unsafe {
        (*cmd).inherit_env = 0;
        (*(*cmd).env_names).len = 0;
        (*(*cmd).env_vals).len = 0;
    }
    cmd
}

/// `Command.output(self) -> Result<Output, IoError>`.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`] and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_cmd_output(
    cmd: *const TyCommand,
    out: *mut *mut TyOutput,
) -> *mut TyIoError {
    // SAFETY: Caller guarantees `cmd` is valid.
    let prepared = match unsafe { prepare_command(cmd) } {
        Ok(p) => p,
        Err(err) => return err,
    };
    // SAFETY: Caller guarantees `cmd` is valid and `program` is a valid `str`.
    let (program_bytes, stdin_bytes) = unsafe { (str_bytes((*cmd).program), cmd_stdin_bytes(cmd)) };
    match run_output_impl(&prepared, stdin_bytes) {
        Ok((raw_status, stdout_buf, stderr_buf)) => {
            let status = alloc_exit_status(raw_status);
            let stdout = bytes_from_slice(&stdout_buf);
            let stderr = bytes_from_slice(&stderr_buf);
            let output = alloc_output(status, stdout, stderr);
            // SAFETY: Caller guarantees `out` is a valid writable slot.
            unsafe { succeed(out.cast(), output.cast()) }
        }
        Err(kind) => io_error_with_verb("run", kind, program_bytes),
    }
}

/// `Command.status(self) -> Result<ExitStatus, IoError>`.
///
/// # Safety
///
/// `cmd` must point at a valid [`TyCommand`] and `out` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_cmd_status(
    cmd: *const TyCommand,
    out: *mut *mut TyExitStatus,
) -> *mut TyIoError {
    // SAFETY: Caller guarantees `cmd` is valid.
    let prepared = match unsafe { prepare_command(cmd) } {
        Ok(p) => p,
        Err(err) => return err,
    };
    // SAFETY: Caller guarantees `cmd` is valid and `program` is a valid `str`.
    let (program_bytes, stdin_set, stdin_bytes) = unsafe {
        (
            str_bytes((*cmd).program),
            (*cmd).stdin_set != 0,
            cmd_stdin_bytes(cmd),
        )
    };
    match run_status_impl(&prepared, stdin_set, stdin_bytes) {
        Ok(raw_status) => {
            let status = alloc_exit_status(raw_status);
            // SAFETY: Caller guarantees `out` is a valid writable slot.
            unsafe { succeed(out.cast(), status.cast()) }
        }
        Err(kind) => io_error_with_verb("run", kind, program_bytes),
    }
}

/// `Output.status(self) -> ExitStatus`.
///
/// # Safety
///
/// `o` must point at a valid [`TyOutput`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_output_status(o: *const TyOutput) -> *mut TyExitStatus {
    // SAFETY: Caller guarantees `o` is a valid `TyOutput`.
    unsafe { (*o).status }
}

/// `Output.stdout(self) -> bytes` (returns a fresh copy).
///
/// # Safety
///
/// `o` must point at a valid [`TyOutput`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_output_stdout(o: *const TyOutput) -> *mut TyList {
    // SAFETY: Caller guarantees `o` is a valid `TyOutput` whose `stdout` is a `bytes`.
    let slice = unsafe { bytes_slice((*o).stdout) };
    bytes_from_slice(slice)
}

/// `Output.stderr(self) -> bytes` (returns a fresh copy).
///
/// # Safety
///
/// `o` must point at a valid [`TyOutput`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_output_stderr(o: *const TyOutput) -> *mut TyList {
    // SAFETY: Caller guarantees `o` is a valid `TyOutput` whose `stderr` is a `bytes`.
    let slice = unsafe { bytes_slice((*o).stderr) };
    bytes_from_slice(slice)
}

/// `ExitStatus.code(self) -> int | None` (`>= 0` or `-1` sentinel).
///
/// # Safety
///
/// `st` must point at a valid [`TyExitStatus`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_status_code(st: *const TyExitStatus) -> i64 {
    // SAFETY: Caller guarantees `st` is a valid `TyExitStatus`.
    decode_code(unsafe { (*st).raw_status })
}

/// `ExitStatus.signal(self) -> int | None` (`>= 1` or `-1` sentinel).
///
/// # Safety
///
/// `st` must point at a valid [`TyExitStatus`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_status_signal(st: *const TyExitStatus) -> i64 {
    // SAFETY: Caller guarantees `st` is a valid `TyExitStatus`.
    decode_signal(unsafe { (*st).raw_status })
}

/// `ExitStatus.success(self) -> bool`.
///
/// # Safety
///
/// `st` must point at a valid [`TyExitStatus`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_status_success(st: *const TyExitStatus) -> u8 {
    // SAFETY: Caller guarantees `st` is a valid `TyExitStatus`.
    decode_success(unsafe { (*st).raw_status })
}

/// `ExitStatus.exit_code(self) -> int` (`0..=255`).
///
/// # Safety
///
/// `st` must point at a valid [`TyExitStatus`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn ty_process_status_exit_code(st: *const TyExitStatus) -> i64 {
    // SAFETY: Caller guarantees `st` is a valid `TyExitStatus`.
    decode_exit_code(unsafe { (*st).raw_status })
}

#[cfg(test)]
#[path = "process_spawn_tests.rs"]
mod tests;
