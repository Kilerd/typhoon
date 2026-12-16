//! The functions and macros of the repository that take Typhoon source, by
//! argument, and those whose string arguments are never source (RFC-0015
//! §4.13 #1).
//!
//! A sink is matched two ways. To rewrite a literal written as its
//! argument, the call must surely name it: by its one-segment path through
//! a crate or module that exports it, by the file's own definition when the
//! table lists that file, or by a name the file imports from there; never a
//! method, a longer path, or a name the file neither defines nor imports.
//! To report a string that may reach a sink, any call that may name it
//! counts, a shared helper called by its bare name included. Test helpers
//! such as `ok`, `module`, or `messages` mean different things in different
//! crates, and some files define a helper of the same name that takes
//! something else.

/// How a sink reads its source argument.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shape {
    /// A whole module.
    Module,
    /// Code the helper wraps before parsing it.
    Wrapped(Wrapper),
}

/// What a helper wraps its argument in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Wrapper {
    /// Statements, wrapped in `fn main() { ... }`.
    Main,
    /// `match` arms, wrapped in `match x { ... }` inside `fn main`.
    Arms,
    /// What follows `let ` in a statement of `fn main`.
    LetTail,
}

impl Wrapper {
    /// The text before and after the argument.
    pub(crate) fn parts(self) -> (&'static str, &'static str) {
        match self {
            Wrapper::Main => ("fn main() {\n", "\n}\n"),
            Wrapper::Arms => ("fn main() {\n    match x {\n", "\n    }\n}\n"),
            Wrapper::LetTail => ("fn main() {\n    let ", "\n}\n"),
        }
    }
}

/// A function or macro argument that takes source.
struct Sink {
    name: &'static str,
    arg: usize,
    shape: Shape,
    /// The path prefix under which the name means this; `""` everywhere.
    under: &'static str,
    /// The files whose definition of the name means this. A file that
    /// defines the name itself calls this sink only if it is one of them.
    defs: &'static [&'static str],
    /// The paths a call or an import may name it through, as in
    /// `typhoon_driver::compile_source` or `use common::module`.
    via: &'static [&'static str],
}

const fn module(name: &'static str, arg: usize, under: &'static str) -> Sink {
    Sink {
        name,
        arg,
        shape: Shape::Module,
        under,
        defs: &[],
        via: &[],
    }
}

const fn wrapped(name: &'static str, wrapper: Wrapper, under: &'static str) -> Sink {
    Sink {
        name,
        arg: 0,
        shape: Shape::Wrapped(wrapper),
        under,
        defs: &[],
        via: &[],
    }
}

impl Sink {
    const fn defs(self, defs: &'static [&'static str]) -> Sink {
        Sink { defs, ..self }
    }

    const fn via(self, via: &'static [&'static str]) -> Sink {
        Sink { via, ..self }
    }

    /// Whether a definition is shared, in a library or a `common` test
    /// module, so that a file may call it without naming it.
    fn shared(&self) -> bool {
        self.defs
            .iter()
            .any(|d| d.contains("/src/") || d.contains("/common/"))
    }
}

const SEMA: &str = "crates/sema/tests/";
const PARSER: &str = "crates/parser/tests/";
const DRIVER: &str = "crates/driver/tests/";
const CODEGEN: &str = "crates/codegen/tests/";
const WASM: &str = "crates/codegen-wasm/tests/";
const PLAYGROUND: &str = "crates/playground/src/";

const DRIVER_LIB: &[&str] = &["crates/driver/src/lib.rs"];
const CODEGEN_LIB: &[&str] = &["crates/codegen/src/lib.rs"];
const WASM_LIB: &[&str] = &[
    "crates/codegen-wasm/src/lib.rs",
    "crates/driver/src/wasm.rs",
];
const LOADER_LIB: &[&str] = &["crates/loader/src/lib.rs"];
const PLAYGROUND_LIB: &[&str] = &["crates/playground/src/lib.rs"];
const VIA_WASM: &[&str] = &["typhoon_codegen_wasm", "typhoon_driver", "wasm", "crate"];
const VIA_PLAYGROUND: &[&str] = &["typhoon_playground", "crate", "super"];

