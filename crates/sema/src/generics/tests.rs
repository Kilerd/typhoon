use super::*;
use crate::check::Checker;

#[test]
fn symbols_escape_type_punctuation() {
    assert_eq!(symbol_safe("ty_user_max<int>"), "ty_user_max.Lint.G");
    assert_eq!(
        symbol_safe("ty_user_f<list<int>, tuple<str, float>>"),
        "ty_user_f.Llist.Lint.G.Ctuple.Lstr.Cfloat.G.G"
    );
    assert_eq!(
        symbol_safe("ty_method_Stack<Node | None>.push"),
        "ty_method_Stack.LNode.UNone.G.push"
    );
    // Every character is an LLVM identifier character.
    let symbol = symbol_safe("ty_user_g<tuple<int, list<str>>, Node | None>");
    assert!(
        symbol
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.'),
        "{symbol}"
    );
}

#[test]
fn distinct_instances_get_distinct_symbols() {
    let names = [
        "f<list<int>>",
        "f<list<int>, int>",
        "f<tuple<int, int>>",
        "f<tuple<int>, int>",
        "f<Pair<int, int>>",
        "f<Pair<int>, int>",
    ];
    let symbols: HashSet<String> = names.iter().map(|n| symbol_safe(n)).collect();
    assert_eq!(symbols.len(), names.len());
}

#[test]
fn long_names_are_shortened_on_a_char_boundary() {
    let short = "max<int>";
    assert_eq!(shorten(short), short);
    let long = format!("f<{}int{}>", "list<".repeat(30), ">".repeat(30));
    let shortened = shorten(&long);
    assert!(shortened.starts_with("f<list<list<"), "{shortened}");
    assert!(shortened.contains('…'), "{shortened}");
    assert!(shortened.len() < long.len());
    // The brackets stay balanced.
    assert_eq!(
        shortened.matches('<').count(),
        shortened.matches('>').count(),
        "{shortened}"
    );
}

#[test]
fn counts_are_pluralized() {
    assert_eq!(count(1, "type argument"), "1 type argument");
    assert_eq!(count(2, "argument"), "2 arguments");
    assert_eq!(count(0, "argument"), "0 arguments");
}

#[test]
fn generic_enum_uninferrable_type_arg_help_matches_rfc() {
    let src = "\
union Either<L, R> {
    Left(L)
    Right(R)
}

fn main() {
    let x = Either.Left(42);
}
";
    let mut sources = typhoon_diag::SourceMap::new();
    let file = sources.add("main.ty", src);
    let mut diags = typhoon_diag::Diagnostics::new();
    let module = typhoon_parser::parse_module(file, src, &mut diags);
    assert!(crate::check_module(&module, file, &mut diags).is_none());
    assert_eq!(diags.len(), 1);
    let diag = &diags.as_slice()[0];
    assert_eq!(
        diag.message,
        "cannot infer type argument `R` for `Either.Left`"
    );
    assert!(
        diag.help
            .iter()
            .any(|h| h == "annotate the type or write `Either<int, R>.Left(...)`"),
        "unexpected help: {:?}",
        diag.help
    );
}

/// The checker of the program `src`, its items collected and no body checked.
fn collected<'a>(src: &str, diags: &'a mut typhoon_diag::Diagnostics) -> Checker<'a> {
    let file = typhoon_diag::SourceMap::new().add("main.ty", src);
    let module = typhoon_parser::parse_module(file, src, diags);
    let parsed = ast::ParsedModule {
        path: "main".to_string(),
        is_entry: true,
        is_std: false,
        native_only: false,
        file,
        module: module.clone(),
        submodules: Vec::new(),
    };
    let mut checker = Checker::new(diags, typhoon_std_sources::StdSources::production());
    checker.modules = crate::modules::Modules::new(&[parsed]);
    checker.register_traits(&module);
    let types = checker.lower_types(&module);
    checker.collect_items(&module, &types);
    checker
}

