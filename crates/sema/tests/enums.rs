//! Enum layout tiers (RFC-0008 §4.7): fixed once every enum is collected,
//! from value containment and the canonical slot-merged inline size.

use typhoon_diag::{Diagnostics, SourceMap, render_all};
use typhoon_sema::check_module;
use typhoon_sema::hir::Program;
use typhoon_sema::types::{EnumBacking, EnumInfo, EnumKind, EnumLayout, InlineLayout, SlotClass};

/// Type-checks `src`, panicking with the rendered diagnostics on failure.
#[track_caller]
fn ok(src: &str) -> Program {
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    check_module(&module, file, &mut diags)
        .unwrap_or_else(|| panic!("{}", render_all(&diags, &sources, false)))
}

/// The enum named `name` in `program`.
#[track_caller]
fn info<'p>(program: &'p Program, name: &str) -> &'p EnumInfo {
    program
        .types
        .enums()
        .iter()
        .find(|e| e.name == name)
        .unwrap_or_else(|| panic!("no enum `{name}`"))
}

/// The slots of the Tier 2 enum `name`.
#[track_caller]
fn inline<'p>(program: &'p Program, name: &str) -> &'p InlineLayout {
    match &info(program, name).layout {
        EnumLayout::Inline(inline) => inline,
        other => panic!("`{name}` is {other:?}, not Tier 2"),
    }
}

#[test]
fn unit_only_enums_are_tier_1() {
    let program = ok("union Color {\n    Red\n    Green\n}\n\nfn main() {}\n");
    let color = info(&program, "Color");
    assert_eq!(color.kind, EnumKind::Union);
    assert_eq!(color.layout, EnumLayout::Unit);
}

#[test]
fn const_match_union_and_enum_arms_are_disjoint() {
    let program = ok(concat!(
        "union Dir { North, South }\n\n",
        "fn classify<T>(x: T) -> str {\n",
        "    const match T {\n",
        "        enum => { @compile_error(\"enum arm must not match union\"); }\n",
        "        union => { \"union\" }\n",
        "        _ => { \"other\" }\n",
        "    }\n",
        "}\n\n",
        "fn main() {\n",
        "    print(classify(Dir.North));\n",
        "}\n",
    ));
    let dumped = typhoon_sema::dump_program(&program);
    assert!(dumped.contains("\"union\""), "{dumped}");
}

#[test]
fn slots_are_shared_by_class_between_variants() {
    let program = ok(concat!(
        "union Mid {\n    A(int, float)\n    B(int, int)\n    C\n}\n\n",
        "fn main() {}\n",
    ));
    let mid = inline(&program, "Mid");
    assert_eq!(mid.slots, [SlotClass::I64, SlotClass::I64, SlotClass::F64]);
    // `A` takes the first `i64` and the `f64`, `B` both `i64`s, `C` none.
    assert_eq!(
        mid.fields,
        [vec![vec![0], vec![2]], vec![vec![0], vec![1]], vec![]]
    );
}

#[test]
fn aggregate_payloads_spread_over_slots_leaf_by_leaf() {
    let program = ok(concat!(
        "union Inner {\n    P(int)\n    Q(bool)\n}\n\n",
        "union Mixed {\n    Opt(int | None)\n    Res(Result<int, str>)\n",
        "    Tup(tuple<bool, int>)\n    Nest(Inner)\n    Two(bool, bool)\n}\n\n",
        "fn main() {}\n",
    ));
    assert_eq!(
        inline(&program, "Inner").slots,
        [SlotClass::I8, SlotClass::I64]
    );
    // `{ i32, i8, i8, i32, ptr, i64 }`: 32 bytes, the largest Tier 2.
    let mixed = inline(&program, "Mixed");
    assert_eq!(
        mixed.slots,
        [
            SlotClass::I8,
            SlotClass::I8,
            SlotClass::I32,
            SlotClass::Ptr,
            SlotClass::I64,
        ]
    );
    // `Nest(Inner)`: the inner tag, then the inner slots.
    assert_eq!(mixed.fields[3], [vec![2, 0, 4]]);
}

#[test]
fn more_than_32_bytes_is_tier_3() {
    let program = ok(concat!(
        "union Big {\n    Wide(int, int, int, int, int)\n    Small\n}\n\n",
        "union Edge {\n    Four(int, int, int)\n    Flag(bool)\n}\n\n",
        "fn main() {}\n",
    ));
    let big = info(&program, "Big");
    assert_eq!(big.layout, EnumLayout::Heap);
    assert!(!big.is_recursive);
    // `{ i32, i8, i64, i64, i64 }` packs the `i8` into the padding: 32 bytes.
    assert_eq!(inline(&program, "Edge").slots.len(), 4);
}

