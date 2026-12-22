//! In-crate tests for compile-time reflection (RFC-0016):
//!
//! * mechanical 100% `is_std` deferred branch-coverage gate (§4.11 #4),
//!   including `const for` / `const build` bodies and corpus-driven `std` checks;
//! * `is_std` `@compile_error` primary-label promotion without compiler-bug note (§4.9 #3);
//! * three-scope definition-time deferral, nested static pre-checks, and `must_use` recheck (§4.11);
//! * per-instance, depth, and monotonic program-wide expansion budgets (§4.12 #2, §4.14 #19);
//! * `qualify.rs` `ast.Type` coexistence with descriptor `f.Type` (§4.2 #2);
//! * V1 visibility rejection for off-stack private structs (§4.10, §4.14 #18);
//! * AST impossible optionals, instance-independent subsumption, and binder precedence over `const`.

use typhoon_diag::{Diagnostics, SourceMap, Span, render_all};
use typhoon_loader::{MemoryProvider, load_with_std_sources};
use typhoon_std_sources::{STD_BUG_NOTE, STD_SOURCE_MODULES, StdSourceModule, StdSources, Targets};

use crate::check::Checker;
use crate::check_program_with_reflect_coverage;
use crate::generics::Frame;
use crate::modules::{ImportMode, ModuleId, Modules, Qualify};
use crate::reflect::StdReflectCoverage;

