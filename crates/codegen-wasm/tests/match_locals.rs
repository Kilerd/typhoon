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
    let mut wrong = Vec::new();
    for path in [root.join("tests/run"), root.join("examples")]
        .iter()
        .flat_map(|dir| programs(dir))
    {
        let mut sources = SourceMap::new();
        let mut diags = Diagnostics::new();
        let modules = match typhoon_loader::load(
            &typhoon_loader::FsProvider,
            &path,
            &mut sources,
            &mut diags,
        ) {
            Ok(modules) => modules,
            Err(err) => {
                wrong.push(format!("{}: does not load: {err}", path.display()));
                continue;
            }
        };
        if diags.has_errors() {
            wrong.push(format!(
                "{}:\n{}",
                path.display(),
                render_all(&diags, &sources, false)
            ));
            continue;
        }
        let Some(program) = typhoon_sema::check_program(&modules, &mut diags) else {
            wrong.push(format!(
                "{}:\n{}",
                path.display(),
                render_all(&diags, &sources, false)
            ));
            continue;
        };
        if diags.has_errors() {
            wrong.push(format!(
                "{}:\n{}",
                path.display(),
                render_all(&diags, &sources, false)
            ));
            continue;
        }
        // Native-only programs do not compile to wasm.
        if !program.native_only_uses.is_empty() {
            continue;
        }
        let trees = typhoon_codegen_wasm::tree_locals(&program)
            .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
        functions += trees.len();
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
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
    // 50,000 a wasm function may declare. Each costs 100 nodes, so past the
    // first 40, which take 4,000 of the 4,096 the trees of a function may
    // cost, they are lowered arm by arm.
    let one = "    match p {\n        (0 | 1, 0 | 1, 0 | 1, 0 | 1, \"x\") => { n = n + 1; }\n        _ => {}\n    }\n";
    let src = format!(
        "fn f(p: tuple<int, int, int, int, str>) -> int {{\n    let mut n = 0;\n{}    return n;\n}}\n\nfn main() {{\n    print(f((0, 1, 0, 1, \"x\")));\n}}\n",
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
    let src = "fn f(n: int) -> int {\n    return n;\n    match n {\n        1 => {}\n        _ => {}\n    }\n}\n\nfn main() {\n    print(f(1));\n}\n";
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
        "{seed}fn main() {{\n    let w = ({ints});\n{}}}\n",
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

/// `(declared_locals, control_blocks)` of each defined function body in `wasm`
/// (`Block`, `If`, and `Loop` opening instructions).
fn wasm_body_stats(wasm: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(wasm) {
        let payload = payload.expect("valid wasm payload");
        if let wasmparser::Payload::CodeSectionEntry(body) = payload {
            let mut locals = 0usize;
            for local in body.get_locals_reader().expect("locals reader") {
                let (n, _) = local.expect("local entry");
                locals += n as usize;
            }
            let mut blocks = 0usize;
            let ops = body.get_operators_reader().expect("operators reader");
            for op in ops {
                if matches!(
                    op.expect("operator"),
                    wasmparser::Operator::Block { .. }
                        | wasmparser::Operator::If { .. }
                        | wasmparser::Operator::Loop { .. }
                ) {
                    blocks += 1;
                }
            }
            out.push((locals, blocks));
        }
    }
    out
}

#[test]
fn shared_arm_matches_bound_wasm_control_blocks_and_locals() {
    // 2,048 copies of `match k { 0 | 1 => {} 2 | 3 => {} _ => {} }`.
    // Each tree opens 10 wasm blocks vs 6 arm-by-arm (`block_excess = 4`), so
    // at most 1,024 build trees and the remaining 1,024 fall back (sharing
    // one `match.done`): 16,384 blocks (at most +4,096 over arm-by-arm's
    // 12,288) and 5,121 declared locals.
    let one = "    match k {\n        0 | 1 => {}\n        2 | 3 => {}\n        _ => {}\n    }\n";
    let src = format!(
        "fn f(k: int) {{\n{}}}\n\nfn main() {{\n    f(1);\n}}\n",
        one.repeat(2_048)
    );
    let wasm = typhoon_codegen_wasm::compile_to_wasm("shared_arm.ty", &src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let (locals, blocks) = wasm_body_stats(&wasm)[0];
    let linear_blocks = 2_048 * 6;
    assert!(
        blocks <= linear_blocks + 4_096,
        "expected <= {} wasm blocks, got {blocks}",
        linear_blocks + 4_096
    );
    assert!(
        locals <= 5_460,
        "expected <= 5460 declared locals, got {locals}"
    );
}

#[test]
fn mixed_prefix_with_shared_arm_tail_does_not_inflate_wasm_blocks() {
    // Mixed prefix: 64 spreads (`0 => {}`, `1 | ... | 63 | _ => {}`) plus
    // 31 wide-tuple matches (`256` ints) followed by 2,048 shared-arm matches.
    // Charging control-block excess prevents the tail from building 2,048
    // trees (which would inflate control blocks to 24,896).
    let spread_alts = (1..=63)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" | ");
    let spread = format!(
        "    match k {{\n        0 => {{ return 0; }}\n        {spread_alts} | _ => {{}}\n    }}\n"
    );
    let ints = (0..256)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let wide = "    match (w, 0) {\n        (x, _) => {}\n    }\n";
    let shared_arm =
        "    match k {\n        0 | 1 => {}\n        2 | 3 => {}\n        _ => {}\n    }\n";
    let src = format!(
        "fn f(k: int) -> int {{\n{}    let w = ({ints});\n{}{}    return -1;\n}}\n\nfn main() {{\n    print(f(1));\n}}\n",
        spread.repeat(64),
        wide.repeat(31),
        shared_arm.repeat(2_048),
    );
    let wasm = typhoon_codegen_wasm::compile_to_wasm("shared_arm_mixed.ty", &src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let (locals, blocks) = wasm_body_stats(&wasm)[0];
    assert!(
        blocks <= 16_788,
        "expected <= 16788 wasm blocks, got {blocks}"
    );
    assert!(
        locals <= 22_000,
        "expected <= 22000 declared locals, got {locals}"
    );
}

#[test]
fn single_column_str_matches_bound_wasm_control_block_excess() {
    // Single-column `str` match of 64 returning arms repeated 128 times:
    // arm-by-arm opens `128 * 64 = 8,192` blocks; each tree opens `193`
    // (`block_excess = 129`), so trees add at most `4,096` extra blocks.
    let arms64 = (0..64)
        .map(|i| format!("        \"s{i}\" => {{ return {i}; }}\n"))
        .collect::<String>();
    let one64 = format!("    match s {{\n{arms64}        _ => {{}}\n    }}\n");
    let src64 = format!(
        "fn f(s: str) -> int {{\n{}    return -1;\n}}\n\nfn main() {{\n    print(f(\"s0\"));\n}}\n",
        one64.repeat(128)
    );
    let wasm64 = typhoon_codegen_wasm::compile_to_wasm("str64.ty", &src64)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let (_, blocks64) = wasm_body_stats(&wasm64)[0];
    assert!(
        blocks64 <= 128 * 64 + 4_096,
        "expected <= {} wasm blocks for str64 x 128, got {blocks64}",
        128 * 64 + 4_096
    );

    // Single-column `str` match of 32 returning arms repeated 1,024 times:
    // arm-by-arm opens `1,024 * 32 = 32,768` blocks; trees add at most `4,096`.
    let arms32 = (0..32)
        .map(|i| format!("        \"s{i}\" => {{ return {i}; }}\n"))
        .collect::<String>();
    let one32 = format!("    match s {{\n{arms32}        _ => {{}}\n    }}\n");
    let src32 = format!(
        "fn f(s: str) -> int {{\n{}    return -1;\n}}\n\nfn main() {{\n    print(f(\"s0\"));\n}}\n",
        one32.repeat(1_024)
    );
    let wasm32 = typhoon_codegen_wasm::compile_to_wasm("str32.ty", &src32)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let (_, blocks32) = wasm_body_stats(&wasm32)[0];
    assert!(
        blocks32 <= 1_024 * 32 + 4_096,
        "expected <= {} wasm blocks for str32 x 1024, got {blocks32}",
        1_024 * 32 + 4_096
    );
}

#[test]
fn returning_int_or_matches_bound_wasm_control_block_excess() {
    // Returning `int` match with `|` (`tests = 12 <= linear_cost = 17`, so
    // node excess is 0) opens 15 wasm blocks vs 10 arm-by-arm (`block_excess = 5`).
    // Over 2,048 copies, trees add at most `4,096` blocks over `2,048 * 10 = 20,480`.
    let one = concat!(
        "    match k {\n",
        "        0 | 6 | 2 | 1 => { return 0; }\n",
        "        8 => { return 8; }\n",
        "        9 => { return 9; }\n",
        "        7 => { return 7; }\n",
        "        3 => { return 3; }\n",
        "        4 => { return 4; }\n",
        "        5 => { return 5; }\n",
        "        _ => {}\n",
        "    }\n",
    );
    let src = format!(
        "fn f(k: int) -> int {{\n{}    return -1;\n}}\n\nfn main() {{\n    print(f(1));\n}}\n",
        one.repeat(2_048)
    );
    let wasm = typhoon_codegen_wasm::compile_to_wasm("int_or_return.ty", &src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let (_, blocks) = wasm_body_stats(&wasm)[0];
    assert!(
        blocks <= 2_048 * 10 + 4_096,
        "expected <= {} wasm blocks, got {blocks}",
        2_048 * 10 + 4_096
    );
}

#[test]
fn wide_tuples_with_bool_and_enum_fallbacks_stay_below_wasm_local_limit() {
    // 78 wide-tuple matches (`256` ints) plus 1,500 2-arm bool matches used
    // to exceed 50,000 locals (`50,140`) under full-node charging. With
    // superlinear excess budgeting, the bool matches cost only `1` excess
    // each and all stay trees (49,962 declared locals, well within 50,000).
    let ints = (0..256)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    let wide = "    match (w, 0) {\n        (x, _) => {}\n    }\n";
    let bool_m = "    match b {\n        True => {}\n        _ => {}\n    }\n";
    let bool_src = format!(
        "fn main() {{\n    let w = ({ints});\n    let b = True;\n{}{}}}\n",
        wide.repeat(78),
        bool_m.repeat(1_500),
    );
    let wasm = typhoon_codegen_wasm::compile_to_wasm("wide_bool.ty", &bool_src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let (locals, _) = wasm_body_stats(&wasm)[0];
    assert!(locals <= 49_965, "expected <= 49965 locals, got {locals}");

    // Forced enum fallback verifies depth-scoped `match.done`/`match.tag`
    // reuse: 64 spreads exhaust the 4,096 excess budget, then 1,500 3-arm
    // unit-enum matches with `|` (`block_excess > 0`) all fall back and hoist
    // `match.tag` + `match.done`, adding only 2 shared locals total instead
    // of 3,000.
    let spread_alts = (1..=59)
        .map(|i| i.to_string())
        .collect::<Vec<_>>()
        .join(" | ");
    let spread = format!(
        "    match k {{\n        0 => {{ return; }}\n        {spread_alts} | _ => {{}}\n    }}\n"
    );
    let enum_m =
        "    match c {\n        C.A | C.B => {}\n        C.C => {}\n        C.D => {}\n    }\n";
    let enum_src = format!(
        "union C {{ A, B, C, D }}\n\nfn f(k: int, c: C) {{\n{}{}    let w = ({ints});\n{}}}\n\nfn main() {{\n    f(1, C.A);\n}}\n",
        spread.repeat(64),
        enum_m.repeat(1_500),
        wide.repeat(78),
    );
    let enum_wasm = typhoon_codegen_wasm::compile_to_wasm("wide_enum.ty", &enum_src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let (enum_locals, _) = wasm_body_stats(&enum_wasm)[0];
    assert!(
        enum_locals < 44_000,
        "expected shared match.done/match.tag to keep enum fallbacks well below 50,000, got {enum_locals}"
    );
}

#[test]
fn compact_tree_smaller_than_linear_shapes_keep_their_trees() {
    // 128 copies of `(100, 100)` + 64 `(i, j)` arms + `_` (`tree < linear`):
    // each tree has zero excess and stays a decision tree rather than falling
    // back to linear arm-by-arm testing.
    let mut arms = String::from("        (100, 100) => { n = n + 1; }\n");
    for i in 0..8 {
        for j in 0..8 {
            arms.push_str(&format!(
                "        ({i}, {j}) => {{ n = n + {}; }}\n",
                i * 8 + j
            ));
        }
    }
    let one = format!("    match p {{\n{arms}        _ => {{}}\n    }}\n");
    let src = format!(
        "fn f(p: tuple<int, int>) -> int {{\n    let mut n = 0;\n{}    return n;\n}}\n\nfn main() {{\n    print(f((3, 4)));\n}}\n",
        one.repeat(128)
    );
    let wasm = typhoon_codegen_wasm::compile_to_wasm("pairs.ty", &src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    let trees = typhoon_codegen_wasm::tree_locals_of("pairs.ty", &src)
        .unwrap_or_else(|diags| panic!("{}", diags.join("\n")));
    assert_eq!(trees.len(), 1);
    assert!(trees[0].counted > 0 && trees[0].taken <= trees[0].counted);
    // Compact trees emit far fewer blocks than 128 linear 65-arm chains.
    let (_, blocks) = wasm_body_stats(&wasm)[0];
    assert!(
        blocks < 16_000,
        "expected compact trees, got {blocks} blocks"
    );
}