#[test]
fn containment_through_a_container_is_not_recursion() {
    let program = ok(concat!(
        "union Json {\n    Null\n    Bool(bool)\n    Num(float)\n    Str(str)\n",
        "    Arr(list<Json>)\n    Obj(dict<str, Json>)\n}\n\n",
        "fn main() {}\n",
    ));
    assert!(!info(&program, "Json").is_recursive);
    // `Str`, `Arr` and `Obj` share one `ptr` slot: 24 bytes.
    assert_eq!(
        inline(&program, "Json").slots,
        [SlotClass::I8, SlotClass::Ptr, SlotClass::F64]
    );
}

#[test]
fn value_recursion_through_other_enums_is_tier_3() {
    let program = ok(concat!(
        "union Expr {\n    Lit(int)\n    Call(Stmt)\n}\n\n",
        "union Stmt {\n    Eval(Expr)\n    Pair(tuple<Expr, int>)\n    Opt(Expr | None)\n}\n\n",
        "union Leaf {\n    Holds(Expr)\n}\n\n",
        "fn main() {}\n",
    ));
    for name in ["Expr", "Stmt"] {
        let e = info(&program, name);
        assert!(e.is_recursive, "{name}");
        assert_eq!(e.layout, EnumLayout::Heap, "{name}");
    }
    // `Leaf` holds a Tier 3 pointer without being part of the cycle.
    assert!(!info(&program, "Leaf").is_recursive);
    assert_eq!(inline(&program, "Leaf").slots, [SlotClass::Ptr]);
}

#[test]
fn generic_tuple_variant_too_few_args_points_to_call_site() {
    let src = concat!(
        "union Either<L, R> {\n",
        "    Left(L)\n",
        "    Right(R)\n",
        "}\n",
        "\n",
        "fn main() {\n",
        "    let _ = Either.Left();\n",
        "}\n",
    );
    let mut sources = SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    assert!(check_module(&module, file, &mut diags).is_none());
    let diag = diags
        .iter()
        .find(|d| {
            d.message
                .contains("`Either.Left` takes 1 argument but 0 were supplied")
        })
        .unwrap_or_else(|| {
            panic!(
                "unexpected diagnostics:\n{}",
                render_all(&diags, &sources, false)
            )
        });
    let label = diag.labels.first().expect("primary label");
    let call_pos = src.find("Either.Left()").expect("call site") + "Either.".len();
    assert_eq!(label.span.start as usize, call_pos);
    assert_eq!(label.span.end as usize, call_pos + "Left".len());
}

#[test]
fn on_demand_batch_freezes_generic_cycle_and_pair_tier_2() {
    let program = ok(concat!(
        "union Pair<T> {\n    Both(T, T)\n}\n\n",
        "union WithStr {\n    Text(str)\n    Flag\n}\n\n",
        "union OnlyScalar {\n    Num(int)\n    Flag\n}\n\n",
        "struct Holder<T> {\n    p: Pair<T>\n}\n\n",
        "union Ping<T> {\n    Stop(T)\n    ToPong(Pong<T>)\n}\n\n",
        "union Pong<T> {\n    Leaf(T)\n    ToPing(Ping<T>)\n}\n\n",
        "fn main() {\n",
        "    let _: Pair<WithStr> = Pair.Both(WithStr.Text(\"a\"), WithStr.Flag);\n",
        "    let _: Pair<OnlyScalar> = Pair.Both(OnlyScalar.Num(1), OnlyScalar.Flag);\n",
        "    let _: Holder<str> = Holder(p=Pair.Both(\"a\", \"b\"));\n",
        "    let _: Ping<int> = Ping.Stop(1);\n",
        "}\n",
    ));
    for name in ["Ping", "Pong"] {
        let e = info(&program, name);
        assert!(e.is_recursive, "{name}");
        assert_eq!(e.layout, EnumLayout::Heap, "{name}");
    }
    let pairs: Vec<_> = program
        .types
        .enums()
        .iter()
        .filter(|e| e.name == "Pair")
        .collect();
    assert_eq!(pairs.len(), 3);
    for pair in pairs {
        assert!(!pair.is_recursive);
        assert!(matches!(pair.layout, EnumLayout::Inline(_)));
    }
    let holder = program
        .types
        .classes()
        .iter()
        .find(|c| c.name == "Holder<str>")
        .expect("Holder<str> instantiated");
    assert!(holder.has_pointers);
}