const SEMA_CHECK: &[&str] = &[
    "crates/sema/tests/aug_assign.rs",
    "crates/sema/tests/bindings.rs",
    "crates/sema/tests/check.rs",
    "crates/sema/tests/common/check.rs",
    "crates/sema/tests/match_heap.rs",
];
const SEMA_OK: &[&str] = &[
    "crates/sema/tests/aug_assign.rs",
    "crates/sema/tests/bindings.rs",
    "crates/sema/tests/check.rs",
    "crates/sema/tests/common/program.rs",
    "crates/sema/tests/enums.rs",
    "crates/sema/tests/generics.rs",
    "crates/sema/tests/match_trees.rs",
    "crates/sema/tests/traits.rs",
];
const SEMA_REJECTS: &[&str] = &[
    "crates/sema/tests/aug_assign.rs",
    "crates/sema/tests/bindings.rs",
    "crates/sema/tests/check.rs",
    "crates/sema/tests/generics.rs",
    "crates/sema/tests/matching.rs",
    "crates/sema/tests/traits.rs",
];
const SEMA_MAIN: &[&str] = &[
    "crates/sema/tests/bindings.rs",
    "crates/sema/tests/check.rs",
];
const PARSER_COMMON: &[&str] = &["crates/parser/tests/common/mod.rs"];
const CODEGEN_IR: &[&str] = &[
    "crates/codegen/tests/common/ir.rs",
    "crates/codegen/tests/ir.rs",
    "crates/codegen/tests/result_ir.rs",
    "crates/codegen/tests/std_io_ir.rs",
];
const WASM_WAT: &[&str] = &[
    "crates/codegen-wasm/tests/common/wat.rs",
    "crates/codegen-wasm/tests/result_wat.rs",
    "crates/codegen-wasm/tests/wat.rs",
];
const MATCH_SCALE: &[&str] = &["crates/driver/tests/match_scale.rs"];
const STD_IO: &[&str] = &["crates/driver/tests/std_io.rs"];
const WASM_VS_NATIVE: &[&str] = &["crates/driver/tests/wasm_vs_native.rs"];

