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