#[test]
fn pure_enum_is_tier_1_and_lazy_synthesizes_builtins() {
    let unused = ok(
        "enum Color {\n    Red\n    Green\n    Blue\n}\n\nfn main() {\n    let c = Color.Green;\n    let n = c.ordinal;\n    print(n);\n}\n",
    );
    let color = info(&unused, "Color");
    assert_eq!(color.kind, EnumKind::Pure);
    assert_eq!(color.layout, EnumLayout::Unit);
    assert!(
        !unused.types.is_reference(
            unused
                .types
                .enums()
                .iter()
                .position(|e| e.name == "Color")
                .map(|i| {
                    let mut t = unused.types.clone();
                    t.enum_ty(typhoon_sema::types::EnumId(i as u32))
                })
                .expect("Color")
        )
    );
    let symbols: Vec<&str> = unused.functions.iter().map(|f| f.symbol.as_str()).collect();
    assert!(
        symbols.iter().all(|s| !s.starts_with("ty_builtin_enum_")),
        "unused built-in helpers must not be emitted: {symbols:?}"
    );
    assert_eq!(
        unused.types.type_kind_name(typhoon_sema::types::Type::Enum(
            typhoon_sema::types::EnumId(0)
        )),
        "enum"
    );

    let used = ok(concat!(
        "enum Color { Red, Green, Blue }\n\n",
        "fn main() {\n",
        "    let c = Color.Green;\n",
        "    print(c.name, len(Color.values()), Color.from_name(\"Blue\"));\n",
        "}\n",
    ));
    let used_symbols: Vec<&str> = used.functions.iter().map(|f| f.symbol.as_str()).collect();
    assert!(
        used_symbols
            .iter()
            .any(|s| s.contains("ty_builtin_enum_name"))
    );
    assert!(
        used_symbols
            .iter()
            .any(|s| s.contains("ty_builtin_enum_values"))
    );
    assert!(
        used_symbols
            .iter()
            .any(|s| s.contains("ty_builtin_enum_from_name"))
    );
}

#[test]
fn backed_pure_enum_is_tier_1_and_lazy_synthesizes_value_helpers() {
    let unused = ok(concat!(
        "const BASE: int = 500;\n",
        "enum Status: int {\n",
        "    Success = 200\n",
        "    ServerError = BASE\n",
        "}\n",
        "enum Method: str {\n",
        "    Get = \"GET\"\n",
        "    Empty = \"\"\n",
        "}\n",
        "fn main() {\n",
        "    print(Status.Success, Method.Get.ordinal);\n",
        "}\n",
    ));
    let status = info(&unused, "Status");
    assert_eq!(status.kind, EnumKind::Pure);
    assert_eq!(status.layout, EnumLayout::Unit);
    assert_eq!(status.backing, Some(EnumBacking::Int(vec![200, 500])));
    let method = info(&unused, "Method");
    assert_eq!(method.kind, EnumKind::Pure);
    assert_eq!(method.layout, EnumLayout::Unit);
    assert_eq!(
        method.backing,
        Some(EnumBacking::Str(vec!["GET".to_string(), String::new()]))
    );
    let unused_syms: Vec<&str> = unused.functions.iter().map(|f| f.symbol.as_str()).collect();
    assert!(
        unused_syms
            .iter()
            .all(|s| !s.contains("ty_builtin_enum_value")
                && !s.contains("ty_builtin_enum_from_value")),
        "unused `.value` / `from_value` helpers must not be emitted: {unused_syms:?}"
    );

    let used = ok(concat!(
        "enum Status: int { Success = 200, NotFound = 404 }\n",
        "enum Method: str { Get = \"GET\", Post = \"POST\" }\n",
        "fn main() {\n",
        "    print(Status.Success.value, Status.from_value(404));\n",
        "    print(Method.Get.value, Method.from_value(\"POST\"));\n",
        "}\n",
    ));
    let used_syms: Vec<&str> = used.functions.iter().map(|f| f.symbol.as_str()).collect();
    assert!(
        used_syms
            .iter()
            .any(|s| s.contains("ty_builtin_enum_value"))
    );
    assert!(
        used_syms
            .iter()
            .any(|s| s.contains("ty_builtin_enum_from_value"))
    );
}