/// The functions that take source, from their definitions in the
/// repository.
const CALLS: &[Sink] = &[
    // The compiler's own entry points: the file name, then the source.
    module("compile_and_run", 1, DRIVER)
        .defs(&["crates/driver/tests/common/wasm.rs"])
        .via(&["wasm", "common"]),
    module("compile_source", 1, "")
        .defs(DRIVER_LIB)
        .via(&["typhoon_driver"]),
    module("compile_source_with_std_sources", 1, "")
        .defs(DRIVER_LIB)
        .via(&["typhoon_driver"]),
    module("compile_to_ir", 1, "")
        .defs(DRIVER_LIB)
        .via(&["typhoon_driver"]),
    module("compile_to_ir_with_std_sources", 1, "")
        .defs(DRIVER_LIB)
        .via(&["typhoon_driver"]),
    module("compile_to_llvm_ir", 1, "")
        .defs(CODEGEN_LIB)
        .via(&["typhoon_codegen"]),
    module("compile_to_llvm_ir_with_std_sources", 1, "")
        .defs(CODEGEN_LIB)
        .via(&["typhoon_codegen"]),
    module("compile_to_wasm", 1, "")
        .defs(WASM_LIB)
        .via(VIA_WASM),
    module("compile_to_wasm_with_std_sources", 1, "")
        .defs(WASM_LIB)
        .via(VIA_WASM),
    module("load_single_source", 1, "")
        .defs(LOADER_LIB)
        .via(&["typhoon_loader"]),
    module("load_single_source_with_std_sources", 1, "")
        .defs(LOADER_LIB)
        .via(&["typhoon_loader"]),
    module("parse_module", 1, "")
        .defs(&["crates/parser/src/lib.rs"])
        .via(&["typhoon_parser"]),
    module("tree_locals_of", 1, "")
        .defs(&["crates/codegen-wasm/src/lib.rs"])
        .via(&["typhoon_codegen_wasm"]),
    // The playground's entry points take the source first.
    module("compile", 0, PLAYGROUND)
        .defs(PLAYGROUND_LIB)
        .via(VIA_PLAYGROUND),
    module("compile_playground", 0, PLAYGROUND)
        .defs(PLAYGROUND_LIB)
        .via(VIA_PLAYGROUND),
    module("compile_playground_with_std_sources", 0, PLAYGROUND)
        .defs(PLAYGROUND_LIB)
        .via(VIA_PLAYGROUND),
    module("compile_wasm", 0, PLAYGROUND)
        .defs(PLAYGROUND_LIB)
        .via(VIA_PLAYGROUND),
    module("compile_wasm_playground", 0, PLAYGROUND)
        .defs(PLAYGROUND_LIB)
        .via(VIA_PLAYGROUND),
    module("compile_wasm_playground_with_std_sources", 0, PLAYGROUND)
        .defs(PLAYGROUND_LIB)
        .via(VIA_PLAYGROUND),
    // Test helpers.
    module("check", 0, SEMA)
        .defs(SEMA_CHECK)
        .via(&["common", "check"]),
    module("err", 0, SEMA).defs(&["crates/sema/tests/check.rs"]),
    module("ok", 0, SEMA)
        .defs(SEMA_OK)
        .via(&["common", "program"]),
    module("rejects", 0, SEMA).defs(SEMA_REJECTS),
    wrapped("in_main", Wrapper::Main, SEMA).defs(SEMA_MAIN),
    wrapped("ok_main", Wrapper::Main, SEMA).defs(SEMA_MAIN),
    wrapped("rejects_main", Wrapper::Main, SEMA).defs(SEMA_MAIN),
    wrapped("with_max", Wrapper::Main, SEMA).defs(&["crates/sema/tests/generics.rs"]),
    wrapped("with_stack", Wrapper::Main, SEMA).defs(&["crates/sema/tests/generics.rs"]),
    module("dump", 0, PARSER).defs(&["crates/parser/tests/semicolons.rs"]),
    module("first_help", 0, PARSER).defs(&["crates/parser/tests/modules.rs"]),
    module("has_error", 0, PARSER).defs(&["crates/parser/tests/errors.rs"]),
    module("messages", 0, PARSER)
        .defs(PARSER_COMMON)
        .via(&["common"]),
    module("module", 0, PARSER)
        .defs(PARSER_COMMON)
        .via(&["common"]),
    module("module_with_diags", 0, PARSER)
        .defs(PARSER_COMMON)
        .via(&["common"]),
    module("one_error", 0, PARSER).defs(&[
        "crates/parser/tests/bindings.rs",
        "crates/parser/tests/errors.rs",
        "crates/parser/tests/results.rs",
    ]),
    module("only_enum", 0, PARSER).defs(&["crates/parser/tests/enums.rs"]),
    module("only_fn", 0, PARSER).defs(&["crates/parser/tests/items.rs"]),
    module("only_impl", 0, PARSER).defs(&["crates/parser/tests/items.rs"]),
    module("only_message", 0, PARSER).defs(&["crates/parser/tests/modules.rs"]),
    module("only_struct", 0, PARSER).defs(&["crates/parser/tests/items.rs"]),
    module("rendered_errors", 0, PARSER)
        .defs(PARSER_COMMON)
        .via(&["common"]),
    module("reports", 0, PARSER).defs(&["crates/parser/tests/semicolons.rs"]),
    wrapped("ann_type", Wrapper::LetTail, PARSER).defs(&["crates/parser/tests/types.rs"]),
    wrapped("in_main", Wrapper::Main, PARSER).defs(&["crates/parser/tests/bindings.rs"]),
    wrapped("match_arms", Wrapper::Main, PARSER).defs(&["crates/parser/tests/enums.rs"]),
    wrapped("only", Wrapper::Main, PARSER).defs(&[
        "crates/parser/tests/bindings.rs",
        "crates/parser/tests/stmts.rs",
    ]),
    wrapped("patterns", Wrapper::Arms, PARSER).defs(&["crates/parser/tests/enums.rs"]),
    wrapped("stmts", Wrapper::Main, PARSER)
        .defs(PARSER_COMMON)
        .via(&["common"]),
    wrapped("stmts_dump", Wrapper::Main, PARSER)
        .defs(PARSER_COMMON)
        .via(&["common"]),
    wrapped("wrap_in_main", Wrapper::Main, PARSER)
        .defs(PARSER_COMMON)
        .via(&["common"]),
    module("ir", 0, CODEGEN).defs(CODEGEN_IR).via(&["common"]),
    module("ir_of", 0, CODEGEN).defs(&["crates/codegen/tests/dict_slice_ir.rs"]),
    module("compile", 0, "crates/codegen-wasm/src/")
        .defs(&["crates/codegen-wasm/src/emit/tests.rs"]),
    module("main_trees", 0, WASM).defs(&["crates/codegen-wasm/tests/match_locals.rs"]),
    module("wasm", 0, WASM).defs(&["crates/codegen-wasm/tests/std_io_wat.rs"]),
    module("wat", 0, WASM).defs(WASM_WAT).via(&["common"]),
    module("check_source", 1, WASM).defs(&["crates/codegen-wasm/tests/ffi.rs"]),
    module("compile", 0, "crates/cli/tests/").defs(&["crates/cli/tests/match_determinism.rs"]),
    module("output", 0, DRIVER).defs(&["crates/driver/tests/wasm_backend.rs"]),
    module("arm_by_arm_counted", 1, DRIVER).defs(MATCH_SCALE),
    module("assert_fails_alike", 1, DRIVER).defs(STD_IO),
    module("assert_native_matches_node", 1, DRIVER).defs(STD_IO),
    module("both", 1, DRIVER).defs(MATCH_SCALE),
    module("check_raw", 1, DRIVER).defs(WASM_VS_NATIVE),
    module("compile_native", 1, DRIVER)
        .defs(&["crates/driver/tests/common/proc.rs"])
        .via(&["common", "proc"]),
    module("compile_node_pkg", 1, DRIVER)
        .defs(&["crates/driver/tests/common/proc.rs"])
        .via(&["common", "proc"]),
    module("compiles", 1, DRIVER).defs(MATCH_SCALE),
    module("compiles_to_wasm", 1, DRIVER).defs(MATCH_SCALE),
    module("run_native", 1, DRIVER)
        .defs(&["crates/driver/tests/common/mod.rs"])
        .via(&["common"]),
    module("run_native_raw", 1, DRIVER).defs(WASM_VS_NATIVE),
    module("single_file_errors", 1, DRIVER).defs(&["crates/driver/tests/source_std.rs"]),
    module("trees_counted", 1, DRIVER).defs(MATCH_SCALE),
];

