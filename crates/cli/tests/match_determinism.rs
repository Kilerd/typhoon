//! A `match` compiles to the same code every time (RFC-0008 §4.8 #2).
//!
//! Whether a `match` gets a decision tree depends only on the program: the
//! work of building the tree is paid for at fixed rates, not by how often
//! the compiler's hash maps compare keys. That count changes with the
//! random seed each map is made with, so it would change from run to run.
//! Each program here is on the work limit, where one more unit of work
//! decides between the tree and the arm-by-arm lowering. Each is compiled
//! many times in this process, where every map gets a seed of its own, and
//! in separate processes.

#[path = "../../../tests/support/scratch.rs"]
mod scratch;

use std::process::Command;

use scratch::Scratch;

/// `(literals, bytes)`: a `match` of that many `str` literals of that many
/// bytes each, then `_`.
///
/// Sixteen literals of 88,000 bytes were on the work limit of a tree when
/// the work was counted as the hash maps compared keys: a tree was built
/// only when no two keys were compared by chance, which changed from one
/// seed to the next. Sixteen of 131,064 bytes are on the limit as the work
/// is counted now: they build a tree, and a word more each would not.
const SHAPES: [(usize, usize); 2] = [(16, 88_000), (16, 131_064)];

/// How many times each program is compiled in this process.
const RUNS: usize = 16;

/// How many processes compile one program.
const PROCESSES: usize = 8;

/// A `match` of `count` `str` literals of `bytes` bytes each, which differ
/// only in their last bytes, and `_`.
fn literals(count: usize, bytes: usize) -> String {
    let arms = (0..count)
        .map(|i| {
            let digits = i.to_string();
            let zeros = "0".repeat(bytes.saturating_sub(digits.len()));
            format!("        \"{zeros}{digits}\" => {{ return {i}; }}")
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "fn f(s: str) -> int {{\n    match s {{\n{arms}\n        _ => {{ return -1; }}\n    }}\n}}\n\nfn main() {{\n    print(f(\"x\"));\n}}\n"
    )
}

/// The LLVM IR and the user wasm module of `src`.
fn compile(src: &str) -> (String, Vec<u8>) {
    let ir = typhoon_driver::compile_to_ir("literals.ty", src)
        .unwrap_or_else(|err| panic!("did not compile to LLVM IR: {err}"));
    let wasm = typhoon_driver::wasm::compile_to_wasm("literals.ty", src)
        .unwrap_or_else(|err| panic!("did not compile to wasm: {err}"));
    (ir, wasm)
}

#[test]
fn a_match_on_the_work_limit_compiles_to_the_same_code_in_one_process() {
    for (count, bytes) in SHAPES {
        let src = literals(count, bytes);
        let first = compile(&src);
        for run in 1..RUNS {
            // Not `assert_eq!`: the IR holds every literal.
            assert!(
                compile(&src) == first,
                "{count} literals of {bytes} bytes: run {run} compiled to other code than run 0"
            );
        }
    }
}

#[test]
fn a_match_on_the_work_limit_compiles_to_the_same_code_in_each_process() {
    let (count, bytes) = SHAPES[0];
    let scratch = Scratch::new("match-determinism");
    let file = scratch.join("literals.ty");
    std::fs::write(&file, literals(count, bytes)).expect("cannot write the program");
    let mut outputs = Vec::with_capacity(PROCESSES);
    for process in 0..PROCESSES {
        let ir = Command::new(env!("CARGO_BIN_EXE_typhoon"))
            .arg("emit-ir")
            .arg(&file)
            .output()
            .expect("failed to run the typhoon binary");
        assert!(
            ir.status.success(),
            "{}",
            String::from_utf8_lossy(&ir.stderr)
        );
        let dir = scratch.path().join(format!("wasm{process}"));
        let build = Command::new(env!("CARGO_BIN_EXE_typhoon"))
            .arg("build")
            .arg(&file)
            .args(["--target", "wasm", "-o"])
            .arg(&dir)
            .output()
            .expect("failed to run the typhoon binary");
        assert!(
            build.status.success(),
            "{}",
            String::from_utf8_lossy(&build.stderr)
        );
        let wasm = std::fs::read(dir.join("literals.wasm")).expect("no user module");
        outputs.push((ir.stdout, wasm));
    }
    for (process, output) in outputs.iter().enumerate().skip(1) {
        assert!(
            *output == outputs[0],
            "process {process} compiled to other code than process 0"
        );
    }
}
