//! How much of its heap a program still uses, as the program itself asks the
//! collector through a few lines of C.

use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;

use crate::build::{clang, output};
use crate::compiler::{Compiler, GC_STRESS, repo_root};
use crate::lsp_client::LIMIT;
use crate::proc::run_text;
use crate::scratch::Scratch;

/// What a program declares as `@link("probe.o") extern gc { ... }`. Declared by hand, as in `alloc_elision.rs`:
/// the header is not always there.
const PROBE_C: &str = r#"
#include <stddef.h>
#include <stdint.h>

extern void GC_gcollect(void);
extern size_t GC_get_heap_size(void);
extern size_t GC_get_free_bytes(void);

int64_t probe_live_bytes(void) {
    GC_gcollect();
    return (int64_t)(GC_get_heap_size() - GC_get_free_bytes());
}
"#;

/// Builds `program`, which can use the modules `parts` of the compiler and call
/// `gc.probe_live_bytes()`, runs it, and returns what it prints. Its heap is that
/// of a normal run, whatever `TYPHOON_GC_STRESS` says.
pub fn output_of(compiler: &Compiler, program: &str, parts: &[&str]) -> String {
    let scratch = Scratch::new("heap");
    let path = |name: &str| scratch.join(name);
    for part in parts {
        symlink(repo_root().join("compiler").join(part), path(part)).expect("a link");
    }
    fs::write(path("probe.c"), PROBE_C).expect("write the C part");
    fs::write(path("main.ty"), program).expect("write the program");
    let mut compile = clang();
    compile.args(["-O2", "-c"]).arg(path("probe.c"));
    let out = output(compile.arg("-o").arg(path("probe.o")));
    assert!(out.status.success(), "{out:?}");
    compiler
        .build(&path("main.ty"), &path("main"), &[])
        .unwrap_or_else(|err| panic!("the program did not compile:\n{err}"));

    let mut program = Command::new(path("main"));
    let (code, stdout, stderr) = run_text(program.env_remove(GC_STRESS), LIMIT);
    assert_eq!((code, stderr.as_str()), (0, ""));
    stdout
}

/// The same for a program that prints nothing but numbers.
pub fn numbers_of(compiler: &Compiler, program: &str, parts: &[&str]) -> Vec<i64> {
    output_of(compiler, program, parts)
        .split_whitespace()
        .map(|word| word.parse().expect("a number"))
        .collect()
}
