//! In-crate tests for tagged `union` and pure `enum` compile-time reflection
//! (RFC-0016 part 3, RFC-0018 §4.7):
//!
//! * mechanical 100% `is_std` deferred branch-coverage gate (including exact
//!   `const match x as v(payload)` body span registration);
//! * definition-time deferral across nested `drain_queues()` calls from bounded
//!   generics, trait default methods, and `is_std` wrapper functions;
//! * V1 off-stack private `union` and pure `enum` visibility rejection;
//! * nested static pre-checks inside deferred union/enum reflection;
//! * 100-variant union expansion budget and local count bounds.

use typhoon_diag::{Diagnostics, SourceMap, Span, render_all};
use typhoon_loader::{MemoryProvider, load_with_std_sources};
use typhoon_std_sources::{StdSourceModule, StdSources, Targets};

use super::check_with_std;
use crate::check::Checker;
use crate::generics::Frame;
use crate::modules::{ImportMode, ModuleId, Modules, Qualify};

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
                    const if m.has_value {
                        const if m.ValueType == int {
                            out = f"{m.name}={m.value}";
                        } else {
                            out = f"{m.name}:{m.value}";
                        }
                    } else {
                        out = f"{m.name}#{m.ordinal}";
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

const VARIANT_BODY_STD_SRC: &str = r#"
pub fn variant_name<T>(x: T) -> str {
    const match T {
        union => {
            const match x as v(p) {
                v.name
            }
        }
        _ => { "other" }
    }
}
"#;

const VARIANT_BODY_STD_MODULES: &[StdSourceModule] = &[StdSourceModule {
    path: "std.varbody",
    display_name: "<std>/varbody.ty",
    source: VARIANT_BODY_STD_SRC,
    targets: Targets::Both,
}];

const WRAPPER_STD_SRC: &str = r#"
fn encode_into<T>(x: T) -> str {
    const match T {
        int => { f"{x}" }
        union => {
            const match x as v(p) {
                v.name
            }
        }
        enum => { x.name }
        _ => { @compile_error("unsupported `" + @type_name(T) + "`") }
    }
}

pub fn encode<T>(x: T) -> str {
    encode_into<T>(x)
}
"#;

const WRAPPER_STD_MODULES: &[StdSourceModule] = &[StdSourceModule {
    path: "std.wrapref",
    display_name: "<std>/wrapref.ty",
    source: WRAPPER_STD_SRC,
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
union Mixed { Empty, Pair(int, str), Rec(a: int, b: str) }
union FirstPayload { Wrap(int) }
enum Color { Red, Blue }
enum Status: int { Success = 200 }
enum Method: str { Get = "GET" }
fn main() {
    let _ = ue_reflect.make_first<Mixed>();
    let _ = ue_reflect.make_first<FirstPayload>();
    let c = ue_reflect.make_first<Color>();
    let st = ue_reflect.make_first<Status>();
    let mt = ue_reflect.make_first<Method>();
    print(
        ue_reflect.describe(Mixed.Empty),
        ue_reflect.describe(Mixed.Pair(1, "x")),
        ue_reflect.describe(Mixed.Rec(a=2, b="y")),
        ue_reflect.describe(c),
        ue_reflect.describe(st),
        ue_reflect.describe(mt),
        ue_reflect.make_first<str>(),
    );
}
"#;
    let bad_describe = "import std.ue_reflect;\nfn main() { print(ue_reflect.describe(1.5)); }\n";
    let bad_make =
        "import std.ue_reflect;\nfn main() { let _ = ue_reflect.make_first<float>(); }\n";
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
fn std_reflection_gate_tracks_variant_match_body_span() {
    let std_sources = StdSources(VARIANT_BODY_STD_MODULES);
    let other_only = "import std.varbody;\nfn main() { print(varbody.variant_name(1)); }\n";
    let (res, cov) = check_with_std(&[("main.ty", other_only)], std_sources);
    res.expect("non-union call checks cleanly");
    // 3 deferred bodies: `union => { ... }`, `_ => { "other" }`, and the nested
    // `const match x as v(p) { v.name }` body.
    assert_eq!(
        cov.deferred.len(),
        3,
        "must register union arm, wildcard arm, and nested variant-match body: {cov:?}"
    );
    assert_eq!(
        cov.uncovered().len(),
        2,
        "union arm and variant-match body must both remain uncovered: {cov:?}"
    );

    let with_union = r#"
import std.varbody;
union U { A }
fn main() { print(varbody.variant_name(1), varbody.variant_name(U.A)); }
"#;
    let (r2, cov2) = check_with_std(&[("main.ty", with_union)], std_sources);
    r2.expect("union call checks cleanly");
    assert!(cov2.uncovered().is_empty(), "all 3 spans covered: {cov2:?}");
}

#[test]
fn bounded_generic_calling_reflection_helper_defers_during_drain() {
    let src = r#"
@derive(Eq)
union Shape { Dot, Circle(int) }

fn tag_name<T>(x: T) -> str {
    const match x as v(p) { v.name }
}

fn show<T: Eq>(a: T, b: T) -> str {
    if a == b {
        return "same";
    }
    tag_name(a)
}

fn main() {
    print(show(Shape.Dot, Shape.Circle(1)));
}
"#;
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    res.expect("bounded generic calling unbounded reflection helper must defer during drain");
}

#[test]
fn trait_default_calling_reflection_helper_defers_during_drain() {
    let src = r#"
union Shape { Dot, Circle(int) }

fn variant_label<T>(x: T) -> str {
    const match x as v(p) { v.name }
}

trait NamedVariant {
    fn label(self) -> str {
        variant_label(self)
    }
}

impl NamedVariant for Shape {}

fn main() {
    print(Shape.Dot.label(), Shape.Circle(3).label());
}
"#;
    let (res, _) = check_with_std(&[("main.ty", src)], StdSources::production());
    res.expect("trait default calling reflection helper must defer during drain");
}

#[test]
fn std_generic_calling_reflection_helper_outside_reflect_body_defers() {
    let std_sources = StdSources(WRAPPER_STD_MODULES);
    let main_src = r#"
import std.wrapref;
union Shape { Dot, Circle(int) }
enum Color { Red }
fn main() {
    print(wrapref.encode(1), wrapref.encode(Shape.Dot), wrapref.encode(Color.Red));
}
"#;
    let (res, _) = check_with_std(&[("main.ty", main_src)], std_sources);
    res.expect("std wrapper calling reflection helper outside reflect body must defer");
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

    checker.generics.stack.push(Frame {
        what: "helper<Secret>".to_string(),
        at: secret_span,
    });
    checker.check_reflect_enum_visibility(secret_u, main_span_u);
    checker.check_reflect_enum_visibility(secret_e, main_span_e);
    assert!(!checker.diags.has_errors(), "on-stack caller allowed");
    checker.generics.stack.pop();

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
            const match x as v(v) { let _ = v.name; }
            const match x as a(p) { let p = 1; let _ = p; }
            const for w in @variants(T) {
                const for w in @variant_fields(w) { let _ = w.index; }
            }
        }
        enum => {
            const for m in @members(T) { let m = 1; let _ = m; }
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