/// The macros that take source, each defined by `macro_rules!` in the one
/// file that calls it.
const MACROS: &[Sink] = &[
    module("differential", 1, DRIVER).defs(WASM_VS_NATIVE),
    module("snapshot_error", 1, SEMA).defs(&["crates/sema/tests/check.rs"]),
    module("snapshot_ir", 1, CODEGEN).defs(&["crates/codegen/tests/ir.rs"]),
    module("snapshot_wat", 1, WASM).defs(&["crates/codegen-wasm/tests/wat.rs"]),
];

/// The functions that take a table of `(file name, source)` pairs as their
/// first argument: each source of a `.ty` file is a whole module.
const TABLES: &[Sink] = &[
    module("with", 0, "").via(&["MemoryProvider"]),
    module("load_files", 0, "crates/loader/tests/")
        .defs(&["crates/loader/tests/case.rs", "crates/loader/tests/load.rs"]),
    module("check", 0, SEMA).defs(&["crates/sema/tests/modules.rs"]),
    module("err", 0, SEMA).defs(&["crates/sema/tests/modules.rs"]),
    module("ok", 0, SEMA).defs(&["crates/sema/tests/modules.rs"]),
];

/// The struct fields that hold source: `StdSourceModule { source, .. }`.
const FIELDS: &[(&str, &str)] = &[("StdSourceModule", "source")];

