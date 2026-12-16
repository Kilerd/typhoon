//! The wasm locals of decision trees (RFC-0008 §4.8 #2): what the trees of
//! each function take in the module is never more than the checker counted
//! toward their bound, on every program under `tests/run` and `examples`;
//! the bound keeps a function with a thousand trees a valid module; a
//! `match` the checker drops leaves no tree to look for; and a generic
//! function checked and rolled back leaves no width behind for a later
//! type. On the same programs, no `match` is counted as costing more arm
//! by arm, which the bound of its tree is set from, than lowering it so
//! emits.

use std::path::{Path, PathBuf};

use typhoon_codegen_wasm::TreeLocals;
use typhoon_diag::{Diagnostics, SourceMap, render_all};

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

/// Whether `path` loads and checks, every `match` of it counted as costing
/// no more arm by arm than lowering it so emits: the `match`es, or what
/// went wrong.
fn arm_by_arm_counted(path: &Path) -> Result<Vec<typhoon_sema::ArmByArm>, String> {
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let loaded = typhoon_loader::load(&typhoon_loader::FsProvider, path, &mut sources, &mut diags);
    let modules = loaded.map_err(|err| format!("does not load: {err}"))?;
    if diags.has_errors() {
        return Err(render_all(&diags, &sources, false));
    }
    let (program, lowered) =
        typhoon_sema::arm_by_arm(|| typhoon_sema::check_program(&modules, &mut diags));
    if program.is_none() || diags.has_errors() {
        return Err(render_all(&diags, &sources, false));
    }
    lowered.map_err(|over| format!("counted as costing more arm by arm than it emits: {over:?}"))
}

#[test]
fn no_match_of_the_golden_programs_costs_more_arm_by_arm_than_it_emits() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut matches = 0;
    let (mut counted, mut emitted) = (0, 0);
    let mut wrong = Vec::new();
    for path in [root.join("tests/run"), root.join("examples")]
        .iter()
        .flat_map(|dir| programs(dir))
    {
        // Every one of them checks: one that does not is reported.
        match arm_by_arm_counted(&path) {
            Ok(lowered) => {
                matches += lowered.len();
                counted += lowered.iter().map(|m| m.counted).sum::<usize>();
                emitted += lowered.iter().map(|m| m.emitted).sum::<usize>();
            }
            Err(err) => wrong.push(format!("{}: {err}", path.display())),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    eprintln!("{matches} matches: {counted} counted, {emitted} emitted");
    // 79 when this was written: every program is checked, and this keeps
    // the check from passing by finding none.
    assert!(matches >= 70, "only {matches} matches");
}

#[test]
fn a_thousand_trees_in_one_function_stay_a_valid_module() {
    // Each `match` takes 54 wasm locals as a tree (four `int` columns of
    // `0 | 1` and a `str`): 1,024 of them would take 55,296, past the
    // 50,000 a wasm function may declare. Each costs 90 nodes past its arms,
    // so past the first 45, which take 4,050 of the 4,096 the trees of a
    // function may cost past their arms, they are lowered arm by arm.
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

/// `main`, which makes a tuple of 256 `int`s and reads it in `matches`
/// `match`es; before it, with `seed`, a generic function with a bound whose
/// `match` reads its parameter.
fn wide_after_seed(seed: bool, matches: usize) -> String {
    let seed = if seed {
        "fn seed<T: Eq>(v: T) {\n    match (v, 0) {\n        (x, _) => {}\n    }\n}\n\n"
    } else {
        ""
    };
    let ints = (0..256)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let one = "    match (w, 0) {\n        (x, _) => {}\n    }\n";
    format!(
        "{seed}fn main() {{\n    let w = ({ints})\n{}}}\n",
        one.repeat(matches)
    )
}

/// The locals counted for the trees of `main` in `src`, and those they took.
fn main_trees(src: &str) -> Option<(usize, usize)> {
    let trees: Vec<TreeLocals> = typhoon_codegen_wasm::tree_locals_of("seed.ty", src)
        .unwrap_or_else(|diagnostics| panic!("{}", diagnostics.join("\n")));
    trees
        .iter()
        .find(|t| t.function == "main")
        .map(|t| (t.counted, t.taken))
}

#[test]
fn a_generic_checked_and_rolled_back_leaves_no_width_behind() {
    // `seed` is checked with a stand-in for `T`, whose types are then rolled
    // back, so a later type can take the stand-in's place in the table. The
    // width `seed`'s tree measured for the stand-in is not that of the 256
    // `int`s `main` reads: `main`'s tree counts the same with `seed` as
    // without it, and as many locals as it takes.
    let with = main_trees(&wide_after_seed(true, 1));
    assert_eq!(with, main_trees(&wide_after_seed(false, 1)));
    assert_eq!(with, Some((256, 256)));
}

#[test]
fn seventy_two_wide_trees_after_a_generic_stay_a_valid_module() {
    // 72 trees of 256 locals would take 18,432, and with `w`, the subjects
    // and the bindings 55,624, past the 50,000 a wasm function may declare.
    // Counted right, the first 32 are trees and the rest are lowered arm by
    // arm, 45,384 in all.
    let src = wide_after_seed(true, 72);
    if let Err(diagnostics) = typhoon_codegen_wasm::compile_to_wasm("seed.ty", &src) {
        panic!("{}", diagnostics.join("\n"));
    }
    assert_eq!(main_trees(&src), Some((32 * 256, 32 * 256)));
}