#[test]
fn the_types_in_a_signature_count_towards_the_limit_of_instances() {
    let src = "\
struct Wrap<T> { x: T }
union Opt<T> { No, Yes(T) }
fn same<T>(x: T) -> T { x }
fn make<T>(x: T) -> Wrap<T> { Wrap(x=x) }
fn deep<T>(x: Wrap<Opt<T>>) -> Opt<Wrap<T>> { Opt.No }
fn main() {}
";
    // Each function, and how many instances one of it takes in all.
    for (name, needed) in [("same", 1), ("make", 2), ("deep", 5)] {
        for left in 0..=needed + 1 {
            let mut diags = typhoon_diag::Diagnostics::new();
            let mut checker = collected(src, &mut diags);
            checker.generics.count = 10_000 - left;
            let index = checker.generics.fns[name];
            let at = Span::new(typhoon_diag::FileId(0), 0, 1);
            let made = checker.instantiate_fn(index, vec![TypeId::INT], at);
            assert_eq!(made.is_some(), left > 0, "`{name}` with {left} left");
            let count = checker.generics.count;
            assert_eq!(count, 10_000 - left + needed.min(left), "`{name}`");
            // The function is counted first, so the one that is too many is a
            // type of its signature unless none is left at all.
            let messages: Vec<&str> = diags.iter().map(|d| d.message.as_str()).collect();
            if left >= needed {
                assert!(
                    messages.is_empty(),
                    "`{name}` with {left} left: {messages:?}"
                );
                continue;
            }
            let last = messages.first().expect("the limit is reported");
            assert!(
                last.ends_with("exceeds the limit of 10000 instantiations"),
                "{last}"
            );
            assert_eq!(last.contains(name), left == 0, "{last}");
        }
    }
}

/// What the definition-time pass over the unbounded items of `src` reports,
/// and where, for a program that has `count` instances already. The pass has
/// to leave the checker as it was.
fn judged(src: &str, count: usize) -> Vec<String> {
    let mut diags = typhoon_diag::Diagnostics::new();
    let mut checker = collected(src, &mut diags);
    // An instance of the program, whose body waits.
    let make = checker.generics.fns["make"];
    let at = Span::new(typhoon_diag::FileId(0), 0, 1);
    let waiting = checker.instantiate_fn(make, vec![TypeId::STR], at);
    checker.generics.count = count;
    let state = |checker: &Checker<'_>| {
        let generics = &checker.generics;
        let mut templates: Vec<(String, bool, usize)> = Vec::new();
        for template in &generics.templates {
            let made = template.instances.len();
            templates.push((template.name.clone(), template.poisoned, made));
        }
        for name in &generics.class_order {
            let template = &generics.classes[name];
            templates.push((name.clone(), template.poisoned, template.instances.len()));
        }
        for name in &generics.enum_order {
            let template = &generics.enums[name];
            templates.push((name.clone(), template.poisoned, template.instances.len()));
        }
        let pending: Vec<hir::FuncId> = generics.pending.iter().map(|p| p.id).collect();
        let (types, sigs) = (&checker.types, checker.sigs.len());
        let extent = (sigs, types.classes().len(), types.enums().len());
        let defaults = checker.defaults_by_struct.len();
        let origins = generics.origins.len() + generics.methods.len();
        (
            templates,
            pending,
            extent,
            defaults,
            origins,
            generics.count,
        )
    };
    let before = state(&checker);
    assert_eq!(before.1, [waiting.expect("the first instance")]);
    assert!(before.0.iter().all(|(_, poisoned, _)| !poisoned));
    checker.check_template_must_use();
    assert_eq!(state(&checker), before, "{src}");
    let must_use = &checker.generics.must_use;
    assert!(!must_use.in_pass && must_use.is_settled());
    // The value, or the message of what replaces the diagnostic of it.
    let found = |diag: &typhoon_diag::Diagnostic| {
        let at = diag.span().expect("a place");
        match diag.message.as_str() {
            "unused `Result` value" => src[at.start as usize..at.end as usize].to_string(),
            other => other.to_string(),
        }
    };
    diags.iter().map(found).collect()
}