fn check_with_std(
    files: &[(&str, &'static str)],
    std_sources: StdSources,
) -> (Result<crate::hir::Program, String>, StdReflectCoverage) {
    let provider = MemoryProvider::with(files.iter().copied());
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load_with_std_sources(
        &provider,
        "main.ty".as_ref(),
        std_sources,
        &mut sources,
        &mut diags,
    )
    .expect("entry file loads");
    assert!(
        !diags.has_errors(),
        "loader/parser errors:\n{}",
        render_all(&diags, &sources, false)
    );
    let (program, coverage) =
        check_program_with_reflect_coverage(&modules, std_sources, &mut diags);
    let result = program.ok_or_else(|| render_all(&diags, &sources, false));
    (result, coverage)
}

/// Instantiation corpus covering reflection in shipped `STD_SOURCE_MODULES`.
///
/// Currently shipped `STD_SOURCE_MODULES` do not yet use compile-time
/// reflection, so `deferred` is empty; once follow-up library PRs (such as
/// generic `std.json.encode`/`decode`) introduce reflection, concrete
/// instantiations exercising every branch must be added here.
const STD_REFLECTION_CORPUS: &[&str] = &["fn main() {}\n"];

#[test]
fn shipped_std_source_modules_have_no_uncovered_deferred_reflection_arms() {
    let mut header = String::new();
    for m in STD_SOURCE_MODULES {
        header.push_str(&format!("import {};\n", m.path));
    }
    let mut combined = StdReflectCoverage::default();
    for body in STD_REFLECTION_CORPUS {
        let src: &'static str = Box::leak(format!("{header}{body}").into_boxed_str());
        let (res, cov) = check_with_std(&[("main.ty", src)], StdSources::production());
        res.expect("shipped std corpus program must check cleanly");
        combined.deferred.extend(cov.deferred);
        combined.entered.extend(cov.entered);
    }
    assert!(
        combined.uncovered().is_empty(),
        "uncovered deferred reflection arms in shipped STD_SOURCE_MODULES: {:?}",
        combined.uncovered()
    );
}

const SYNTHETIC_STD_REFLECT: &str = r#"
pub fn describe<T>(x: T) -> str {
    let mut out = "";
    const match T {
        int => { return f"int({x})"; }
        str => { out = f"str({x})"; }
        U | None => {
            if x is None {
                return "none";
            } else {
                return describe<U>(x);
            }
        }
        dict<K, V> => {
            const if K == str {
                return "dict-str";
            } else {
                @compile_error("dict key must be `str`, got `" + @type_name(K) + "`");
            }
        }
        struct => {
            let mut s = @type_name(T) + "{";
            const for f in @fields(T) {
                s += f.name + "=" + describe<f.Type>(@field(x, f)) + ";";
            }
            return s + "}";
        }
        _ => {
            @compile_error("unsupported type `" + @type_name(T) + "`");
        }
    }
    let n = const match T {
        str => { 1 }
        _ => { 0 }
    };
    let _ = n + 1;
    out
}
"#;

const SYNTHETIC_STD_MODULES: &[StdSourceModule] = &[StdSourceModule {
    path: "std.synreflect",
    display_name: "<std>/synreflect.ty",
    source: SYNTHETIC_STD_REFLECT,
    targets: Targets::Both,
}];

#[test]
fn std_reflection_coverage_gate_detects_partial_coverage() {
    let std_sources = StdSources(SYNTHETIC_STD_MODULES);
    let partial_main = r#"
import std.synreflect;
fn main() {
    let opt: int | None = 5;
    print(synreflect.describe(1), synreflect.describe("hi"), synreflect.describe(opt));
}
"#;
    let (res, partial_cov) = check_with_std(&[("main.ty", partial_main)], std_sources);
    res.expect("partial instantiation checks");
    assert!(
        !partial_cov.deferred.is_empty(),
        "expected deferred std reflection branches to be tracked"
    );
    assert!(
        !partial_cov.uncovered().is_empty(),
        "expected partial instantiation to leave uncovered std reflection branches"
    );
}

#[test]
fn std_reflection_compile_error_promotes_user_label_without_bug_note() {
    let std_sources = StdSources(SYNTHETIC_STD_MODULES);
    let bad_dict_main = r#"
import std.synreflect;
fn main() {
    let d: dict<int, str> = {1: "a"};
    print(synreflect.describe(d));
}
"#;
    let (bad_dict_res, _) = check_with_std(&[("main.ty", bad_dict_main)], std_sources);
    let err = bad_dict_res.expect_err("non-str dict key must fail via @compile_error");
    assert!(err.contains("dict key must be `str`, got `int`"), "{err}");
    assert!(
        !err.contains(STD_BUG_NOTE),
        "must omit compiler-bug note:\n{err}"
    );

    let bad_type_main = r#"
import std.synreflect;
fn main() {
    let s: set<int> = {1};
    print(synreflect.describe(s));
}
"#;
    let (bad_type_res, _) = check_with_std(&[("main.ty", bad_type_main)], std_sources);
    let err = bad_type_res.expect_err("unsupported type must fail via @compile_error");
    assert!(err.contains("unsupported type `set<int>`"), "{err}");
    assert!(
        err.contains("main.ty:"),
        "primary label should point to main.ty:\n{err}"
    );
    assert!(
        !err.contains(STD_BUG_NOTE),
        "must omit compiler-bug note:\n{err}"
    );
}

const REACHABLE_STD_REFLECT: &str = r#"
pub fn kind_of<T>(x: T) -> str {
    const match T {
        int => { return "int"; }
        str => { return "str"; }
        dict<K, V> => {
            const if K == str {
                return "dict-str";
            } else {
                @compile_error("bad dict key `" + @type_name(K) + "`");
            }
        }
        struct => {
            let mut out = "";
            const for f in @fields(T) {
                const if f.has_default {
                    out += f.name + "=def;";
                } else {
                    out += f.name + "=req;";
                }
            }
            return out;
        }
        _ => {
            @compile_error("unsupported `" + @type_name(T) + "`");
        }
    }
}
"#;

const REACHABLE_STD_MODULES: &[StdSourceModule] = &[StdSourceModule {
    path: "std.reachref",
    display_name: "<std>/reachref.ty",
    source: REACHABLE_STD_REFLECT,
    targets: Targets::Both,
}];

#[test]
fn std_reflection_gate_reaches_100_percent_coverage() {
    let std_sources = StdSources(REACHABLE_STD_MODULES);
    let main_ok = r#"
import std.reachref;
struct S { a: int, b: int = 1 }
fn main() {
    let d: dict<str, int> = {"a": 1};
    print(reachref.kind_of(1), reachref.kind_of("x"), reachref.kind_of(d), reachref.kind_of(S(a=2)));
}
"#;
    let main_bad_dict = r#"
import std.reachref;
fn main() {
    let d: dict<int, int> = {1: 2};
    print(reachref.kind_of(d));
}
"#;
    let main_bad_ty = r#"
import std.reachref;
fn main() {
    print(reachref.kind_of(1.5));
}
"#;
    let (r1, mut cov) = check_with_std(&[("main.ty", main_ok)], std_sources);
    r1.expect("valid cases pass");
    let (r2, cov2) = check_with_std(&[("main.ty", main_bad_dict)], std_sources);
    assert!(r2.is_err());
    let (r3, cov3) = check_with_std(&[("main.ty", main_bad_ty)], std_sources);
    assert!(r3.is_err());

    cov.entered.extend(cov2.entered);
    cov.entered.extend(cov3.entered);
    assert!(!cov.deferred.is_empty());
    assert!(
        cov.uncovered().is_empty(),
        "expected 100% std deferred reflection branch coverage, uncovered: {:?}",
        cov.uncovered()
    );
}

const ZERO_ITER_STD_REFLECT: &str = r#"
pub fn count_fields<T>(x: T) -> int {
    let mut n = 0;
    const for f in @fields(T) {
        let _ = @field(x, f);
        n += 1;
    }
    n
}

pub fn build_defaults<T>() -> T {
    const build T for f {
        f.default
    }
}
"#;

const ZERO_ITER_STD_MODULES: &[StdSourceModule] = &[StdSourceModule {
    path: "std.zeroiter",
    display_name: "<std>/zeroiter.ty",
    source: ZERO_ITER_STD_REFLECT,
    targets: Targets::Both,
}];

#[test]
fn std_reflection_gate_tracks_zero_iteration_const_for_and_const_build() {
    let std_sources = StdSources(ZERO_ITER_STD_MODULES);
    let empty_only = r#"
import std.zeroiter;
struct Empty {}
fn main() {
    let e = zeroiter.build_defaults<Empty>();
    print(zeroiter.count_fields(e));
}
"#;
    let (r1, empty_cov) = check_with_std(&[("main.ty", empty_only)], std_sources);
    r1.expect("empty struct instantiations check");
    assert_eq!(
        empty_cov.uncovered().len(),
        2,
        "0-iteration const for and const build must remain uncovered: {empty_cov:?}"
    );

    let with_fields = r#"
import std.zeroiter;
struct One { a: int = 1 }
fn main() {
    let o = zeroiter.build_defaults<One>();
    print(zeroiter.count_fields(o));
}
"#;
    let (r2, full_cov) = check_with_std(&[("main.ty", with_fields)], std_sources);
    r2.expect("non-empty struct instantiations check");
    assert!(
        full_cov.uncovered().is_empty(),
        "non-empty instantiations must cover const for and const build: {:?}",
        full_cov.uncovered()
    );
}

const MUST_USE_STD_REFLECT: &str = r#"
fn fallible() -> Result<int, str> {
    Ok(1)
}

pub fn run<T>(x: T) {
    const match T {
        int => {
            fallible();
        }
        _ => {}
    }
}
"#;

const MUST_USE_STD_MODULES: &[StdSourceModule] = &[StdSourceModule {
    path: "std.mustuse_ref",
    display_name: "<std>/mustuse_ref.ty",
    source: MUST_USE_STD_REFLECT,
    targets: Targets::Both,
}];

#[test]
fn deferred_std_must_use_is_enforced_at_instantiation() {
    let std_sources = StdSources(MUST_USE_STD_MODULES);
    let main_src = r#"
import std.mustuse_ref;
fn main() {
    mustuse_ref.run(1);
    mustuse_ref.run(2);
}
"#;
    let (res, _) = check_with_std(&[("main.ty", main_src)], std_sources);
    let err = res.expect_err("unused Result inside deferred std arm must fail");
    assert!(err.contains("unused `Result` value"), "{err}");
    assert_eq!(err.matches("unused `Result` value").count(), 1, "{err}");
}

#[test]
fn deferred_nested_reflection_invariants_are_checked_at_definition() {
    let src = r#"
struct Pair { a: int }

fn uninstantiated_bounded<T: Eq>(x: T) {
    const match T {
        list<E> => {
            const match E {
                struct => {}
                Pair => {}
                None | None => {}
                dict<K, K> => {}
                _ => {}
            }
            let _: int = const if True { 1 };
            const for f in @fields(Pair) {
                const for f in @fields(Pair) {
                    let _ = f.index;
                }
            }
        }
        _ => {}
    }
}

fn main() {}
"#;
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let err = res.expect_err("nested static invariants must fail at definition time");
    assert!(err.contains("unreachable `const match` arm"), "{err}");
    assert!(err.contains("invalid optional type pattern"), "{err}");
    assert!(
        err.contains("duplicate type binding `K` in pattern"),
        "{err}"
    );
    assert!(
        err.contains("a `const if` used as a value must have an `else` branch"),
        "{err}"
    );
    assert!(
        err.contains("compile-time descriptor `f` shadows an existing `f` in scope"),
        "{err}"
    );
}

#[test]
fn nested_optional_type_patterns_are_rejected_as_invalid_optional() {
    let src = r#"
struct WithOpt {
    opt: int | None
}

fn check_opts<T>() {
    const match T {
        None | None => {}
        list<int | None | None> => {}
        dict<str, None | None> => {}
        _ => {}
    }
    const for f in @fields(WithOpt) {
        const match int {
            f.Type | None => {}
            _ => {}
        }
    }
}

fn main() {
    check_opts<int>();
}
"#;
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let err = res.expect_err("nested optional patterns must be rejected");
    assert_eq!(
        err.matches("invalid optional type pattern").count(),
        4,
        "{err}"
    );
}

#[test]
fn subsumption_with_type_param_patterns_is_instance_independent() {
    let ok_src = r#"
struct Point { x: int }

fn dispatch_two<T, U>(x: U) -> int {
    const match U {
        struct => { 1 }
        T => { 2 }
        _ => { 3 }
    }
}

fn same_inst<T, U>(x: T) -> int {
    const match T {
        T => { 1 }
        U => { 2 }
        _ => { 3 }
    }
}

fn main() {
    let _ = dispatch_two<Point, int>(1);
    let _ = dispatch_two<Point, Point>(Point(x=1));
    let _ = same_inst<int, int>(1);
}
"#;
    let (res, _) = check_with_std(&[("main.ty", ok_src)], StdSources::production());
    res.expect("type-parameter patterns must not falsely report subsumption per instance");

    let dup_src = r#"
fn dup_param<T>() -> int {
    const match T {
        T => { 1 }
        T => { 2 }
        _ => { 3 }
    }
}
fn main() { let _ = dup_param<int>(); }
"#;
    let (res, _) = check_with_std(&[("main.ty", dup_src)], StdSources::production());
    let err = res.expect_err("identical type-parameter pattern must still be subsumed");
    assert!(err.contains("unreachable `const match` arm"), "{err}");
}

#[test]
fn const_eval_type_binder_takes_precedence_over_module_const() {
    let src = r#"
const K: int = 1;

fn check<T>(x: T) -> int {
    const match T {
        dict<K, V> => {
            const if K == str {
                10
            } else {
                20
            }
        }
        _ => { 0 }
    }
}

fn main() {
    let d: dict<str, int> = {"a": 1};
    print(check(d) + K);
}
"#;
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    res.expect("type pattern binder `K` must take precedence over module const `K`");
}

#[test]
fn qualify_keeps_module_qualified_type_distinct_from_descriptor_type() {
    let main_src = r#"
import ast_mod;

struct Wrapper {
    t: ast_mod.Type
}

fn inspect<T>(w: T) -> str {
    let mut out = "";
    const for f in @fields(T) {
        let _: f.Type = @field(w, f);
        out += @type_name(f.Type);
    }
    out
}

fn main() {
    let x: ast_mod.Type = ast_mod.Type(tag=7);
    let w = Wrapper(t=x);
    print(inspect(w));
}
"#;
    let ast_mod_src = "pub struct Type { tag: int }\n";
    let (res, _) = check_with_std(
        &[("main.ty", main_src), ("ast_mod.ty", ast_mod_src)],
        StdSources::production(),
    );
    res.expect("ast_mod.Type and f.Type must coexist cleanly");
}

#[test]
fn private_struct_reflection_visibility_rejects_off_stack_module() {
    let provider = MemoryProvider::with([
        (
            "main.ty",
            "import secret;\nfn main() { let _ = secret.id(); }\n",
        ),
        (
            "secret.ty",
            "struct Hidden { x: int }\npub fn id() -> int { 1 }\n",
        ),
    ]);
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load_with_std_sources(
        &provider,
        "main.ty".as_ref(),
        StdSources::production(),
        &mut sources,
        &mut diags,
    )
    .expect("loads");
    let mut checker = Checker::new(&mut diags, StdSources::production());
    checker.modules = Modules::new(&modules);
    checker.bind_imports(&modules, ImportMode::Program);
    let mut all = Vec::new();
    for (i, parsed) in modules.iter().enumerate() {
        let mut tree = parsed.module.clone();
        Qualify::new(&mut checker, ModuleId(i as u32)).module(&mut tree);
        all.extend(tree.items);
    }
    let flat = typhoon_ast::Module {
        imports: Vec::new(),
        items: all,
        span: Span::new(modules[1].file, 0, 0),
    };
    let defs = checker.lower_types(&flat);
    let _ = checker.collect_items(&flat, &defs);
    let hidden_id = checker.classes["secret.Hidden"].id;
    let main_span = Span::new(modules[1].file, 0, 1);
    let secret_span = Span::new(modules[0].file, 0, 1);

    // When `secret` is on `generics.stack`, reflection is permitted.
    checker.generics.stack.push(Frame {
        what: "helper<Hidden>".to_string(),
        at: secret_span,
    });
    checker.check_reflect_struct_visibility(hidden_id, main_span);
    assert!(
        !checker.diags.has_errors(),
        "on-stack caller must be allowed"
    );
    checker.generics.stack.pop();

    // When `secret` is NOT on `generics.stack`, reflection fails with §4.14 #18.
    checker.check_reflect_struct_visibility(hidden_id, main_span);
    let rendered = render_all(&diags, &sources, false);
    assert!(
        rendered.contains("cannot reflect on private struct `secret.Hidden` from module `secret`"),
        "{rendered}"
    );
}

#[test]
fn per_instance_step_budget_stops_cleanly() {
    let mut fields = String::new();
    for i in 0..65 {
        fields.push_str(&format!("    f{i}: int\n"));
    }
    let src = format!(
        "struct Big {{\n{fields}}}\n\
         fn blowup<T>(x: T) -> int {{\n\
             let mut n = 0;\n\
             const for a in @fields(T) {{\n\
                 const for b in @fields(T) {{\n\
                     n += @field(x, a) + @field(x, b);\n\
                 }}\n\
             }}\n\
             n\n\
         }}\n\
         fn main() {{\n\
             let b = const build Big for f {{ 1 }};\n\
             print(blowup(b));\n\
         }}\n"
    );
    let src: &'static str = Box::leak(src.into_boxed_str());
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let err = res.expect_err("65*65 > 4096 must exceed per-instance step budget");
    assert!(err.contains("4096-step expansion budget"), "{err}");
}

#[test]
fn nesting_depth_budget_stops_cleanly() {
    let mut body = String::from("let x = 1;\n");
    for _ in 0..17 {
        body = format!("const if True {{\n{body}}}\n");
    }
    let src = format!("fn main() {{\n{body}}}\n");
    let src: &'static str = Box::leak(src.into_boxed_str());
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let err = res.expect_err("depth 17 must exceed MAX_CONST_DEPTH=16");
    assert!(err.contains("maximum nesting depth of 16"), "{err}");
}

#[test]
fn program_wide_step_budget_stops_cleanly() {
    let mut fields = String::new();
    for i in 0..60 {
        fields.push_str(&format!("    f{i}: int\n"));
    }
    let mut tags = String::new();
    let mut calls = String::new();
    for i in 0..75 {
        tags.push_str(&format!("struct T{i} {{ x: int }}\n"));
        calls.push_str(&format!("    n += heavy<T{i}>(b);\n"));
    }
    let src = format!(
        "struct Big {{\n{fields}}}\n\
         {tags}\n\
         fn heavy<Tag>(x: Big) -> int {{\n\
             let mut n = 0;\n\
             const for a in @fields(Big) {{\n\
                 const for b in @fields(Big) {{\n\
                     n += @field(x, a) + @field(x, b);\n\
                 }}\n\
             }}\n\
             n\n\
         }}\n\
         fn main() {{\n\
             let b = const build Big for f {{ 0 }};\n\
             let mut n = 0;\n\
         {calls}\
             print(n);\n\
         }}\n"
    );
    let src: &'static str = Box::leak(src.into_boxed_str());
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let err = res.expect_err("75 * 3600 > 262144 must exceed program-wide budget");
    assert!(err.contains("262144-step expansion budget"), "{err}");
}

#[test]
fn program_wide_step_budget_persists_across_definition_rollbacks() {
    let mut fields = String::new();
    for i in 0..60 {
        fields.push_str(&format!("    f{i}: int\n"));
    }
    let mut tags = String::new();
    let mut fan_body = String::new();
    for i in 0..20 {
        tags.push_str(&format!("struct K{i} {{ x: int }}\n"));
        fan_body.push_str(&format!("    n += heavy<K{i}>(b);\n"));
    }
    // Each bounded generic definition check drains 20 * 3,660 = 73,200 steps.
    // 5 bounded templates total > 360,000 steps even though `main` is empty.
    let mut bounded = String::new();
    for i in 0..5 {
        bounded.push_str(&format!(
            "fn g{i}<T: Eq>(x: T, b: Big) -> int {{ let _ = x; fan<int>(b) }}\n"
        ));
    }
    let src = format!(
        "struct Big {{\n{fields}}}\n\
         {tags}\n\
         fn heavy<Tag>(x: Big) -> int {{\n\
             let mut n = 0;\n\
             const for a in @fields(Big) {{\n\
                 const for b in @fields(Big) {{\n\
                     n += @field(x, a) + @field(x, b);\n\
                 }}\n\
             }}\n\
             n\n\
         }}\n\
         fn fan<X>(b: Big) -> int {{\n\
             let mut n = 0;\n\
         {fan_body}\
             n\n\
         }}\n\
         {bounded}\n\
         fn main() {{}}\n"
    );
    let src: &'static str = Box::leak(src.into_boxed_str());
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let err = res.expect_err("definition-time rollbacks must not reset program step budget");
    assert!(err.contains("262144-step expansion budget"), "{err}");
}

#[test]
fn program_wide_step_budget_reports_in_main_after_must_use_pass_exhaustion() {
    let mut fields = String::new();
    for i in 0..63 {
        fields.push_str(&format!("    f{i}: int\n"));
    }
    // 66 uncalled unbounded templates run in `must_use_pass` (63 * 64 = 4,032 steps each,
    // total 266,112 > 262,144). Diagnostics during `must_use_pass` are discarded, so
    // `program_limit_reported` must stay false and fire when `main` hits reflection.
    let mut templates = String::new();
    for i in 0..66 {
        templates.push_str(&format!(
            "fn t{i}<T>(x: T) {{\n\
                 let _ = x;\n\
                 const for a in @fields(Big) {{\n\
                     const for b in @fields(Big) {{}}\n\
                 }}\n\
             }}\n"
        ));
    }
    let src = format!(
        "struct Big {{\n{fields}}}\n\
         {templates}\n\
         fn main() {{\n\
             let mut n = 0;\n\
             const for f in @fields(Big) {{\n\
                 n += f.index;\n\
             }}\n\
             print(n);\n\
         }}\n"
    );
    let src: &'static str = Box::leak(src.into_boxed_str());
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let err = res.expect_err("main must report 262144-step budget after must_use_pass exhaustion");
    assert!(err.contains("262144-step expansion budget"), "{err}");
}

#[test]
fn nested_const_build_does_not_clobber_outer_diverging_build_type() {
    let src = r#"
struct Inner {
    v: int
}

struct Outer {
    a: int
    n: int
}

fn check(flag: bool) -> int {
    if flag {
        let o = const build Outer for f {
            const if f.index == 0 {
                return 7;
            } else {
                let inner = const build Inner for g {
                    g.index + 1
                };
                inner.v
            }
        };
        return o.n;
    }
    0
}

fn main() {
    print(check(True));
}
"#;
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    res.expect("outer diverging const build must retain Outer type across nested Inner build");
}

const UNION_ENUM_STD_REFLECT: &str = r#"
pub fn describe<T>(x: T) -> str {
    const match T {
        int => { return f"int({x})"; }
        str => { return f"str({x})"; }
        union => {
            let tag = @union_tag(x);
            let detail = const match x as v(payload) {
                const if v.is_unit {
                    f"{v.name}@{tag}"
                } else const if v.is_tuple {
                    let mut s = f"{v.name}(";
                    const for f in @variant_fields(v) {
                        const if f.index > 0 {
                            s += ",";
                        }
                        s += describe<f.Type>(@field(payload, f));
                    }
                    s + ")"
                } else {
                    let mut s = f"{v.name}{{";
                    const for f in @variant_fields(v) {
                        const if f.index > 0 {
                            s += ",";
                        }
                        s += f"{f.name}=" + describe<f.Type>(@field(payload, f));
                    }
                    s + "}"
                }
            };
            return detail;
        }
        enum => {
            let mut out = "";
            const for m in @members(T) {
                if x.ordinal == m.ordinal {
                    const if m.ordinal == 0 {
                        out = f"{m.name}:first:{m.has_value}";
                    } else {
                        out = f"{m.name}#{m.ordinal}:{m.has_value}";
                    }
                }
            }
            return out;
        }
        _ => {
            @compile_error("unsupported `" + @type_name(T) + "`");
        }
    }
}

pub fn make_first<T>() -> T {
    const match T {
        union => {
            const for v in @variants(T) {
                const if v.tag == 0 {
                    const if v.is_unit {
                        let built: T = const build v {};
                        return built;
                    } else {
                        let built: T = const build v for f {
                            make_first<f.Type>()
                        };
                        return built;
                    }
                }
            }
            panic("unreachable");
        }
        enum => {
            const for m in @members(T) {
                const if m.ordinal == 0 {
                    let built: T = const build m {};
                    return built;
                }
            }
            panic("unreachable");
        }
        int => { return 0; }
        str => { return ""; }
        _ => {
            @compile_error("cannot construct `" + @type_name(T) + "`");
        }
    }
}
"#;

const UNION_ENUM_STD_MODULES: &[StdSourceModule] = &[StdSourceModule {
    path: "std.ue_reflect",
    display_name: "<std>/ue_reflect.ty",
    source: UNION_ENUM_STD_REFLECT,
    targets: Targets::Both,
}];

#[test]
fn std_reflection_gate_covers_union_and_pure_enum_arms() {
    let std_sources = StdSources(UNION_ENUM_STD_MODULES);
    let partial_main = r#"
import std.ue_reflect;
union OnlyUnit { A, B }
fn main() {
    let u = ue_reflect.make_first<OnlyUnit>();
    print(ue_reflect.describe(u));
}
"#;
    let (res, partial_cov) = check_with_std(&[("main.ty", partial_main)], std_sources);
    res.expect("partial union instantiation checks");
    assert!(
        !partial_cov.uncovered().is_empty(),
        "unit-only union must leave tuple, named, enum, and build-payload arms uncovered"
    );

    let full_main = r#"
import std.ue_reflect;
union Mixed {
    Empty
    Pair(int, str)
    Rec(a: int, b: str)
}
union FirstPayload {
    Wrap(int)
}
enum Color {
    Red
    Blue
}
fn main() {
    let _ = ue_reflect.make_first<Mixed>();
    let _ = ue_reflect.make_first<FirstPayload>();
    let c = ue_reflect.make_first<Color>();
    print(
        ue_reflect.describe(Mixed.Empty),
        ue_reflect.describe(Mixed.Pair(1, "x")),
        ue_reflect.describe(Mixed.Rec(a=2, b="y")),
        ue_reflect.describe(c),
        ue_reflect.make_first<str>(),
    );
}
"#;
    let bad_describe = r#"
import std.ue_reflect;
fn main() {
    print(ue_reflect.describe(1.5));
}
"#;
    let bad_make = r#"
import std.ue_reflect;
fn main() {
    let _ = ue_reflect.make_first<float>();
}
"#;
    let (r1, mut cov) = check_with_std(&[("main.ty", full_main)], std_sources);
    r1.expect("full union+enum instantiation must pass");
    let (r2, cov2) = check_with_std(&[("main.ty", bad_describe)], std_sources);
    assert!(r2.is_err());
    let (r3, cov3) = check_with_std(&[("main.ty", bad_make)], std_sources);
    assert!(r3.is_err());
    cov.entered.extend(cov2.entered);
    cov.entered.extend(cov3.entered);
    assert!(!cov.deferred.is_empty());
    assert!(
        cov.uncovered().is_empty(),
        "expected 100% std deferred union+enum reflection coverage, uncovered: {:?}",
        cov.uncovered()
    );
}

#[test]
fn private_union_and_enum_reflection_visibility_rejects_off_stack_module() {
    let provider = MemoryProvider::with([
        (
            "main.ty",
            "import secret;\nfn main() { let _ = secret.id(); }\n",
        ),
        (
            "secret.ty",
            "union SecretU { A, B(int) }\nenum SecretE { X, Y }\npub fn id() -> int { 1 }\n",
        ),
    ]);
    let mut sources = SourceMap::new();
    let mut diags = Diagnostics::new();
    let modules = load_with_std_sources(
        &provider,
        "main.ty".as_ref(),
        StdSources::production(),
        &mut sources,
        &mut diags,
    )
    .expect("loads");
    let mut checker = Checker::new(&mut diags, StdSources::production());
    checker.modules = Modules::new(&modules);
    checker.bind_imports(&modules, ImportMode::Program);
    let mut all = Vec::new();
    for (i, parsed) in modules.iter().enumerate() {
        let mut tree = parsed.module.clone();
        Qualify::new(&mut checker, ModuleId(i as u32)).module(&mut tree);
        all.extend(tree.items);
    }
    let flat = typhoon_ast::Module {
        imports: Vec::new(),
        items: all,
        span: Span::new(modules[1].file, 0, 0),
    };
    let defs = checker.lower_types(&flat);
    let _ = checker.collect_items(&flat, &defs);
    let secret_u = checker.enums.by_key["secret.SecretU"].id;
    let secret_e = checker.enums.by_key["secret.SecretE"].id;
    let main_span_u = Span::new(modules[1].file, 0, 1);
    let main_span_e = Span::new(modules[1].file, 2, 3);
    let secret_span = Span::new(modules[0].file, 0, 1);

    // On-stack caller is allowed for both private union and private pure enum.
    checker.generics.stack.push(Frame {
        what: "helper<Secret>".to_string(),
        at: secret_span,
    });
    checker.check_reflect_enum_visibility(secret_u, main_span_u);
    checker.check_reflect_enum_visibility(secret_e, main_span_e);
    assert!(
        !checker.diags.has_errors(),
        "on-stack caller must be allowed for private union and enum"
    );
    checker.generics.stack.pop();

    // Off-stack caller fails with §4.14 #18 for both private union and private enum.
    checker.check_reflect_enum_visibility(secret_u, main_span_u);
    checker.check_reflect_enum_visibility(secret_e, main_span_e);
    let rendered = render_all(&diags, &sources, false);
    assert!(
        rendered.contains("cannot reflect on private union `secret.SecretU` from module `secret`"),
        "{rendered}"
    );
    assert!(
        rendered.contains("cannot reflect on private enum `secret.SecretE` from module `secret`"),
        "{rendered}"
    );
}

#[test]
fn deferred_nested_union_enum_invariants_are_checked_at_definition() {
    let src = r#"
fn uninstantiated_bounded<T: Eq>(x: T) {
    const match T {
        union => {
            const match x as v(v) {
                let _ = v.name;
            }
            const match x as a(p) {
                let p = 1;
                let _ = p;
            }
            const for w in @variants(T) {
                const for w in @variant_fields(w) {
                    let _ = w.index;
                }
            }
        }
        enum => {
            const for m in @members(T) {
                let m = 1;
                let _ = m;
            }
        }
        _ => {}
    }
}

fn main() {}
"#;
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let err = res.expect_err("nested union/enum static invariants must fail at definition time");
    assert!(
        err.contains("compile-time descriptor `v` shadows an existing `v` in scope"),
        "{err}"
    );
    assert!(
        err.contains("local variable `p` cannot shadow compile-time descriptor `p`"),
        "{err}"
    );
    assert!(
        err.contains("compile-time descriptor `w` shadows an existing `w` in scope"),
        "{err}"
    );
    assert!(
        err.contains("local variable `m` cannot shadow compile-time descriptor `m`"),
        "{err}"
    );
}

#[test]
fn hundred_variant_union_reflection_checks_within_budget() {
    let mut variants = String::new();
    for i in 0..100 {
        if i % 3 == 0 {
            variants.push_str(&format!("    U{i}\n"));
        } else if i % 3 == 1 {
            variants.push_str(&format!("    T{i}(int)\n"));
        } else {
            variants.push_str(&format!("    N{i}(a: int, b: str)\n"));
        }
    }
    let src = format!(
        "union Big {{\n{variants}}}\n\
         fn tag_and_name<T>(x: T) -> str {{\n\
             const match x as v(p) {{\n\
                 const if v.is_unit {{\n\
                     v.name\n\
                 }} else {{\n\
                     let mut s = v.name;\n\
                     const for f in @variant_fields(v) {{\n\
                         let _ = @field(p, f);\n\
                         s += \":\";\n\
                     }}\n\
                     s\n\
                 }}\n\
             }}\n\
         }}\n\
         fn main() {{\n\
             print(tag_and_name(Big.U0), tag_and_name(Big.T1(7)), tag_and_name(Big.N2(a=1, b=\"ok\")));\n\
         }}\n"
    );
    let src: &'static str = Box::leak(src.into_boxed_str());
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    let program = res.expect("100-variant union reflection must check cleanly within budget");
    let dispatch_fn = program
        .functions
        .iter()
        .find(|f| f.name.contains("tag_and_name"))
        .expect("monomorphized tag_and_name present");
    assert!(
        dispatch_fn.locals.len() < 300,
        "100-variant dispatch local count should stay bounded: {}",
        dispatch_fn.locals.len()
    );
}
