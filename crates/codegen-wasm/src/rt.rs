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

macro_rules! define_rt {
    ($( $(#[doc = $doc:literal])+ $variant:ident => $name:literal, )+) => {
        /// One runtime entry point the generated module can import.
        ///
        /// The order of the variants is the order the imports appear in the module,
        /// which keeps the emitted binary (and its WAT snapshot) stable.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Rt {
            $(
                $(#[doc = $doc])+
                $variant,
            )+
        }

        impl Rt {
            const COUNT: usize = <[Rt]>::len(&[$(Rt::$variant,)+]);

            /// Every runtime function, in import order.
            pub const ALL: [Rt; Self::COUNT] = [$(Rt::$variant,)+];

            /// The exported symbol name.
            pub fn name(self) -> &'static str {
                match self {
                    $(Rt::$variant => $name,)+
                }
            }
        }
    };
}

define_rt! {
    /// `ty_rt_init()`: start the runtime.
    Init => "ty_rt_init",
    /// `ty_rt_exit(code)`: flush stdout, tell the host, trap.
    Exit => "ty_rt_exit",
    /// `ty_panic(msg, len)`: abort with `panic: <msg>` and exit code 101.
    Panic => "ty_panic",
    /// `ty_alloc(size)`: a traced allocation.
    Alloc => "ty_alloc",
    /// `ty_alloc_atomic(size)`: a pointer-free allocation.
    AllocAtomic => "ty_alloc_atomic",
    /// `ty_print_int(value)`.
    PrintInt => "ty_print_int",
    /// `ty_print_float(value)`.
    PrintFloat => "ty_print_float",
    /// `ty_print_bool(value)`.
    PrintBool => "ty_print_bool",
    /// `ty_print_str(ptr, len)`: raw bytes, no quoting.
    PrintStr => "ty_print_str",
    /// `ty_print_str_repr(str)`: the quoted form used inside containers.
    PrintStrRepr => "ty_print_str_repr",
    /// `ty_print_sep()`: the single space between `print` arguments.
    PrintSep => "ty_print_sep",
    /// `ty_print_end()`: the trailing newline.
    PrintEnd => "ty_print_end",
    /// `ty_int_pow(base, exp)`.
    IntPow => "ty_int_pow",
    /// `ty_float_pow(base, exp)`: shared `libm::pow` implementation used by
    /// both backends.
    FloatPow => "ty_float_pow",
    /// `ty_str_concat(a, b)`.
    StrConcat => "ty_str_concat",
    /// `ty_str_eq(a, b)`.
    StrEq => "ty_str_eq",
    /// `ty_str_cmp(a, b)`.
    StrCmp => "ty_str_cmp",
    /// `ty_str_contains(haystack, needle)`.
    StrContains => "ty_str_contains",
    /// `ty_str_startswith(s, prefix)`.
    StrStartsWith => "ty_str_startswith",
    /// `ty_str_endswith(s, suffix)`.
    StrEndsWith => "ty_str_endswith",
    /// `ty_str_find(s, needle)`.
    StrFind => "ty_str_find",
    /// `ty_str_upper(s)`.
    StrUpper => "ty_str_upper",
    /// `ty_str_lower(s)`.
    StrLower => "ty_str_lower",
    /// `ty_str_strip(s)`.
    StrStrip => "ty_str_strip",
    /// `ty_str_split(s, sep)`.
    StrSplit => "ty_str_split",
    /// `ty_str_join(sep, parts)`.
    StrJoin => "ty_str_join",
    /// `ty_str_replace(s, old, new)`.
    StrReplace => "ty_str_replace",
    /// `ty_str_char_at(s, byte_offset)`.
    StrCharAt => "ty_str_char_at",
    /// `ty_str_from_int(value)`.
    StrFromInt => "ty_str_from_int",
    /// `ty_str_from_float(value)`.
    StrFromFloat => "ty_str_from_float",
    /// `ty_str_from_bool(value)`.
    StrFromBool => "ty_str_from_bool",
    /// `ty_str_from_float_fixed(value, precision)`.
    StrFromFloatFixed => "ty_str_from_float_fixed",
    /// `ty_list_new(elem_size, atomic, cap)`.
    ListNew => "ty_list_new",
    /// `ty_list_grow(list, elem_size, atomic, needed)`.
    ListGrow => "ty_list_grow",
    /// `ty_list_insert_slot(list, index, elem_size, atomic)`.
    ListInsertSlot => "ty_list_insert_slot",
    /// `ty_list_concat(a, b, elem_size, atomic)`.
    ListConcat => "ty_list_concat",
    /// `ty_dict_new(desc, val_size, val_align, val_atomic)`: a dict or a set.
    DictNew => "ty_dict_new",
    /// `ty_dict_find(table, key) -> slot or 0`.
    DictFind => "ty_dict_find",
    /// `ty_dict_get(table, key) -> slot`, panicking on a missing key.
    DictGet => "ty_dict_get",
    /// `ty_dict_insert(table, key) -> slot`.
    DictInsert => "ty_dict_insert",
    /// `ty_dict_remove(table, key) -> slot or 0`.
    DictRemove => "ty_dict_remove",
    /// `ty_dict_pop(table, key) -> slot`, panicking on a missing key.
    DictPop => "ty_dict_pop",
    /// `ty_dict_keys(table) -> list<K>`.
    DictKeys => "ty_dict_keys",
    /// `ty_dict_values(table) -> list<V>`.
    DictValues => "ty_dict_values",
    /// `ty_dict_items(table) -> list<tuple<K, V>>`.
    DictItems => "ty_dict_items",
    /// `ty_key_buf() -> ptr`: where a tuple key is laid out for a lookup.
    KeyBuf => "ty_key_buf",
    /// `ty_list_sorted(list, desc) -> list`.
    ListSorted => "ty_list_sorted",
    /// `ty_str_slice(s, start, stop) -> str`.
    StrSlice => "ty_str_slice",
    /// `ty_repr_begin()`: start capturing `print` output for `repr(x)`.
    ReprBegin => "ty_repr_begin",
    /// `ty_repr_end() -> str`: the captured output.
    ReprEnd => "ty_repr_end",
    /// `ty_str_hash(s) -> int`: `hash(s)`.
    StrHash => "ty_str_hash",
    /// `ty_dict_probe(table, hash, after) -> pos`: one step of a class-key
    /// lookup (DESIGN §3.11).
    DictProbe => "ty_dict_probe",
    /// `ty_dict_probe_key(table, pos) -> key`.
    DictProbeKey => "ty_dict_probe_key",
    /// `ty_dict_probe_key_ptr(table, pos) -> ptr` (`KEY_VALUE` inline key slot).
    DictProbeKeyPtr => "ty_dict_probe_key_ptr",
    /// `ty_dict_probe_slot(table, hash, pos) -> slot or 0`.
    DictProbeSlot => "ty_dict_probe_slot",
    /// `ty_dict_probe_insert(table, key, hash, pos) -> slot`.
    DictProbeInsert => "ty_dict_probe_insert",
    /// `ty_dict_probe_remove(table, hash, pos) -> slot or 0`.
    DictProbeRemove => "ty_dict_probe_remove",
    /// `ty_dict_key_missing(repr)`: the `key not found` panic of a class key.
    DictKeyMissing => "ty_dict_key_missing",
    /// `ty_repr_suspend()`: let a `__repr__` run for an element print to
    /// stdout while a capture is open (DESIGN §3.11).
    ReprSuspend => "ty_repr_suspend",
    /// `ty_repr_resume()`: back to the open capture.
    ReprResume => "ty_repr_resume",
    /// `ty_int_parse(s, out) -> error`: `int.parse(s)`, writing the number
    /// to `out` and returning 0, or returning a static error `str`.
    IntParse => "ty_int_parse",
    /// `ty_float_parse(s, out) -> error`: `float.parse(s)`, likewise.
    FloatParse => "ty_float_parse",
    /// `ty_main_error(msg, len)`: the `error: <msg>` exit, code 1, of a
    /// `main` that returned an `Err`.
    MainError => "ty_main_error",
    /// `ty_env_args() -> list<str>` (RFC-0006 §4.8 #1).
    EnvArgs => "ty_env_args",
    /// `ty_io_read_stdin(out) -> err_ptr`.
    IoReadStdin => "ty_io_read_stdin",
    /// `ty_io_read_line(out) -> err_ptr`.
    IoReadLine => "ty_io_read_line",
    /// `ty_fs_read_text(path, out) -> err_ptr`.
    FsReadText => "ty_fs_read_text",
    /// `ty_io_error_message(e) -> str`.
    IoErrorMessage => "ty_io_error_message",
    /// `ty_print_io_error(e)`.
    PrintIoError => "ty_print_io_error",
    /// `ty_bytes_from(src, n) -> bytes` (RFC-0009 §4.11 #2).
    BytesFrom => "ty_bytes_from",
    /// `ty_bytes_extend(b, src, n)`.
    BytesExtend => "ty_bytes_extend",
    /// `ty_bytes_find(b, src, n) -> i64`.
    BytesFind => "ty_bytes_find",
    /// `ty_bytes_startswith(b, src, n) -> u8`.
    BytesStartsWith => "ty_bytes_startswith",
    /// `ty_bytes_endswith(b, src, n) -> u8`.
    BytesEndsWith => "ty_bytes_endswith",
    /// `ty_bytes_eq(a, c) -> u8`.
    BytesEq => "ty_bytes_eq",
    /// `ty_bytes_concat(a, c) -> bytes`.
    BytesConcat => "ty_bytes_concat",
    /// `ty_bytes_slice(b, start, stop) -> bytes`.
    BytesSlice => "ty_bytes_slice",
    /// `ty_bytes_decode(b, out) -> err_ptr`.
    BytesDecode => "ty_bytes_decode",
    /// `ty_bytes_decode_lossy(b) -> str`.
    BytesDecodeLossy => "ty_bytes_decode_lossy",
    /// `ty_print_bytes(b)`.
    PrintBytes => "ty_print_bytes",
    /// `ty_ord(s) -> i64`.
    Ord => "ty_ord",
    /// `ty_chr(n) -> str`.
    Chr => "ty_chr",
    /// `ty_fs_read_bytes(path, out) -> err_ptr`.
    FsReadBytes => "ty_fs_read_bytes",
    /// `ty_eprint_begin()` (RFC-0010 §4.12 #3).
    EprintBegin => "ty_eprint_begin",
    /// `ty_eprint_end()`.
    EprintEnd => "ty_eprint_end",
    /// `ty_io_write(data, n)`.
    IoWrite => "ty_io_write",
    /// `ty_io_write_err(data, n)`.
    IoWriteErr => "ty_io_write_err",
    /// `ty_rt_flush_stdout()`.
    FlushStdout => "ty_rt_flush_stdout",
    /// `ty_io_read_stdin_bytes(out) -> err_ptr`.
    IoReadStdinBytes => "ty_io_read_stdin_bytes",
    /// `ty_process_exit(code)`.
    ProcessExit => "ty_process_exit",
    /// `ty_env_get(name) -> str | null`.
    EnvGet => "ty_env_get",
    /// `ty_time_ns(clock) -> i64`.
    TimeNs => "ty_time_ns",
    /// `ty_time_secs(clock) -> f64`.
    TimeSecs => "ty_time_secs",
    /// `ty_fs_write(path, data, n) -> err_ptr`.
    FsWrite => "ty_fs_write",
    /// `ty_fs_list_dir(path, out) -> err_ptr`.
    FsListDir => "ty_fs_list_dir",
    /// `ty_fs_kind(path) -> i32`.
    FsKind => "ty_fs_kind",
}

impl Rt {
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
            Rt::DictProbeKey | Rt::DictProbeKeyPtr => (&[I, L], &[I]),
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