/// What the definitions of the tests use, and `N0` to the last `Ni` of `most`:
/// an `Ni<T>` is 2 ** (i + 1) - 1 instances.
fn declarations(most: usize) -> String {
    let mut src = String::from(
        r#"struct Wrap<T> { x: T }
fn make<T>(x: T) -> Result<Wrap<T>, str> { Err("bad") }
fn id<T>(x: T) -> T { x }
fn log<T>(x: T) {}
struct Box<T> { x: T }
impl<T> Box<T> {
    fn save(self) -> Result<Wrap<T>, str> { Err("bad") }
    fn num(self) -> int { 1 }
}
struct Held<T> { big: N7<T>, last: Box<T>, tag: str = @type_name(Box<T>) }
fn held<T>(x: T) -> Held<T> { panic("held") }
struct Tag<T> { big: N7<T>, tag: str = @type_name(Box<T>) }
struct Res<T> { big: N7<T>, r: Result<Wrap<T>, str> }
union Got<T> { No, Yes(N7<T>, Result<Wrap<T>, str>) }
struct Late<T> { x: T, big: N7<T> | None = None, tag: str = @type_name(Box<T>) }
union Some<T> { No(N7<T>), Yes(Box<T>, T) }
fn big<T>(x: T) -> N7<T> { panic("big") }
fn fetch<T>() -> Result<T, str> { Err("bad") }
union Opt<T> { No, Yes(N7<T>, Box<T>) }
fn opt<T>(x: T) -> Opt<T> { Opt.No }
struct Deep<T> { next: Deep<list<T>> | None, last: Box<T> }
fn deep<T>(x: T) -> Deep<T> { panic("deep") }
union Nest<T> { No, Also(Opt<T>) }
fn nest<T>(x: T) -> Nest<T> { Nest.No }
@derive(Eq)
struct Far<T> { next: Far<list<T>> | None }
@derive(Eq)
struct Part<T> { far: Far<T>, last: Box<T> }
@derive(Eq)
struct Whole<T> { far: Far<list<T>>, part: Part<T> }
@derive(Eq)
struct Same<T> { far: Far<T>, more: Far<tuple<T, int>> }
fn same<K: Eq>() -> Result<K, str> { Err("bad") }
struct Set<K: Eq> { k: K }
struct Sets<T> { s: Set<Same<T>> }
@derive(Eq)
struct Mix<T> { s: Set<Part<T>> | None, part: Part<T> }
fn sets<T>(x: T) -> Sets<T> { panic("sets") }
struct Own<T> { x: T }
union Sum<T> { No, Yes(T) }
struct N0<T> { v: T }
"#,
    );
    for i in 1..=most {
        let below = i - 1;
        src.push_str(&format!(
            "struct N{i}<T> {{ a: N{below}<list<T>>, b: N{below}<tuple<T, int>> }}\n"
        ));
    }
    src.push_str("fn main() {}\n");
    src
}

