use super::*;

#[test]
fn every_variant_is_listed_once() {
    let mut names: Vec<&str> = Rt::ALL.iter().map(|r| r.name()).collect();
    let count = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), count, "duplicate runtime name");
    assert_eq!(count, Rt::ALL.len());
}

#[test]
fn names_are_the_c_abi_symbols() {
    // Every import must be a `ty_*` symbol the runtime exports; a typo
    // here would only show up as a failed instantiation.
    for rt in Rt::ALL {
        assert!(rt.name().starts_with("ty_"), "{}", rt.name());
    }
    assert_eq!(Rt::AllocAtomic.name(), "ty_alloc_atomic");
    assert_eq!(Rt::ListInsertSlot.signature().0.len(), 4);
}

#[test]
fn pointer_arguments_are_i32() {
    // `ty_print_str(ptr, len)` takes two wasm32 pointers-sized values.
    assert_eq!(Rt::PrintStr.signature(), (&[I, I][..], &[][..]));
    // `ty_alloc(size) -> ptr`.
    assert_eq!(Rt::Alloc.signature(), (&[I][..], &[I][..]));
    // `ty_str_char_at(str, byte_offset: i64) -> str`.
    assert_eq!(Rt::StrCharAt.signature(), (&[I, L][..], &[I][..]));
}