/// Functions whose string arguments, passed as they are, are never source:
/// lexer inputs, golden directive scanners, and expressions.
const DATA_CALLS: &[(&str, &str)] = &[
    ("assert_holes_slice_their_span", "crates/lexer/"),
    ("assert_recovers", "crates/lexer/"),
    ("content_kinds", "crates/lexer/"),
    ("content_kinds_lossy", "crates/lexer/"),
    ("dump", "crates/lexer/"),
    ("error_span", "crates/lexer/"),
    ("finish", "crates/lexer/"),
    ("kinds", "crates/lexer/"),
    ("kinds_lossy", "crates/lexer/"),
    ("lex", "crates/lexer/"),
    ("lex_ok", "crates/lexer/"),
    ("messages", "crates/lexer/"),
    ("only_error", "crates/lexer/"),
    ("parts", "crates/lexer/"),
    ("repeat_eq", "crates/lexer/"),
    ("report", "crates/lexer/"),
    ("run", "crates/lexer/"),
    ("str_value", "crates/lexer/"),
    ("tokenize", ""),
    ("parse_directives", ""),
    ("parse_source_milestone", ""),
    ("source_rank", ""),
    ("expr", PARSER),
    ("expr_dump", PARSER),
    ("expr_with_diags", PARSER),
    ("parse_expr", ""),
    ("ret_type", PARSER),
];

/// String methods that look their argument up, never put it in their
/// result. (`replace` and `join` put theirs in, so they are not here.)
const DATA_METHODS: &[&str] = &[
    "contains",
    "ends_with",
    "eq",
    "expect",
    "expect_err",
    "find",
    "matches",
    "ne",
    "rfind",
    "rsplit_once",
    "split",
    "split_once",
    "starts_with",
    "strip_prefix",
    "strip_suffix",
    "trim_end_matches",
    "trim_start_matches",
];

/// Macros whose arguments are compared or printed, never run.
const DATA_MACROS: &[&str] = &[
    "assert",
    "assert_eq",
    "assert_ne",
    "debug_assert",
    "debug_assert_eq",
    "debug_assert_ne",
    "matches",
];

/// How a call names the function it calls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Callee<'a> {
    /// `name(...)`.
    Bare,
    /// `value.name(...)`.
    Method,
    /// `path::name(...)`, through one segment.
    Path(&'a str),
    /// `a::path::name(...)`, by the segment before the name.
    Nested(&'a str),
}

/// A name a `use` item imports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Import {
    /// The name the file calls it by.
    pub(crate) name: String,
    /// The name it has where it is defined, before any `as`.
    pub(crate) original: String,
    /// The first segment of the item's path.
    pub(crate) root: String,
}

/// What a file defines and imports, to tell which function a bare name
/// calls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Names {
    /// The functions and macros the file defines.
    pub(crate) defined: Vec<String>,
    /// The names the file imports one by one, never through a glob.
    pub(crate) imported: Vec<Import>,
}

/// A call to `name` at argument `arg` in the file `path`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Call<'a> {
    pub(crate) path: &'a str,
    pub(crate) name: &'a str,
    pub(crate) arg: usize,
    pub(crate) callee: Callee<'a>,
    pub(crate) names: &'a Names,
}

