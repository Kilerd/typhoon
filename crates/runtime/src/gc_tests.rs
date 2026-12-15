//! Unit tests for the `TYPHOON_GC_STRESS` syntax (DESIGN §5.1.1).

use super::Stress;

#[test]
fn stress_takes_a_period() {
    let stress = Stress::parse("16").expect("a period");
    assert_eq!(stress.every, 16);
    assert!(!stress.poison);
}

#[test]
fn stress_takes_a_period_and_poison() {
    let stress = Stress::parse("1,poison").expect("a period and poison");
    assert_eq!(stress.every, 1);
    assert!(stress.poison);
}

#[test]
fn stress_rejects_everything_else() {
    for bad in [
        "",
        "0",
        "0,poison",
        "-1",
        " 16",
        "16 ",
        "16,",
        "16,Poison",
        "16,poison,poison",
        "poison",
        "x",
    ] {
        assert_eq!(Stress::parse(bad), None, "{bad:?}");
    }
}
