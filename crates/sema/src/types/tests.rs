use super::*;

#[test]
fn builtin_ids_are_stable() {
    let types = TypeTable::new();
    assert_eq!(types.get(TypeId::ERROR), Type::Error);
    assert_eq!(types.get(TypeId::UNIT), Type::Unit);
    assert_eq!(types.get(TypeId::INT), Type::Int);
    assert_eq!(types.get(TypeId::FLOAT), Type::Float);
    assert_eq!(types.get(TypeId::BOOL), Type::Bool);
    assert_eq!(types.get(TypeId::STR), Type::Str);
    assert_eq!(types.get(TypeId::BYTES), Type::Bytes);
    assert_eq!(types.len(), 7);
    assert!(!types.is_empty());
}

#[test]
fn interning_is_idempotent() {
    let mut types = TypeTable::new();
    let before = types.len();
    assert_eq!(types.intern(Type::Bool), TypeId::BOOL);
    assert_eq!(types.intern(Type::Bool), TypeId::BOOL);
    assert_eq!(types.len(), before);
}

#[test]
fn names_match_the_source_spelling() {
    let types = TypeTable::new();
    assert_eq!(types.name(TypeId::INT), "int");
    assert_eq!(types.name(TypeId::FLOAT), "float");
    assert_eq!(types.name(TypeId::BOOL), "bool");
    assert_eq!(types.name(TypeId::STR), "str");
    assert_eq!(types.name(TypeId::BYTES), "bytes");
    assert_eq!(types.name(TypeId::UNIT), "None");
    assert_eq!(types.name(TypeId::ERROR), "{unknown}");
}

#[test]
fn ids_index_their_table() {
    assert_eq!(TypeId::INT.index(), 2);
    let mut types = TypeTable::default();
    assert_eq!(types.intern(Type::Str).index(), 5);
    assert_eq!(types.intern(Type::Bytes).index(), 6);
}

#[test]
fn lists_and_tuples_intern_structurally() {
    let mut types = TypeTable::new();
    let a = types.list_of(TypeId::INT);
    let b = types.list_of(TypeId::INT);
    assert_eq!(a, b);
    let nested = types.list_of(a);
    assert_eq!(types.name(nested), "list<list<int>>");
    assert_eq!(types.as_list(nested), Some(a));
    assert_eq!(types.as_list(TypeId::INT), None);

    let t1 = types.tuple_of(&[TypeId::INT, TypeId::STR]);
    let t2 = types.tuple_of(&[TypeId::INT, TypeId::STR]);
    let t3 = types.tuple_of(&[TypeId::STR, TypeId::INT]);
    assert_eq!(t1, t2);
    assert_ne!(t1, t3);
    assert_eq!(types.name(t3), "tuple<str, int>");
    assert_eq!(types.as_tuple(t1), Some(&[TypeId::INT, TypeId::STR][..]));
}

#[test]
#[should_panic(expected = "zero-length tuple")]
fn the_empty_tuple_is_rejected() {
    TypeTable::new().tuple_of(&[]);
}

#[test]
fn classes_may_refer_to_themselves() {
    let mut types = TypeTable::new();
    let (node, node_ty) = types.declare_class("Node");
    let optional = types.optional_ty(node);
    types.set_fields(
        node,
        vec![
            FieldInfo {
                name: "value".to_string(),
                ty: TypeId::INT,
            },
            FieldInfo {
                name: "next".to_string(),
                ty: optional,
            },
        ],
    );
    types.freeze_layouts();
    assert_eq!(types.name(node_ty), "Node");
    assert_eq!(types.name(optional), "Node | None");
    assert_eq!(types.field_index(node, "next"), Some(1));
    assert_eq!(types.field_index(node, "missing"), None);
    assert!(types.class(node).has_pointers);
    assert_eq!(types.class_of(optional), Some(node));
    assert_eq!(types.class_of(TypeId::INT), None);
    assert_eq!(types.classes().len(), 1);
    assert_eq!(types.class_ty(node), node_ty);
}

#[test]
fn pointer_freedom_follows_the_members() {
    let mut types = TypeTable::new();
    assert!(types.is_pointer_free(TypeId::INT));
    assert!(types.is_pointer_free(TypeId::BOOL));
    assert!(!types.is_pointer_free(TypeId::STR));
    let ints = types.list_of(TypeId::INT);
    assert!(!types.is_pointer_free(ints));
    let scalars = types.tuple_of(&[TypeId::INT, TypeId::FLOAT]);
    assert!(types.is_pointer_free(scalars));
    let with_str = types.tuple_of(&[TypeId::INT, TypeId::STR]);
    assert!(!types.is_pointer_free(with_str));

    let (point, point_ty) = types.declare_class("Point");
    types.set_fields(
        point,
        vec![FieldInfo {
            name: "x".to_string(),
            ty: TypeId::FLOAT,
        }],
    );
    assert!(!types.class(point).has_pointers);
    assert!(!types.is_pointer_free(point_ty));
    assert!(types.is_reference(point_ty));
    assert!(!types.is_reference(TypeId::INT));
}

