//! The functions and macros of the repository that take Typhoon source, by
//! argument, and those whose string arguments are never source (RFC-0015
//! §4.13 #1). A string reaches the rewriter only through one of these
//! sinks; every other string that looks like a program is reported.
//!
//! A sink applies under a path prefix: test helpers such as `ok`, `module`,
//! or `messages` mean different things in different crates.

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
}

const fn module(name: &'static str, arg: usize, under: &'static str) -> Sink {
    Sink {
        name,
        arg,
        shape: Shape::Module,
        under,
    }
}

const fn wrapped(name: &'static str, wrapper: Wrapper, under: &'static str) -> Sink {
    Sink {
        name,
        arg: 0,
        shape: Shape::Wrapped(wrapper),
        under,
    }
}

const SEMA: &str = "crates/sema/tests/";
const PARSER: &str = "crates/parser/tests/";
const DRIVER: &str = "crates/driver/tests/";

/// The functions that take source, from the definitions in the repository.
const CALLS: &[Sink] = &[
    // The compiler's own entry points: the file name, then the source.
    module("compile_and_run", 1, ""),
    module("compile_source", 1, ""),
    module("compile_source_with_std_sources", 1, ""),
    module("compile_to_ir", 1, ""),
    module("compile_to_ir_with_std_sources", 1, ""),
    module("compile_to_llvm_ir", 1, ""),
    module("compile_to_llvm_ir_with_std_sources", 1, ""),
    module("compile_to_wasm", 1, ""),
    module("compile_to_wasm_with_std_sources", 1, ""),
    module("load_single_source", 1, ""),
    module("load_single_source_with_std_sources", 1, ""),
    module("parse_module", 1, ""),
    module("tree_locals_of", 1, ""),
    // The playground's entry points take the source first.
    module("compile", 0, "crates/playground/src/"),
    module("compile_playground", 0, "crates/playground/src/"),
    module(
        "compile_playground_with_std_sources",
        0,
        "crates/playground/src/",
    ),
    module("compile_wasm", 0, "crates/playground/src/"),
    module("compile_wasm_playground", 0, "crates/playground/src/"),
    module(
        "compile_wasm_playground_with_std_sources",
        0,
        "crates/playground/src/",
    ),
    // Test helpers.
    module("check", 0, SEMA),
    module("err", 0, SEMA),
    module("ok", 0, SEMA),
    module("rejects", 0, SEMA),
    wrapped("in_main", Wrapper::Main, SEMA),
    wrapped("ok_main", Wrapper::Main, SEMA),
    wrapped("rejects_main", Wrapper::Main, SEMA),
    wrapped("with_max", Wrapper::Main, SEMA),
    wrapped("with_stack", Wrapper::Main, SEMA),
    module("dump", 0, PARSER),
    module("first_help", 0, PARSER),
    module("has_error", 0, PARSER),
    module("messages", 0, PARSER),
    module("module", 0, PARSER),
    module("module_with_diags", 0, PARSER),
    module("one_error", 0, PARSER),
    module("only_enum", 0, PARSER),
    module("only_fn", 0, PARSER),
    module("only_impl", 0, PARSER),
    module("only_message", 0, PARSER),
    module("only_struct", 0, PARSER),
    module("rendered_errors", 0, PARSER),
    module("reports", 0, PARSER),
    wrapped("ann_type", Wrapper::LetTail, PARSER),
    wrapped("in_main", Wrapper::Main, PARSER),
    wrapped("match_arms", Wrapper::Main, PARSER),
    wrapped("only", Wrapper::Main, PARSER),
    wrapped("patterns", Wrapper::Arms, PARSER),
    wrapped("stmts", Wrapper::Main, PARSER),
    wrapped("stmts_dump", Wrapper::Main, PARSER),
    wrapped("wrap_in_main", Wrapper::Main, PARSER),
    module("ir", 0, "crates/codegen/tests/"),
    module("ir_of", 0, "crates/codegen/tests/"),
    module("compile", 0, "crates/codegen-wasm/src/"),
    module("main_trees", 0, "crates/codegen-wasm/tests/"),
    module("wasm", 0, "crates/codegen-wasm/tests/"),
    module("wat", 0, "crates/codegen-wasm/tests/"),
    module("check_source", 1, "crates/codegen-wasm/tests/"),
    module("compile", 0, "crates/cli/tests/"),
    module("output", 0, DRIVER),
    module("arm_by_arm_counted", 1, DRIVER),
    module("assert_fails_alike", 1, DRIVER),
    module("assert_native_matches_node", 1, DRIVER),
    module("both", 1, DRIVER),
    module("check_raw", 1, DRIVER),
    module("compile_native", 1, DRIVER),
    module("compile_node_pkg", 1, DRIVER),
    module("compiles", 1, DRIVER),
    module("compiles_to_wasm", 1, DRIVER),
    module("run_native", 1, DRIVER),
    module("run_native_raw", 1, DRIVER),
    module("single_file_errors", 1, DRIVER),
    module("trees_counted", 1, DRIVER),
];

/// The macros that take source.
const MACROS: &[Sink] = &[
    module("differential", 1, DRIVER),
    module("snapshot_error", 1, SEMA),
    module("snapshot_ir", 1, "crates/codegen/tests/"),
    module("snapshot_wat", 1, "crates/codegen-wasm/tests/"),
];

/// The struct fields that hold source: `StdSourceModule { source, .. }`.
const FIELDS: &[(&str, &str)] = &[("StdSourceModule", "source")];

/// Functions whose string arguments, passed as they are, are never source:
/// lexer inputs, golden directive scanners, expressions, and string
/// matching.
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
    // Methods that look a string up rather than run it.
    ("contains", ""),
    ("ends_with", ""),
    ("eq", ""),
    ("expect", ""),
    ("expect_err", ""),
    ("find", ""),
    ("join", ""),
    ("matches", ""),
    ("ne", ""),
    ("replace", ""),
    ("rfind", ""),
    ("rsplit_once", ""),
    ("split", ""),
    ("split_once", ""),
    ("starts_with", ""),
    ("strip_prefix", ""),
    ("strip_suffix", ""),
    ("trim_end_matches", ""),
    ("trim_start_matches", ""),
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

/// How the function `name` at argument `arg` reads a string in the file
/// `path`, if it takes source there.
pub(crate) fn call(path: &str, name: &str, arg: usize) -> Option<Shape> {
    find(CALLS, path, name, arg)
}

/// How the macro `name!` at argument `arg` reads a string in `path`.
pub(crate) fn macro_call(path: &str, name: &str, arg: usize) -> Option<Shape> {
    find(MACROS, path, name, arg)
}

fn find(sinks: &[Sink], path: &str, name: &str, arg: usize) -> Option<Shape> {
    sinks
        .iter()
        .find(|s| s.name == name && s.arg == arg && path.starts_with(s.under))
        .map(|s| s.shape)
}

/// Whether the field `field` of a `ty { ... }` literal holds source.
pub(crate) fn field(ty: &str, field: &str) -> bool {
    FIELDS.iter().any(|&(t, f)| t == ty && f == field)
}

/// Whether the function `name` never takes a string as source in `path`.
pub(crate) fn data_call(path: &str, name: &str) -> bool {
    DATA_CALLS
        .iter()
        .any(|&(n, under)| n == name && path.starts_with(under))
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
