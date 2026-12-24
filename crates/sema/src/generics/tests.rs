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
/// for a program that has `count` instances already. The pass has to leave the
/// checker as it was.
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
        (templates, pending, checker.sigs.len(), generics.count)
    };
    let before = state(&checker);
    assert_eq!(before.1, [waiting.expect("the first instance")]);
    assert!(before.0.iter().all(|(_, poisoned, _)| !poisoned));
    checker.check_template_must_use();
    assert_eq!(state(&checker), before, "{src}");
    let must_use = &checker.generics.must_use;
    assert!(!must_use.in_pass && must_use.is_settled());
    diags.iter().map(|d| d.message.clone()).collect()
}

const UNUSED: &str = "unused `Result` value";

#[test]
fn definitions_are_judged_however_many_instances_the_program_has() {
    let declared = "\
struct Wrap<T> { x: T }
fn make<T>(x: T) -> Result<Wrap<T>, str> { Err(\"bad\") }
struct Box<T> { x: T }
union Opt<T> { No, Yes(T) }
fn main() {}
";
    let refused = "@compile_error(\"unused `Result` value\");";
    for count in [9_998, 9_999, 10_000] {
        for (body, dropped) in [
            ("make(1);", true),
            ("make(x);", true),
            ("if True { make(1) }", true),
            ("let r = make(1);", false),
            ("let _ = make(1); x.show();", false),
            (refused, false),
        ] {
            for item in [
                format!("fn never<T>(x: T) {{ {body} }}"),
                format!("impl<T> Box<T> {{ fn never(self, x: T) {{ {body} }} }}"),
                format!("impl<T> Opt<T> {{ fn never(self, x: T) {{ {body} }} }}"),
            ] {
                let expected: &[&str] = if dropped { &[UNUSED] } else { &[] };
                let found = judged(&format!("{declared}{item}\n"), count);
                assert_eq!(found, expected, "{count}: {item}");
            }
        }
    }
}

#[test]
fn a_definition_out_of_instances_reports_the_one_it_was_refused() {
    // An `Ni<T>` is 2 ** (i + 1) - 1 instances.
    let mut declared = String::from(
        "struct Wrap<T> { x: T }\n\
         fn make<T>(x: T) -> Result<Wrap<T>, str> { Err(\"bad\") }\n\
         struct N0<T> { v: T }\n",
    );
    for i in 1..=12 {
        let below = i - 1;
        declared.push_str(&format!(
            "struct N{i}<T> {{ a: N{below}<list<T>>, b: N{below}<tuple<T, int>> }}\n"
        ));
    }
    let params = "a: N12<T>, b: N9<T>, c: N8<T>, d: N7<T>, e: N3<T>, f: N1<T>";
    let wrap = "instantiating `Wrap<int>` exceeds the limit of 10000 instantiations";
    let make = "instantiating `make<int>` exceeds the limit of 10000 instantiations";
    for (rest, expected) in [
        // The signature takes 9,998 instances, 9,999 and 10,000.
        ("", UNUSED),
        (", g: N0<T>", wrap),
        (", g: N0<T>, h: N0<T | None>", make),
    ] {
        for (body, dropped) in [
            ("make(1);", true),
            ("if True { make(1) }", true),
            // The second one is refused in silence: `make` is out of use, or
            // its `Wrap` is.
            ("let r = make(1); make(2);", true),
            ("let r = make(1);", false),
            ("@compile_error(\"unused `Result` value\");", false),
            (
                "let r = make(1); @compile_error(\"unused `Result` value\");",
                false,
            ),
        ] {
            let item = format!("fn never<T>({params}{rest}) {{ {body} }}\n");
            let expected: &[&str] = if dropped { &[expected] } else { &[] };
            // The instances of the program make no difference.
            let found = judged(&format!("{declared}{item}"), 9_999);
            assert_eq!(found, expected, "{item}");
        }
    }
}