/// How the function a call may name reads the string at its argument, if
/// it may take source there.
pub(crate) fn call(call: &Call<'_>) -> Option<Shape> {
    find(CALLS, call, false)
}

/// How the macro a call may name reads its argument, if it may take source
/// there.
pub(crate) fn macro_call(call: &Call<'_>) -> Option<Shape> {
    find(MACROS, call, false)
}

/// How the function or macro a call surely names reads the string at its
/// argument, if it takes source there: the only calls whose literal
/// arguments are rewritten.
pub(crate) fn confirmed(call: &Call<'_>, is_macro: bool) -> Option<Shape> {
    find(if is_macro { MACROS } else { CALLS }, call, true)
}

/// Whether the function a call names takes a table of `(file name,
/// source)` pairs at the argument.
pub(crate) fn table(call: &Call<'_>) -> bool {
    find(TABLES, call, false).is_some()
}

/// Whether the call may be `std::fs::write` or `fs::write`, whose second
/// argument is the content of the file its first names.
pub(crate) fn writes_file(call: &Call<'_>) -> bool {
    call.name == "write" && matches!(call.callee, Callee::Path("fs") | Callee::Nested("fs"))
}

fn find(sinks: &[Sink], call: &Call<'_>, sure: bool) -> Option<Shape> {
    sinks
        .iter()
        .find(|s| {
            s.name == call.name
                && s.arg == call.arg
                && call.path.starts_with(s.under)
                && names(s, call, sure)
        })
        .map(|s| s.shape)
}

/// Whether the call names the sink's definition: a path the sink allows,
/// the file's own definition when it is one of the sink's, or a name the
/// file imports from a path the sink allows. Unless `sure`, a longer path
/// counts by its last segment, and a name the file neither defines nor
/// imports counts when the definition is shared.
fn names(sink: &Sink, call: &Call<'_>, sure: bool) -> bool {
    let defined = |name: &str| call.names.defined.iter().any(|d| d == name);
    match call.callee {
        Callee::Method => false,
        Callee::Path(segment) => sink.via.contains(&segment),
        Callee::Nested(segment) => !sure && sink.via.contains(&segment),
        Callee::Bare if defined(call.name) => sink.defs.contains(&call.path),
        Callee::Bare => match call.names.imported.iter().find(|i| i.name == call.name) {
            Some(import) => {
                sink.via.contains(&import.root.as_str()) && (!sure || import.original == sink.name)
            }
            None => !sure && sink.shared(),
        },
    }
}

/// Whether the field `field` of a `ty { ... }` literal holds source.
pub(crate) fn field(ty: &str, field: &str) -> bool {
    FIELDS.iter().any(|&(t, f)| t == ty && f == field)
}

/// Whether the function or method a call names never takes a string as
/// source.
pub(crate) fn data_call(call: &Call<'_>) -> bool {
    match call.callee {
        Callee::Method => DATA_METHODS.contains(&call.name),
        Callee::Bare | Callee::Path(_) | Callee::Nested(_) => DATA_CALLS
            .iter()
            .any(|&(n, under)| n == call.name && call.path.starts_with(under)),
    }
}

/// Whether the macro `name!` never takes source.
pub(crate) fn data_macro(name: &str) -> bool {
    DATA_MACROS.contains(&name)
}

/// The argument of a formatting macro that is its template:
/// `format!("...")`, `writeln!(out, "...")`, `assert_eq!(a, b, "...")`.
pub(crate) fn template_arg(name: &str) -> Option<usize> {
    match name {
        "eprint" | "eprintln" | "format" | "format_args" | "panic" | "print" | "println"
        | "todo" | "unimplemented" | "unreachable" => Some(0),
        "assert" | "debug_assert" | "write" | "writeln" => Some(1),
        "assert_eq" | "assert_ne" | "debug_assert_eq" | "debug_assert_ne" => Some(2),
        _ => None,
    }
}
