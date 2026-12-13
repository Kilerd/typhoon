//! The runtime functions the generated module imports.
//!
//! A Typhoon wasm program is two modules (DESIGN §6.2.1): `crates/runtime`
//! compiled for `wasm32-unknown-unknown`, and the user module emitted here.
//! The user module imports the runtime's linear memory as `env.memory` and
//! every `ty_*` function it calls from `env`, so both halves work on the same
//! heap and the runtime is shared byte for byte with the native backend.
//!
//! The signatures below are the C ones of `crates/runtime/src/lib.rs` read
//! through the wasm32 C ABI: a pointer and a `usize` are `i32`, a `u8` is
//! `i32`, an `i64` is `i64` and an `f64` is `f64`. They are checked against the
//! real module at link time — an instantiation with a mismatched import fails
//! loudly — and the golden differential suite runs every program through it.

use wasm_encoder::ValType;

const I: ValType = ValType::I32;
const L: ValType = ValType::I64;
const F: ValType = ValType::F64;

/// One runtime entry point the generated module can import.
///
/// The order of the variants is the order the imports appear in the module,
/// which keeps the emitted binary (and its WAT snapshot) stable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Rt {
    /// `ty_rt_init()`: start the runtime.
    Init,
    /// `ty_rt_exit(code)`: flush stdout, tell the host, trap.
    Exit,
    /// `ty_panic(msg, len)`: abort with `panic: <msg>` and exit code 101.
    Panic,
    /// `ty_alloc(size)`: a traced allocation.
    Alloc,
    /// `ty_alloc_atomic(size)`: a pointer-free allocation.
    AllocAtomic,
    /// `ty_print_int(value)`.
    PrintInt,
    /// `ty_print_float(value)`.
    PrintFloat,
    /// `ty_print_bool(value)`.
    PrintBool,
    /// `ty_print_str(ptr, len)`: raw bytes, no quoting.
    PrintStr,
    /// `ty_print_str_repr(str)`: the quoted form used inside containers.
    PrintStrRepr,
    /// `ty_print_sep()`: the single space between `print` arguments.
    PrintSep,
    /// `ty_print_end()`: the trailing newline.
    PrintEnd,
    /// `ty_int_pow(base, exp)`.
    IntPow,
    /// `ty_float_pow(base, exp)`: shared `libm::pow` implementation used by
    /// both backends.
    FloatPow,
    /// `ty_str_concat(a, b)`.
    StrConcat,
    /// `ty_str_eq(a, b)`.
    StrEq,
    /// `ty_str_cmp(a, b)`.
    StrCmp,
    /// `ty_str_contains(haystack, needle)`.
    StrContains,
    /// `ty_str_startswith(s, prefix)`.
    StrStartsWith,
    /// `ty_str_endswith(s, suffix)`.
    StrEndsWith,
    /// `ty_str_find(s, needle)`.
    StrFind,
    /// `ty_str_upper(s)`.
    StrUpper,
    /// `ty_str_lower(s)`.
    StrLower,
    /// `ty_str_strip(s)`.
    StrStrip,
    /// `ty_str_split(s, sep)`.
    StrSplit,
    /// `ty_str_join(sep, parts)`.
    StrJoin,
    /// `ty_str_replace(s, old, new)`.
    StrReplace,
    /// `ty_str_char_at(s, byte_offset)`.
    StrCharAt,
    /// `ty_str_from_int(value)`.
    StrFromInt,
    /// `ty_str_from_float(value)`.
    StrFromFloat,
    /// `ty_str_from_bool(value)`.
    StrFromBool,
    /// `ty_str_from_float_fixed(value, precision)`.
    StrFromFloatFixed,
    /// `ty_list_new(elem_size, atomic, cap)`.
    ListNew,
    /// `ty_list_grow(list, elem_size, atomic, needed)`.
    ListGrow,
    /// `ty_list_insert_slot(list, index, elem_size, atomic)`.
    ListInsertSlot,
    /// `ty_list_concat(a, b, elem_size, atomic)`.
    ListConcat,
    /// `ty_dict_new(desc, val_size, val_align, val_atomic)`: a dict or a set.
    DictNew,
    /// `ty_dict_find(table, key) -> slot or 0`.
    DictFind,
    /// `ty_dict_get(table, key) -> slot`, panicking on a missing key.
    DictGet,
    /// `ty_dict_insert(table, key) -> slot`.
    DictInsert,
    /// `ty_dict_remove(table, key) -> slot or 0`.
    DictRemove,
    /// `ty_dict_pop(table, key) -> slot`, panicking on a missing key.
    DictPop,
    /// `ty_dict_keys(table) -> list<K>`.
    DictKeys,
    /// `ty_dict_values(table) -> list<V>`.
    DictValues,
    /// `ty_dict_items(table) -> list<tuple<K, V>>`.
    DictItems,
    /// `ty_key_buf() -> ptr`: where a tuple key is laid out for a lookup.
    KeyBuf,
    /// `ty_list_sorted(list, desc) -> list`.
    ListSorted,
    /// `ty_str_slice(s, start, stop) -> str`.
    StrSlice,
    /// `ty_repr_begin()`: start capturing `print` output for `repr(x)`.
    ReprBegin,
    /// `ty_repr_end() -> str`: the captured output.
    ReprEnd,
    /// `ty_str_hash(s) -> int`: `hash(s)`.
    StrHash,
    /// `ty_dict_probe(table, hash, after) -> pos`: one step of a class-key
    /// lookup (DESIGN §3.11).
    DictProbe,
    /// `ty_dict_probe_key(table, pos) -> key`.
    DictProbeKey,
    /// `ty_dict_probe_slot(table, hash, pos) -> slot or 0`.
    DictProbeSlot,
    /// `ty_dict_probe_insert(table, key, hash, pos) -> slot`.
    DictProbeInsert,
    /// `ty_dict_probe_remove(table, hash, pos) -> slot or 0`.
    DictProbeRemove,
    /// `ty_dict_key_missing(repr)`: the `key not found` panic of a class key.
    DictKeyMissing,
    /// `ty_repr_suspend()`: let a `__repr__` run for an element print to
    /// stdout while a capture is open (DESIGN §3.11).
    ReprSuspend,
    /// `ty_repr_resume()`: back to the open capture.
    ReprResume,
    /// `ty_int_parse(s, out) -> error`: `int.parse(s)`, writing the number
    /// to `out` and returning 0, or returning a static error `str`.
    IntParse,
    /// `ty_float_parse(s, out) -> error`: `float.parse(s)`, likewise.
    FloatParse,
    /// `ty_main_error(msg, len)`: the `error: <msg>` exit, code 1, of a
    /// `main` that returned an `Err`.
    MainError,
    /// `ty_env_args() -> list<str>` (RFC-0006 §4.8 #1).
    EnvArgs,
    /// `ty_io_read_stdin(out) -> err_ptr`.
    IoReadStdin,
    /// `ty_io_read_line(out) -> err_ptr`.
    IoReadLine,
    /// `ty_fs_read_text(path, out) -> err_ptr`.
    FsReadText,
    /// `ty_io_error_message(e) -> str`.
    IoErrorMessage,
    /// `ty_print_io_error(e)`.
    PrintIoError,
    /// `ty_bytes_from(src, n) -> bytes` (RFC-0009 §4.11 #2).
    BytesFrom,
    /// `ty_bytes_extend(b, src, n)`.
    BytesExtend,
    /// `ty_bytes_find(b, src, n) -> i64`.
    BytesFind,
    /// `ty_bytes_startswith(b, src, n) -> u8`.
    BytesStartsWith,
    /// `ty_bytes_endswith(b, src, n) -> u8`.
    BytesEndsWith,
    /// `ty_bytes_eq(a, c) -> u8`.
    BytesEq,
    /// `ty_bytes_concat(a, c) -> bytes`.
    BytesConcat,
    /// `ty_bytes_slice(b, start, stop) -> bytes`.
    BytesSlice,
    /// `ty_bytes_decode(b, out) -> err_ptr`.
    BytesDecode,
    /// `ty_bytes_decode_lossy(b) -> str`.
    BytesDecodeLossy,
    /// `ty_print_bytes(b)`.
    PrintBytes,
    /// `ty_ord(s) -> i64`.
    Ord,
    /// `ty_chr(n) -> str`.
    Chr,
    /// `ty_fs_read_bytes(path, out) -> err_ptr`.
    FsReadBytes,
    /// `ty_eprint_begin()` (RFC-0010 §4.12 #3).
    EprintBegin,
    /// `ty_eprint_end()`.
    EprintEnd,
    /// `ty_io_write(data, n)`.
    IoWrite,
    /// `ty_io_write_err(data, n)`.
    IoWriteErr,
    /// `ty_rt_flush_stdout()`.
    FlushStdout,
    /// `ty_io_read_stdin_bytes(out) -> err_ptr`.
    IoReadStdinBytes,
    /// `ty_process_exit(code)`.
    ProcessExit,
    /// `ty_env_get(name) -> str | null`.
    EnvGet,
    /// `ty_time_ns(clock) -> i64`.
    TimeNs,
    /// `ty_time_secs(clock) -> f64`.
    TimeSecs,
    /// `ty_fs_write(path, data, n) -> err_ptr`.
    FsWrite,
    /// `ty_fs_list_dir(path, out) -> err_ptr`.
    FsListDir,
    /// `ty_fs_kind(path) -> i32`.
    FsKind,
}

