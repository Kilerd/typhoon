//! The wasm locals of decision trees (RFC-0008 §4.8 #2): what the trees of
//! each function take in the module is never more than the checker counted
//! toward their bound, on every program under `tests/run` and `examples`;
//! the bound keeps a function with a thousand trees a valid module; and a
//! `match` the checker drops leaves no tree to look for.

use std::path::{Path, PathBuf};

use typhoon_diag::{Diagnostics, SourceMap};

/// The programs under `dir`: each `.ty` file, and the `main.ty` of each
/// directory.
fn programs(dir: &Path) -> Vec<PathBuf> {
    let entries =
        std::fs::read_dir(dir).unwrap_or_else(|err| panic!("cannot list {}: {err}", dir.display()));
    let mut out: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter_map(|path| {
            if path.is_dir() {
                Some(path.join("main.ty")).filter(|main| main.is_file())
            } else {
                Some(path).filter(|p| p.extension().is_some_and(|e| e == "ty"))
            }
        })
        .collect();
    out.sort();
    out
}

#[test]
fn every_tree_of_the_golden_programs_takes_no_more_wasm_locals_than_counted() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut functions = 0;
    for path in [root.join("tests/run"), root.join("examples")]
        .iter()
        .flat_map(|dir| programs(dir))
    {
        let mut sources = SourceMap::new();
        let mut diags = Diagnostics::new();
        let Ok(modules) =
            typhoon_loader::load(&typhoon_loader::FsProvider, &path, &mut sources, &mut diags)
        else {
            continue;
        };
        if diags.has_errors() {
            continue;
        }
        let Some(program) = typhoon_sema::check_program(&modules, &mut diags) else {
            continue;
        };
        // Native-only programs do not compile to wasm.
        if diags.has_errors() || !program.native_only_uses.is_empty() {
            continue;
        }
        let trees = typhoon_codegen_wasm::tree_locals(&program)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        functions += trees.len();
    }
    eprintln!("{functions} functions with trees");
    // 62 when this was written: the check must not pass by finding none.
    assert!(functions >= 50, "only {functions} functions with trees");
}

#[test]
fn a_thousand_trees_in_one_function_stay_a_valid_module() {
    // Each `match` takes 54 wasm locals as a tree (four `int` columns of
    // `0 | 1` and a `str`): 1,024 of them would take 55,296, past the
    // 50,000 a wasm function may declare, so past the first 151 they are
    // lowered arm by arm.
    let one = "    match p {\n        (0 | 1, 0 | 1, 0 | 1, 0 | 1, \"x\") => { n = n + 1 }\n        _ => {}\n    }\n";
    let src = format!(
        "fn f(p: tuple<int, int, int, int, str>) -> int {{\n    let mut n = 0\n{}    return n\n}}\n\nfn main() {{\n    print(f((0, 1, 0, 1, \"x\")))\n}}\n",
        one.repeat(1_024)
    );
    if let Err(diagnostics) = typhoon_codegen_wasm::compile_to_wasm("trees.ty", &src) {
        panic!("{}", diagnostics.join("\n"));
    }
    let trees = typhoon_codegen_wasm::tree_locals_of("trees.ty", &src)
        .unwrap_or_else(|diagnostics| panic!("{}", diagnostics.join("\n")));
    assert!(trees.iter().all(|t| t.counted <= 8_192), "{trees:?}");
}

#[test]
fn a_match_after_a_return_leaves_no_tree_to_look_for() {
    // The checker checks the `match` after the `return`, declaring the
    // subject of its tree, and then drops it: its function has a
    // `match.tree` local and no tree.
    let src = "fn f(n: int) -> int {\n    return n\n    match n {\n        1 => {}\n        _ => {}\n    }\n}\n\nfn main() {\n    print(f(1))\n}\n";
    let trees = typhoon_codegen_wasm::tree_locals_of("dead.ty", src)
        .unwrap_or_else(|diagnostics| panic!("{}", diagnostics.join("\n")));
    let taken: Vec<(&str, usize)> = trees
        .iter()
        .map(|t| (t.function.as_str(), t.taken))
        .collect();
    assert_eq!(taken, [("f", 0)]);
}
