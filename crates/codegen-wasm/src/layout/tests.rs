use super::*;

fn table() -> TypeTable {
    TypeTable::new()
}

#[test]
fn scalars_have_c_sizes() {
    let types = table();
    let layout = Layout::new(&types);
    assert_eq!(layout.size_of(TypeId::INT), 8);
    assert_eq!(layout.size_of(TypeId::FLOAT), 8);
    assert_eq!(layout.size_of(TypeId::BOOL), 1);
    assert_eq!(layout.align_of(TypeId::BOOL), 1);
    assert_eq!(layout.size_of(TypeId::STR), PTR_SIZE);
    assert_eq!(layout.align_of(TypeId::STR), PTR_SIZE);
    assert_eq!(layout.size_of(TypeId::UNIT), 0);
}

#[test]
fn a_pointer_is_four_bytes_here_and_eight_natively() {
    let mut types = table();
    let list = types.list_of(TypeId::INT);
    let layout = Layout::new(&types);
    assert_eq!(layout.size_of(list), 4);
    // The header itself is not affected: its two lengths are `i64`s.
    assert_eq!(LIST_DATA_OFFSET, 16);
    assert_eq!(STR_HEADER, 16);
}

#[test]
fn struct_layout_pads_to_alignment() {
    let mut types = table();
    // { bool, int } => bool at 0, int at 8, size 16.
    let pair = types.tuple_of(&[TypeId::BOOL, TypeId::INT]);
    let layout = Layout::new(&types);
    assert_eq!(layout.field_offsets(&[TypeId::BOOL, TypeId::INT]), [0, 8]);
    assert_eq!(layout.size_of(pair), 16);

    // { bool, str } => bool at 0, pointer at 4, size 8 on wasm32.
    let mixed = types.tuple_of(&[TypeId::BOOL, TypeId::STR]);
    let layout = Layout::new(&types);
    assert_eq!(layout.field_offsets(&[TypeId::BOOL, TypeId::STR]), [0, 4]);
    assert_eq!(layout.size_of(mixed), 8);

    // { bool, bool, bool } => three bytes, no padding at all.
    let flags = types.tuple_of(&[TypeId::BOOL, TypeId::BOOL, TypeId::BOOL]);
    let layout = Layout::new(&types);
    assert_eq!(layout.size_of(flags), 3);
}

#[test]
fn nested_tuples_are_flattened_by_the_c_rules() {
    let mut types = table();
    let inner = types.tuple_of(&[TypeId::INT, TypeId::BOOL]); // size 16
    let outer = types.tuple_of(&[TypeId::BOOL, inner]);
    let layout = Layout::new(&types);
    assert_eq!(layout.size_of(inner), 16);
    assert_eq!(layout.field_offsets(&[TypeId::BOOL, inner]), [0, 8]);
    assert_eq!(layout.size_of(outer), 24);
}

#[test]
fn an_empty_class_still_occupies_a_byte() {
    let mut types = table();
    let (class, _) = types.declare_class("Empty");
    types.set_fields(class, Vec::new());
    let layout = Layout::new(&types);
    assert_eq!(layout.class_size(class), 1);
    assert!(layout.class_offsets(class).is_empty());
}