/// Bodies of a definition with a parameter `x: T`, and the values that each
/// drops and that are `Result`s whatever `T` is. The last ones read what a type
/// lacks once the instances are used up: the payload of a variant in a pattern,
/// the type or the default of a field, what a field is built from, and the
/// fields that tell whether a type derives a trait.
const BODIES: [(&str, &[&str]); 41] = [
    ("make(1);", &["make(1)"]),
    ("make(x);", &["make(x)"]),
    ("if True { make(1) }", &["make(1)"]),
    ("let r = make(1); make(2);", &["make(2)"]),
    ("let _ = make(1); let _ = id(\"s\"); make(2);", &["make(2)"]),
    ("id(make(1));", &["id(make(1))"]),
    ("let b = Box(x=1); b.save();", &["b.save()"]),
    ("let h = held(1); h.last.save();", &["h.last.save()"]),
    (
        "let h = held(x); make(h.last.x); make(h);",
        &["make(h.last.x)", "make(h)"],
    ),
    (
        "match opt(1) { Opt.Yes(n, b) => { b.save() }\n _ => {} }",
        &["b.save()"],
    ),
    (
        "let d = deep(1); d.last.save(); make(deep(d));",
        &["d.last.save()", "make(deep(d))"],
    ),
    ("let r = make(1);", &[]),
    ("let _ = make(1); x.show();", &[]),
    ("x.show(); let _ = make(1);", &[]),
    ("let _ = make(1); log(2); log(x);", &[]),
    ("let b = Box(x=1); b.num();", &[]),
    ("let h = held(1); h.last.num(); id(h);", &[]),
    ("@compile_error(\"unused `Result` value\");", &[]),
    (
        "let r = make(1); @compile_error(\"unused `Result` value\");",
        &[],
    ),
    (
        "match nest(1) { Nest.Also(Opt.Yes(n, b)) => { b.save() }\n _ => {} }",
        &["b.save()"],
    ),
    (
        "let _ = opt(1); match nest(1) { Nest.Also(Opt.Yes(n, b)) => { b.save() }\n _ => {} }",
        &["b.save()"],
    ),
    (
        "const for f in @fields(Held<bool>) { const if f.name == \"last\" { fetch<f.Type>(); } }",
        &["fetch<f.Type>()"],
    ),
    (
        "let _ = held(True); const for f in @fields(Held<bool>) { \
         const if f.name == \"last\" { fetch<f.Type>(); } }",
        &["fetch<f.Type>()"],
    ),
    (
        "const for v in @variants(Opt<bool>) { const for f in @variant_fields(v) { \
         const if f.index == 1 { fetch<f.Type>(); } } }",
        &["fetch<f.Type>()"],
    ),
    (
        "const for f in @fields(Held<bool>) { const if f.name == \"tag\" { \
         const if f.has_default { make(1); } else { make(2); } } }",
        &["make(1)"],
    ),
    (
        "const for f in @fields(Tag<bool>) { const if f.name == \"tag\" { \
         const if f.has_default { make(1); } else { make(2); } } }",
        &["make(1)"],
    ),
    (
        "const for f in @fields(Tag<bool>) { const if f.name == \"tag\" { make(f.default); } }",
        &["make(f.default)"],
    ),
    (
        "make(Tag<bool>(big=big(True)));",
        &["make(Tag<bool>(big=big(True)))"],
    ),
    ("make(Tag(big=big(True)));", &["make(Tag(big=big(True)))"]),
    ("make(Opt<bool>.Yes(big(True), 1));", &[]),
    ("make(Opt.Yes(big(True), 1));", &[]),
    ("make(Late(x=True));", &["make(Late(x=True))"]),
    ("make(Some.Yes(1, True));", &[]),
    (
        "let r = const build Res<bool> for f { \
         const if f.name == \"r\" { make(True); } else { big(True) } };",
        &["this `const if` branch has no value"],
    ),
    (
        "const for v in @variants(Got<bool>) { const if v.name == \"Yes\" { \
         let g = const build v for f { \
         const if f.index == 1 { make(True); } else { big(True) } }; } }",
        &["this `const if` branch has no value"],
    ),
    ("same<Same<bool>>();", &["same<Same<bool>>()"]),
    (
        "let s = sets(True); make(s.s.k.more);",
        &["make(s.s.k.more)"],
    ),
    ("same<Part<bool>>();", &[]),
    ("same<Whole<bool>>();", &[]),
    ("same<Mix<bool>>(); same<Part<bool>>();", &[]),
    ("let q: list<Whole<bool>> = []; make(q == q);", &[]),
];

/// `BODIES`, each as that of an item that `item` writes for its number and its
/// text, and all that they drop.
fn all_bodies(item: impl Fn(usize, &str) -> String) -> (String, Vec<&'static str>) {
    let items = BODIES
        .iter()
        .enumerate()
        .map(|(i, (body, _))| item(i, body));
    let dropped = BODIES
        .iter()
        .flat_map(|(_, dropped)| dropped.iter().copied());
    (items.collect(), dropped.collect())
}

