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
    let mut found = Vec::new();
    for diag in diags.iter() {
        assert_eq!(diag.message, "unused `Result` value");
        let at = diag.span().expect("a place");
        found.push(src[at.start as usize..at.end as usize].to_string());
    }
    found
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
struct Held<T> { big: N7<T>, last: Box<T> }
fn held<T>(x: T) -> Held<T> { panic("held") }
union Opt<T> { No, Yes(N7<T>, Box<T>) }
fn opt<T>(x: T) -> Opt<T> { Opt.No }
struct Deep<T> { next: Deep<list<T>> | None, last: Box<T> }
fn deep<T>(x: T) -> Deep<T> { panic("deep") }
union Nest<T> { No, Also(Opt<T>) }
fn nest<T>(x: T) -> Nest<T> { Nest.No }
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
/// drops and that are `Result`s whatever `T` is.
const BODIES: [(&str, &[&str]); 19] = [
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
    // A pattern in a pattern finds the types it needs while there is room for
    // all that they hold.
    let nested = "fn p<T>(x: T) {\nmatch nest(1) { Nest.Also(Opt.Yes(n, b)) => { b.save() }\n\
                  _ => {} }\n}\n";
    let src = format!(
        "{}{fns}{nested}impl<T> Own<T> {{\n{methods}}}\nimpl<T> Sum<T> {{\n{methods}}}\n",
        declarations(7)
    );
    let expected = [&dropped[..], &["b.save()"], &dropped, &dropped].concat();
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