impl Rt {
    /// Every runtime function, in import order.
    pub const ALL: [Rt; 95] = [
        Rt::Init,
        Rt::Exit,
        Rt::Panic,
        Rt::Alloc,
        Rt::AllocAtomic,
        Rt::PrintInt,
        Rt::PrintFloat,
        Rt::PrintBool,
        Rt::PrintStr,
        Rt::PrintStrRepr,
        Rt::PrintSep,
        Rt::PrintEnd,
        Rt::IntPow,
        Rt::FloatPow,
        Rt::StrConcat,
        Rt::StrEq,
        Rt::StrCmp,
        Rt::StrContains,
        Rt::StrStartsWith,
        Rt::StrEndsWith,
        Rt::StrFind,
        Rt::StrUpper,
        Rt::StrLower,
        Rt::StrStrip,
        Rt::StrSplit,
        Rt::StrJoin,
        Rt::StrReplace,
        Rt::StrCharAt,
        Rt::StrFromInt,
        Rt::StrFromFloat,
        Rt::StrFromBool,
        Rt::StrFromFloatFixed,
        Rt::ListNew,
        Rt::ListGrow,
        Rt::ListInsertSlot,
        Rt::ListConcat,
        Rt::DictNew,
        Rt::DictFind,
        Rt::DictGet,
        Rt::DictInsert,
        Rt::DictRemove,
        Rt::DictPop,
        Rt::DictKeys,
        Rt::DictValues,
        Rt::DictItems,
        Rt::KeyBuf,
        Rt::ListSorted,
        Rt::StrSlice,
        Rt::ReprBegin,
        Rt::ReprEnd,
        Rt::StrHash,
        Rt::DictProbe,
        Rt::DictProbeKey,
        Rt::DictProbeSlot,
        Rt::DictProbeInsert,
        Rt::DictProbeRemove,
        Rt::DictKeyMissing,
        Rt::ReprSuspend,
        Rt::ReprResume,
        Rt::IntParse,
        Rt::FloatParse,
        Rt::MainError,
        Rt::EnvArgs,
        Rt::IoReadStdin,
        Rt::IoReadLine,
        Rt::FsReadText,
        Rt::IoErrorMessage,
        Rt::PrintIoError,
        Rt::BytesFrom,
        Rt::BytesExtend,
        Rt::BytesFind,
        Rt::BytesStartsWith,
        Rt::BytesEndsWith,
        Rt::BytesEq,
        Rt::BytesConcat,
        Rt::BytesSlice,
        Rt::BytesDecode,
        Rt::BytesDecodeLossy,
        Rt::PrintBytes,
        Rt::Ord,
        Rt::Chr,
        Rt::FsReadBytes,
        Rt::EprintBegin,
        Rt::EprintEnd,
        Rt::IoWrite,
        Rt::IoWriteErr,
        Rt::FlushStdout,
        Rt::IoReadStdinBytes,
        Rt::ProcessExit,
        Rt::EnvGet,
        Rt::TimeNs,
        Rt::TimeSecs,
        Rt::FsWrite,
        Rt::FsListDir,
        Rt::FsKind,
    ];

