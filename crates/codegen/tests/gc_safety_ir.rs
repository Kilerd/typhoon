//! The runtime declarations DESIGN §5.1.1 #2 constrains: every function that
//! hands back a list or `bytes` header is declared without a `noalias` return
//! and without allocator or memory attributes, at every place the emitter
//! declares it. Checked on the IR text, so it does not depend on whether the
//! optimiser of a given target would exploit the attribute.

/// The runtime functions that return a list or `bytes` header directly.
const DIRECT: [&str; 11] = [
    "ty_list_new",
    "ty_list_concat",
    "ty_list_sorted",
    "ty_str_split",
    "ty_dict_keys",
    "ty_dict_values",
    "ty_dict_items",
    "ty_bytes_from",
    "ty_bytes_slice",
    "ty_bytes_concat",
    "ty_env_args",
];

/// The runtime functions that hand a list or `bytes` header back through an
/// out slot; what they return is the error.
const OUT_SLOT: [&str; 4] = [
    "ty_io_read_stdin_bytes",
    "ty_fs_read_bytes",
    "ty_fs_list_dir",
    "ty_net_poller_wait",
];

/// One program per emitter site that declares one of the functions above, with
/// the functions it must declare. `ty_list_new` and `ty_bytes_from` are
/// declared at several sites, each reached by a program without the others.
const CASES: &[(&str, &[&str], &str)] = &[
    (
        "list literal",
        &["ty_list_new"],
        "fn main() {\n    let xs = [1, 2];\n    print(len(xs));\n}\n",
    ),
    (
        "presized comprehension",
        &["ty_list_new"],
        "fn main() {\n    let n = 3;\n    let xs = [i * 2 for i in range(n)];\n    print(len(xs));\n}\n",
    ),
    (
        "empty bytes",
        &["ty_list_new"],
        "fn main() {\n    let b = bytes();\n    print(len(b));\n}\n",
    ),
    (
        "bytes literal",
        &["ty_bytes_from"],
        "fn main() {\n    let b = b\"ab\";\n    print(len(b));\n}\n",
    ),
    (
        "str.encode",
        &["ty_bytes_from"],
        "fn main() {\n    let b = \"ab\".encode();\n    print(len(b));\n}\n",
    ),
    (
        "list concatenation and sorted",
        &["ty_list_concat", "ty_list_sorted"],
        "fn main() {\n    let xs = [3, 1] + [2];\n    print(sorted(xs));\n}\n",
    ),
    (
        "str.split",
        &["ty_str_split"],
        "fn main() {\n    let parts = \"a,b\".split(\",\");\n    print(len(parts));\n}\n",
    ),
    (
        "dict views",
        &["ty_dict_keys", "ty_dict_values", "ty_dict_items"],
        "fn main() {\n    let d = {\"a\": 1};\n    print(len(d.keys()), len(d.values()), len(d.items()));\n}\n",
    ),
    (
        "bytes slice and concatenation",
        &["ty_bytes_slice", "ty_bytes_concat"],
        "fn main() {\n    let b = b\"abc\";\n    let c = b[0:2] + b;\n    print(len(c));\n}\n",
    ),
    (
        "env.args",
        &["ty_env_args"],
        "import std.env;\n\nfn main() {\n    print(len(env.args()));\n}\n",
    ),
    (
        "out slots",
        &OUT_SLOT,
        "\
import std.fs;
import std.io;
import std.net;

fn read_all() -> Result<int, io.IoError> {
    let raw = io.read_stdin_bytes()?;
    let data = fs.read_bytes(\"x.bin\")?;
    let names = fs.list_dir(\".\")?;
    let p = net.poller()?;
    let events = p.wait(0)?;
    return Ok(len(raw) + len(data) + len(names) + len(events));
}

fn main() {
    let r = read_all();
    if r is Err {
        print(0);
    }
}
",
    ),
];

/// Every `declare` line of `symbol` in `ir`.
fn declarations<'a>(ir: &'a str, symbol: &str) -> Vec<&'a str> {
    let needle = format!("@{symbol}(");
    ir.lines()
        .filter(|line| line.starts_with("declare ") && line.contains(&needle))
        .collect()
}

/// Why `line`, a declaration of a header-returning function, breaks DESIGN
/// §5.1.1 #2 or #3, if it does.
fn violation(line: &str) -> Option<&'static str> {
    let (ret, rest) = line.split_once('@')?;
    let fn_attrs = after_params(rest);
    if ret.contains("noalias") {
        return Some("a `noalias` return");
    }
    if fn_attrs.contains('#') {
        return Some("an attribute group, which could hide either");
    }
    let banned = [
        "allocsize",
        "allockind",
        "alloc-family",
        "memory(",
        "readonly",
        "readnone",
    ];
    if banned.iter().any(|attr| fn_attrs.contains(attr)) {
        return Some("an allocator or memory attribute");
    }
    None
}

/// What follows the parameter list in `rest`, a declaration from its symbol
/// name on: the function attributes.
fn after_params(rest: &str) -> &str {
    let mut depth = 0;
    for (at, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return &rest[at + 1..];
                }
            }
            _ => {}
        }
    }
    ""
}

#[test]
fn header_returning_runtime_functions_stay_aliasable() {
    let mut seen = Vec::new();
    for (label, symbols, program) in CASES {
        let ir = typhoon_codegen::compile_to_llvm_ir("gc.ty", program)
            .unwrap_or_else(|diags| panic!("{label}: {}", diags.join("\n")));
        for symbol in *symbols {
            assert!(
                !declarations(&ir, symbol).is_empty(),
                "{label}: no `declare` of @{symbol}:\n{ir}"
            );
        }
        for symbol in DIRECT.iter().chain(&OUT_SLOT) {
            let lines = declarations(&ir, symbol);
            assert!(
                lines.len() <= 1,
                "{label}: @{symbol} declared differently: {lines:#?}"
            );
            for line in lines {
                if let Some(problem) = violation(line) {
                    panic!("{label}: @{symbol} has {problem}: {line}");
                }
                seen.push(*symbol);
            }
        }
    }
    for symbol in DIRECT.iter().chain(&OUT_SLOT) {
        assert!(seen.contains(symbol), "no case declares @{symbol}");
    }
}

#[test]
fn the_check_rejects_what_it_guards_against() {
    let ok = "declare ptr @ty_list_new(i64, i8, i64) nounwind";
    assert_eq!(violation(ok), None);
    let readonly_param = "declare ptr @ty_bytes_from(ptr nocapture readonly, i64) nounwind";
    assert_eq!(violation(readonly_param), None);
    for bad in [
        "declare noalias ptr @ty_list_new(i64, i8, i64) nounwind",
        "declare ptr @ty_list_new(i64, i8, i64) nounwind allocsize(0)",
        "declare ptr @ty_list_new(i64, i8, i64) nounwind memory(argmem: read)",
        "declare ptr @ty_list_new(i64, i8, i64) #3",
    ] {
        assert!(violation(bad).is_some(), "{bad}");
    }
}
