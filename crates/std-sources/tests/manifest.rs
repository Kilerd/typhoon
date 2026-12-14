//! Manifest invariants for `typhoon-std-sources` (RFC-0012 §4.1).

use typhoon_std_sources::{STD_SOURCE_MODULES, StdSources, Targets};

#[test]
fn production_table_matches_const_and_starts_empty() {
    let prod = StdSources::production();
    assert_eq!(prod.0, STD_SOURCE_MODULES);
    assert!(prod.0.is_empty());
    assert_ne!(Targets::Both, Targets::NativeOnly);
}