    /// The exported symbol name.
    pub fn name(self) -> &'static str {
        match self {
            Rt::Init => "ty_rt_init",
            Rt::Exit => "ty_rt_exit",
            Rt::Panic => "ty_panic",
            Rt::Alloc => "ty_alloc",
            Rt::AllocAtomic => "ty_alloc_atomic",
            Rt::PrintInt => "ty_print_int",
            Rt::PrintFloat => "ty_print_float",
            Rt::PrintBool => "ty_print_bool",
            Rt::PrintStr => "ty_print_str",
            Rt::PrintStrRepr => "ty_print_str_repr",
            Rt::PrintSep => "ty_print_sep",
            Rt::PrintEnd => "ty_print_end",
            Rt::IntPow => "ty_int_pow",
            Rt::FloatPow => "ty_float_pow",
            Rt::StrConcat => "ty_str_concat",
            Rt::StrEq => "ty_str_eq",
            Rt::StrCmp => "ty_str_cmp",
            Rt::StrContains => "ty_str_contains",
            Rt::StrStartsWith => "ty_str_startswith",
            Rt::StrEndsWith => "ty_str_endswith",
            Rt::StrFind => "ty_str_find",
            Rt::StrUpper => "ty_str_upper",
            Rt::StrLower => "ty_str_lower",
            Rt::StrStrip => "ty_str_strip",
            Rt::StrSplit => "ty_str_split",
            Rt::StrJoin => "ty_str_join",
            Rt::StrReplace => "ty_str_replace",
            Rt::StrCharAt => "ty_str_char_at",
            Rt::StrFromInt => "ty_str_from_int",
            Rt::StrFromFloat => "ty_str_from_float",
            Rt::StrFromBool => "ty_str_from_bool",
            Rt::StrFromFloatFixed => "ty_str_from_float_fixed",
            Rt::ListNew => "ty_list_new",
            Rt::ListGrow => "ty_list_grow",
            Rt::ListInsertSlot => "ty_list_insert_slot",
            Rt::ListConcat => "ty_list_concat",
            Rt::DictNew => "ty_dict_new",
            Rt::DictFind => "ty_dict_find",
            Rt::DictGet => "ty_dict_get",
            Rt::DictInsert => "ty_dict_insert",
            Rt::DictRemove => "ty_dict_remove",
            Rt::DictPop => "ty_dict_pop",
            Rt::DictKeys => "ty_dict_keys",
            Rt::DictValues => "ty_dict_values",
            Rt::DictItems => "ty_dict_items",
            Rt::KeyBuf => "ty_key_buf",
            Rt::ListSorted => "ty_list_sorted",
            Rt::StrSlice => "ty_str_slice",
            Rt::ReprBegin => "ty_repr_begin",
            Rt::ReprEnd => "ty_repr_end",
            Rt::StrHash => "ty_str_hash",
            Rt::DictProbe => "ty_dict_probe",
            Rt::DictProbeKey => "ty_dict_probe_key",
            Rt::DictProbeSlot => "ty_dict_probe_slot",
            Rt::DictProbeInsert => "ty_dict_probe_insert",
            Rt::DictProbeRemove => "ty_dict_probe_remove",
            Rt::DictKeyMissing => "ty_dict_key_missing",
            Rt::ReprSuspend => "ty_repr_suspend",
            Rt::ReprResume => "ty_repr_resume",
            Rt::IntParse => "ty_int_parse",
            Rt::FloatParse => "ty_float_parse",
            Rt::MainError => "ty_main_error",
            Rt::EnvArgs => "ty_env_args",
            Rt::IoReadStdin => "ty_io_read_stdin",
            Rt::IoReadLine => "ty_io_read_line",
            Rt::FsReadText => "ty_fs_read_text",
            Rt::IoErrorMessage => "ty_io_error_message",
            Rt::PrintIoError => "ty_print_io_error",
            Rt::BytesFrom => "ty_bytes_from",
            Rt::BytesExtend => "ty_bytes_extend",
            Rt::BytesFind => "ty_bytes_find",
            Rt::BytesStartsWith => "ty_bytes_startswith",
            Rt::BytesEndsWith => "ty_bytes_endswith",
            Rt::BytesEq => "ty_bytes_eq",
            Rt::BytesConcat => "ty_bytes_concat",
            Rt::BytesSlice => "ty_bytes_slice",
            Rt::BytesDecode => "ty_bytes_decode",
            Rt::BytesDecodeLossy => "ty_bytes_decode_lossy",
            Rt::PrintBytes => "ty_print_bytes",
            Rt::Ord => "ty_ord",
            Rt::Chr => "ty_chr",
            Rt::FsReadBytes => "ty_fs_read_bytes",
            Rt::EprintBegin => "ty_eprint_begin",
            Rt::EprintEnd => "ty_eprint_end",
            Rt::IoWrite => "ty_io_write",
            Rt::IoWriteErr => "ty_io_write_err",
            Rt::FlushStdout => "ty_rt_flush_stdout",
            Rt::IoReadStdinBytes => "ty_io_read_stdin_bytes",
            Rt::ProcessExit => "ty_process_exit",
            Rt::EnvGet => "ty_env_get",
            Rt::TimeNs => "ty_time_ns",
            Rt::TimeSecs => "ty_time_secs",
            Rt::FsWrite => "ty_fs_write",
            Rt::FsListDir => "ty_fs_list_dir",
            Rt::FsKind => "ty_fs_kind",
        }
    }

    /// The wasm signature: `(params, results)`.
    pub fn signature(self) -> (&'static [ValType], &'static [ValType]) {
        match self {
            Rt::Init
            | Rt::PrintSep
            | Rt::PrintEnd
            | Rt::ReprBegin
            | Rt::ReprSuspend
            | Rt::ReprResume => (&[], &[]),
            Rt::ReprEnd => (&[], &[I]),
            Rt::StrHash => (&[I], &[L]),

            Rt::Exit | Rt::PrintBool | Rt::PrintStrRepr => (&[I], &[]),
            Rt::Panic | Rt::PrintStr | Rt::MainError => (&[I, I], &[]),
            Rt::Alloc | Rt::AllocAtomic => (&[I], &[I]),
            Rt::PrintInt => (&[L], &[]),
            Rt::PrintFloat => (&[F], &[]),
            Rt::IntPow => (&[L, L], &[L]),
            Rt::FloatPow => (&[F, F], &[F]),
            Rt::StrConcat
            | Rt::IntParse
            | Rt::FloatParse
            | Rt::StrSplit
            | Rt::StrJoin
            | Rt::StrEq
            | Rt::StrContains
            | Rt::StrStartsWith
            | Rt::StrEndsWith => (&[I, I], &[I]),
            Rt::StrCmp | Rt::StrFind => (&[I, I], &[L]),
            Rt::StrUpper | Rt::StrLower | Rt::StrStrip | Rt::StrFromBool => (&[I], &[I]),
            Rt::StrReplace => (&[I, I, I], &[I]),
            Rt::StrCharAt => (&[I, L], &[I]),
            Rt::StrFromInt => (&[L], &[I]),
            Rt::StrFromFloat => (&[F], &[I]),
            Rt::StrFromFloatFixed => (&[F, L], &[I]),
            Rt::ListNew => (&[L, I, L], &[I]),
            Rt::ListGrow => (&[I, L, I, L], &[]),
            Rt::ListInsertSlot => (&[I, L, L, I], &[I]),
            Rt::ListConcat => (&[I, I, L, I], &[I]),
            Rt::DictNew => (&[L, L, L, I], &[I]),
            Rt::DictFind | Rt::DictGet | Rt::DictInsert | Rt::DictRemove | Rt::DictPop => {
                (&[I, L], &[I])
            }
            Rt::DictKeys | Rt::DictValues | Rt::DictItems => (&[I], &[I]),
            Rt::KeyBuf => (&[], &[I]),
            Rt::ListSorted => (&[I, L], &[I]),
            Rt::StrSlice => (&[I, L, L], &[I]),
            Rt::DictProbe => (&[I, L, L], &[L]),
            Rt::DictProbeKey => (&[I, L], &[I]),
            Rt::DictProbeSlot | Rt::DictProbeRemove => (&[I, L, L], &[I]),
            Rt::DictProbeInsert => (&[I, L, L, L], &[I]),
            Rt::DictKeyMissing | Rt::PrintIoError => (&[I], &[]),
            Rt::EnvArgs => (&[], &[I]),
            Rt::IoReadStdin | Rt::IoReadLine | Rt::IoErrorMessage => (&[I], &[I]),
            Rt::FsReadText | Rt::FsReadBytes | Rt::BytesDecode | Rt::BytesEq | Rt::BytesConcat => {
                (&[I, I], &[I])
            }
            Rt::BytesFrom => (&[I, L], &[I]),
            Rt::BytesExtend => (&[I, I, L], &[]),
            Rt::BytesFind => (&[I, I, L], &[L]),
            Rt::BytesStartsWith | Rt::BytesEndsWith => (&[I, I, L], &[I]),
            Rt::BytesSlice => (&[I, L, L], &[I]),
            Rt::BytesDecodeLossy => (&[I], &[I]),
            Rt::PrintBytes => (&[I], &[]),
            Rt::Ord => (&[I], &[L]),
            Rt::Chr => (&[L], &[I]),
            Rt::EprintBegin | Rt::EprintEnd | Rt::FlushStdout => (&[], &[]),
            Rt::IoWrite | Rt::IoWriteErr => (&[I, L], &[]),
            Rt::IoReadStdinBytes | Rt::EnvGet => (&[I], &[I]),
            Rt::ProcessExit => (&[L], &[]),
            Rt::TimeNs => (&[I], &[L]),
            Rt::TimeSecs => (&[I], &[F]),
            Rt::FsWrite => (&[I, I, L], &[I]),
            Rt::FsListDir => (&[I, I], &[I]),
            Rt::FsKind => (&[I], &[I]),
        }
    }
}

#[cfg(test)]
mod tests;
