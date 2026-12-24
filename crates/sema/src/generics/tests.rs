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
    assert!(!checker.generics.must_use.in_pass);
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

/// Declarations for the definitions below. An `Ni<T>` is 2 ** (i + 1) - 1
/// instances.
fn declarations() -> String {
    let mut src = String::from(
        r#"
struct Wrap<T> { x: T }
fn make<T>(x: T) -> Result<Wrap<T>, str> { Err("bad") }
struct Box<T> { x: T }
impl<T> Box<T> { fn save(self) -> Result<Wrap<T>, str> { Err("bad") } }
struct Held<T> { last: Box<T> }
fn held<T>(x: T) -> Held<T> { panic("held") }
struct Own<T> { x: T }
union Sum<T> { No, Yes(T) }
struct N0<T> { v: T }
"#,
    );
    for i in 1..=12 {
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
const BODIES: [(&str, &[&str]); 9] = [
    ("make(1);", &["make(1)"]),
    ("make(x);", &["make(x)"]),
    ("if True { make(1) }", &["make(1)"]),
    ("let r = make(1); make(2);", &["make(2)"]),
    ("let b = Box(x=1); b.save();", &["b.save()"]),
    ("let h = held(x); h.last.save();", &["h.last.save()"]),
    ("let r = make(1);", &[]),
    ("let _ = make(1); x.show();", &[]),
    ("@compile_error(\"unused `Result` value\");", &[]),
];

#[test]
fn definitions_are_judged_however_many_instances_the_program_has() {
    let mut items = [String::new(), String::new()];
    let mut dropped = Vec::new();
    for (i, (body, values)) in BODIES.iter().enumerate() {
        items[0].push_str(&format!("fn f{i}<T>(x: T) {{ {body} }}\n"));
        items[1].push_str(&format!("fn m{i}(self, x: T) {{ {body} }}\n"));
        dropped.extend_from_slice(values);
    }
    let [fns, methods] = items;
    let src = format!(
        "{}{fns}impl<T> Own<T> {{\n{methods}}}\nimpl<T> Sum<T> {{\n{methods}}}\n",
        declarations()
    );
    for count in [9_998, 9_999, 10_000] {
        assert_eq!(judged(&src, count), dropped.repeat(3), "{count}");
    }
}

/// A definition has the limit to itself, and no more than that. What it needs
/// beyond has no type, and is nothing to the next one.
#[test]
fn a_definition_has_as_many_instances_as_a_program() {
    // 9,998 instances, and two for `make(1)`.
    let most = "a: N12<T>, b: N9<T>, c: N8<T>, d: N7<T>, e: N3<T>, f: N1<T>";
    let src = format!(
        "{}fn all<T>({most}) {{ make(1); }}\nfn more<T>({most}, g: N0<T>) {{ make(2); }}\n\
         fn next<T>(x: T) {{ make(3); }}\n",
        declarations()
    );
    for count in [0, 10_000] {
        assert_eq!(judged(&src, count), ["make(1)", "make(3)"], "{count}");
    }
}

/// A default that is written counts, even when the depth of the instance
/// leaves it without a value: `Tag<int>` is made below `links` types, and
/// `Box<int>` is the 65th below 63.
#[test]
fn a_default_beyond_the_depth_limit_is_still_written() {
    let mut src = declarations();
    src.push_str("struct Tag<T> { x: T, tag: str = @type_name(Box<T>) }\n");
    src.push_str("struct P1<T> { t: Tag<T> }\n");
    for i in 2..=63 {
        src.push_str(&format!("struct P{i}<T> {{ p: P{}<T> }}\n", i - 1));
    }
    let bodies: [(&str, &str, &[&str]); 3] = [
        ("make(1);", "", &["make(1)"]),
        ("", "make(2);", &[]),
        ("let d: str = f.default; make(3);", "", &["make(3)"]),
    ];
    let mut dropped = Vec::new();
    for links in [62, 63] {
        for (i, (then, other, values)) in bodies.iter().enumerate() {
            src.push_str(&format!(
                "fn demo{links}_{i}<T>(x: T) {{\nlet p: P{links}<int> | None = None;\n\
                 const for f in @fields(Tag<int>) {{ const if f.name == \"tag\" {{\n\
                 const if f.has_default {{ {then} }} else {{ {other} }}\n}} }} }}\n"
            ));
            dropped.extend_from_slice(values);
        }
    }
    for count in [0, 9_934] {
        assert_eq!(judged(&src, count), dropped, "{count}");
    }
}

/// Generic types that derive `Eq`: a pair that hold each other and of which
/// one has a field without it, and the same pair without that field.
const DERIVED: &str = "\
struct Raw<T> { x: T }
@derive(Eq)
struct Leaf<T> { x: T }
@derive(Eq)
struct Ping<T> { pong: Pong<T> | None, raw: Raw<T> }
@derive(Eq)
struct Pong<T> { ping: Ping<T> | None, leaf: Leaf<T> }
@derive(Eq)
struct Tick<T> { tock: Tock<T> | None, leaf: Leaf<T> }
@derive(Eq)
struct Tock<T> { tick: Tick<T> | None, leaf: Leaf<T> }
@derive(Eq)
struct Held<T> { raw: Raw<T> }
fn main() {}
";

/// The instance `name<int>`, and whether it has `Eq`. Nothing may be left of
/// finding that out.
fn has_eq(checker: &mut Checker<'_>, name: &str) -> (Option<Nominal>, bool) {
    let at = Span::new(typhoon_diag::FileId(0), 0, 1);
    let ty = checker.instantiate_class(name, vec![TypeId::INT], at);
    let has = checker.satisfies(ty, crate::traits::Builtin::Eq.id());
    assert!(checker.traits.satisfying.is_settled(), "{name}");
    (checker.types.nominal_of(ty), has)
}

#[test]
fn types_that_hold_each_other_lack_a_trait_together() {
    // `Pong` counts as implemented until the last field of `Ping` tells.
    for names in [["Ping", "Pong"], ["Pong", "Ping"]] {
        let mut diags = typhoon_diag::Diagnostics::new();
        let mut checker = collected(DERIVED, &mut diags);
        for name in names {
            assert!(!has_eq(&mut checker, name).1, "{name} in {names:?}");
        }
    }
}

#[test]
fn what_a_failed_check_assumed_is_forgotten() {
    let mut diags = typhoon_diag::Diagnostics::new();
    let mut checker = collected(DERIVED, &mut diags);
    for (name, expected) in [
        ("Ping", false),
        ("Tick", true),
        ("Pong", false),
        ("Tock", true),
        ("Held", false),
        ("Leaf", true),
        ("Ping", false),
    ] {
        assert_eq!(has_eq(&mut checker, name).1, expected, "{name}");
    }
}

#[test]
fn a_type_with_the_id_of_one_rolled_back_is_checked_anew() {
    let mut diags = typhoon_diag::Diagnostics::new();
    let mut checker = collected(DERIVED, &mut diags);
    let mut ids = Vec::new();
    for (name, expected) in [
        ("Leaf", true),
        ("Held", false),
        ("Tick", true),
        ("Ping", false),
    ] {
        let mark = checker.mark();
        let (id, has) = has_eq(&mut checker, name);
        assert_eq!(has, expected, "{name}");
        ids.push(id.expect("a struct"));
        checker.rollback(mark);
    }
    assert!(ids.iter().all(|id| *id == ids[0]), "{ids:?}");
}