#[test]
fn definitions_are_judged_however_many_instances_the_program_has() {
    let (fns, dropped) = all_bodies(|i, body| format!("fn f{i}<T>(x: T) {{ {body} }}\n"));
    // What one method uses is nothing to the next one.
    let (methods, _) = all_bodies(|i, body| {
        format!("fn m{i}(self, x: T) {{ {body} }}\nfn n{i}(self, x: T) {{ x.show(); }}\n")
    });
    let src = format!(
        "{}{fns}impl<T> Own<T> {{\n{methods}}}\nimpl<T> Sum<T> {{\n{methods}}}\n",
        declarations(7)
    );
    let expected = dropped.repeat(3);
    for count in [9_998, 9_999, 10_000] {
        assert_eq!(judged(&src, count), expected, "{count}");
    }
}

#[test]
fn definitions_are_judged_however_many_instances_they_need() {
    let declarations = declarations(12);
    // 9,998 instances, and then 9,999 and 10,000.
    let params = "x: T, a: N12<T>, b: N9<T>, c: N8<T>, d: N7<T>, e: N3<T>, f: N1<T>";
    let few = "let r = make(1); make(2);";
    let src = format!(
        "{declarations}fn f<T>({params}) {{ {few} }}\nfn g<T>({params}, g: N0<T>) {{ {few} }}\n"
    );
    assert_eq!(judged(&src, 9_999), ["make(2)", "make(2)"]);
    let (fns, dropped) = all_bodies(|i, body| {
        format!("fn f{i}<T>({params}, g: N0<T>, h: N0<T | None>) {{ {body} }}\n")
    });
    assert_eq!(judged(&format!("{declarations}{fns}"), 0), dropped);
    // Methods share the instances of one pass.
    let methods = format!(
        "impl<T> Own<T> {{ fn a(self, {params}) {{ let _ = make(1); }} \
         fn b(self, x: T) {{ x.show(); log(2); }} fn c(self, x: T) {{ make(3); }} }}"
    );
    assert_eq!(
        judged(&format!("{declarations}{methods}\n"), 0),
        ["make(3)"]
    );
}