#[test]
fn optionals_of_every_type() {
    let mut types = TypeTable::new();
    let int_opt = types.optional_of(TypeId::INT);
    assert_eq!(types.name(int_opt), "int | None");
    assert_eq!(types.as_optional(int_opt), Some(TypeId::INT));
    assert_eq!(types.as_optional(TypeId::INT), None);
    // `T | None | None` is `T | None`.
    assert_eq!(types.optional_of(int_opt), int_opt);

    // Value types carry a tag; references use the null niche.
    assert!(types.is_tagged_optional(int_opt));
    assert!(!types.is_reference(int_opt));
    assert!(types.is_pointer_free(int_opt));
    let str_opt = types.optional_of(TypeId::STR);
    assert!(!types.is_tagged_optional(str_opt));
    assert!(types.is_reference(str_opt));
    assert!(!types.is_pointer_free(str_opt));
    let pair = types.tuple_of(&[TypeId::INT, TypeId::STR]);
    let pair_opt = types.optional_of(pair);
    assert_eq!(types.name(pair_opt), "tuple<int, str> | None");
    assert!(types.is_tagged_optional(pair_opt));
    assert!(!types.is_pointer_free(pair_opt));

    // Printable exactly when the payload is; a class is not.
    assert!(types.is_printable(int_opt));
    assert!(types.is_printable(str_opt));
    let (point, point_ty) = types.declare_class("Point");
    types.set_fields(point, vec![]);
    let point_opt = types.optional_of(point_ty);
    assert_eq!(point_opt, types.optional_ty(point));
    assert!(!types.is_printable(point_opt));
    assert!(!types.is_tagged_optional(point_opt));
    assert_eq!(types.class_of(point_opt), Some(point));
    assert_eq!(types.class_of(int_opt), None);
}

#[test]
#[should_panic(expected = "`None | None` is not a type")]
fn none_cannot_be_optional() {
    TypeTable::new().optional_of(TypeId::UNIT);
}

#[test]
fn printability_stops_at_class_instances() {
    let mut types = TypeTable::new();
    assert!(types.is_printable(TypeId::STR));
    assert!(!types.is_printable(TypeId::UNIT));
    let strs = types.list_of(TypeId::STR);
    assert!(types.is_printable(strs));

    let (point, point_ty) = types.declare_class("Point");
    types.set_fields(point, vec![]);
    assert!(!types.is_printable(point_ty));
    let points = types.list_of(point_ty);
    assert!(!types.is_printable(points));
    let pair = types.tuple_of(&[TypeId::INT, point_ty]);
    assert!(!types.is_printable(pair));
}

#[test]
fn dicts_and_sets_describe_their_keys() {
    let mut types = TypeTable::new();
    let counts = types.dict_of(TypeId::STR, TypeId::INT);
    assert_eq!(types.name(counts), "dict<str, int>");
    assert_eq!(types.as_dict(counts), Some((TypeId::STR, TypeId::INT)));
    let seen = types.set_of(TypeId::INT);
    assert_eq!(types.name(seen), "set<int>");
    assert_eq!(types.as_set(seen), Some(TypeId::INT));
    assert!(types.is_reference(counts) && !types.is_pointer_free(seen));
    assert!(types.is_printable(counts));

    assert!(types.is_hashable(TypeId::BOOL));
    assert!(!types.is_hashable(TypeId::FLOAT));
    assert!(types.is_sortable(TypeId::FLOAT));
    let key = types.tuple_of(&[TypeId::STR, TypeId::BOOL, TypeId::INT]);
    assert_eq!(types.key_desc(key), Some(0x134));
    let nested = types.tuple_of(&[key, TypeId::INT]);
    assert_eq!(types.key_desc(nested), None);
    assert!(!types.is_hashable(counts));
    assert_eq!(type_name(Type::Dict(TypeId::INT, TypeId::INT)), "dict");
    assert_eq!(type_name(Type::Set(TypeId::INT)), "set");
}

#[test]
fn scalar_names_are_available_without_a_table() {
    assert_eq!(type_name(Type::Int), "int");
    assert_eq!(type_name(Type::List(TypeId::INT)), "list");
    assert_eq!(type_name(Type::Struct(StructId(0))), "struct");
    assert_eq!(type_name(Type::Optional(TypeId::INT)), "optional");
    assert_eq!(type_name(Type::Tuple(TupleId(0))), "tuple");
    assert_eq!(TupleId(3).index(), 3);
    assert_eq!(StructId(2).index(), 2);
}