/// Types that each hold two others of their kind, both larger, and so on. What
/// is made for them is bounded, and what they hold is still known.
#[test]
fn definitions_with_types_without_end_are_judged() {
    let src = "\
struct Wrap<T> { x: T }
fn make<T>(x: T) -> Result<Wrap<T>, str> { Err(\"bad\") }
fn same<K: Eq>() -> Result<K, str> { Err(\"bad\") }
@derive(Eq)
struct Bad<T> { a: Bad<list<T>> | None, b: Bad<tuple<T, T>> | None }
@derive(Eq)
struct Ring<K> { a: K, c: Ring<K> | None, d: Link<Link<K, K>, Link<K, K>> }
@derive(Eq)
struct Link<B, K> { a: B, b: K, c: Ring<Ring<K>>, d: Link<B, K> | None }
@derive(Eq)
union Fork<E, T> { End, One(Fork<list<E>, T>), Two(Fork<int, T> | None, list<Fork<list<E>, T>>) }
fn ring<T>(r: Ring<T>) { make(r.d.a.c.d.b); }
fn fork<T>(f: Fork<T, int>) { make(f == f); }
fn bad<T>() { same<Bad<int>>(); same<Ring<str>>(); same<Bad<str>>(); }
fn main() {}
";
    let dropped = [
        "make(r.d.a.c.d.b)",
        "make(f == f)",
        "same<Bad<int>>()",
        "same<Ring<str>>()",
        "same<Bad<str>>()",
    ];
    assert_eq!(judged(src, 0), dropped);
}

#[test]
fn a_type_that_others_share_is_walked_once() {
    let src = declarations(7);
    let at = Span::new(typhoon_diag::FileId(0), 0, 1);
    let mut diags = typhoon_diag::Diagnostics::new();
    let mut checker = collected(&src, &mut diags);
    checker.generics.count = 1;
    checker.must_use_pass(|checker| {
        // Whatever the program has, the pass has the whole limit to itself.
        assert_eq!(checker.generics.count, 0);
        // `Deep<str>` leaves a type without a field that nothing below holds.
        checker.instantiate_class("Deep", vec![TypeId::STR], at);
        checker.generics.count = 10_000;
        let held = checker.instantiate_class("Held", vec![TypeId::INT], at);
        let instance = checker.types.nominal_of(held).expect("a struct");
        assert!(checker.generics.must_use.cut.contains(&instance));
        // There are 2 ** 64 ways through this type, and 65 types in it.
        let mut ty = held;
        for _ in 0..64 {
            ty = checker.types.tuple_of(&[ty, ty]);
        }
        for _ in 0..2 {
            checker.complete_type(ty);
            assert_eq!(checker.generics.must_use.walked.len(), 65);
        }
        assert!(!checker.generics.must_use.cut.contains(&instance));
        assert!(!checker.generics.must_use.cut.is_empty());
    });
    let shared: String = (0..64)
        .map(|i| format!("let t{} = (t{i}, t{i});\n", i + 1))
        .collect();
    let never = format!("fn never<T>(d: Deep<T>) {{\nlet t0 = 1;\n{shared}make(1); }}\n");
    assert_eq!(judged(&format!("{src}{never}"), 0), ["make(1)"]);
}

#[test]
fn only_so_many_types_are_completed_for_a_trait() {
    let mut src = "\
@derive(Eq)
struct Both<T> { a: Both<list<T>> | None, b: Both<tuple<T, int>> | None, x: T }
@derive(Eq)
struct N0<T> { v: T }
fn main() {}
"
    .to_string();
    for i in 1..14 {
        let below = i - 1;
        src.push_str(&format!(
            "@derive(Eq)\nstruct N{i}<T> {{ a: N{below}<list<T>>, b: N{below}<tuple<T, int>> }}\n"
        ));
    }
    let at = Span::new(typhoon_diag::FileId(0), 0, 1);
    // Whether the type counts as one with the trait when there is no room for
    // its fields, and how many types were completed to tell.
    let decided = |name: &str| {
        let mut diags = typhoon_diag::Diagnostics::new();
        let mut found = (false, 0);
        collected(&src, &mut diags).must_use_pass(|checker| {
            checker.generics.count = 10_000;
            let ty = checker.instantiate_class(name, vec![TypeId::INT], at);
            let has = checker.satisfies(ty, crate::traits::Builtin::Eq.id());
            found = (has, checker.generics.must_use.for_traits.len());
        });
        found
    };
    // Up to 511 types.
    assert_eq!(decided("N8"), (true, 83));
    // Up to 16,383 types, more than are looked at: the instances tell.
    assert_eq!(decided("N13"), (false, 1_000));
    // Of a type without end there are none.
    assert_eq!(decided("Both"), (true, 1_000));
}

#[test]
fn a_type_completed_late_has_the_layout_of_its_payload() {
    let src = declarations(7);
    let at = Span::new(typhoon_diag::FileId(0), 0, 1);
    // The layouts of `Nest<int>` and of the `Opt<int>` it holds, made after
    // `count` instances.
    let layouts = |count: usize| {
        let mut diags = typhoon_diag::Diagnostics::new();
        let mut found = Vec::new();
        collected(&src, &mut diags).must_use_pass(|checker| {
            checker.generics.count = count;
            let nest = checker.instantiate_enum("Nest", vec![TypeId::INT], at);
            let opt = checker.instantiate_enum("Opt", vec![TypeId::INT], at);
            let instance = checker.types.nominal_of(opt).expect("a union");
            let cut = checker.generics.must_use.cut.contains(&instance);
            assert_eq!(cut, count > 0);
            checker.complete_type(opt);
            checker.types.freeze_layouts();
            for ty in [nest, opt] {
                let id = checker.types.enum_of(ty).expect("a union");
                found.push(checker.types.enum_info(id).layout.clone());
            }
        });
        found
    };
    assert_eq!(layouts(10_000), layouts(0));
}
