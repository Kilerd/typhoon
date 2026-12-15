//! The GC pressure mode switch of the native runtime (DESIGN §5.1.1) as the
//! harness passes it on: a native case gets the harness's own
//! `TYPHOON_GC_STRESS` unless its `# env:` sets the variable (to anything,
//! the empty string included), and a wasm case gets only its `# env:`
//! variables, as the wasm runtime has no collector.

use std::env::VarError;
use std::ffi::OsString;

use libtest_mimic::{Failed, Trial};

/// The switch.
const GC_STRESS: &str = "TYPHOON_GC_STRESS";

/// The environment a native case runs in: its `# env:` variables `vars`,
/// plus the harness's [`GC_STRESS`] when the case does not set it. A harness
/// value that is not UTF-8 fails the case: dropping it would run the case
/// unstressed while the harness asked for pressure.
pub(crate) fn native_env(vars: &[(String, String)]) -> Result<Vec<(String, String)>, Failed> {
    with_harness_value(vars, std::env::var(GC_STRESS))
}

/// [`native_env`] with the harness's value given as `harness`.
fn with_harness_value(
    vars: &[(String, String)],
    harness: Result<String, VarError>,
) -> Result<Vec<(String, String)>, Failed> {
    let mut env = vars.to_vec();
    if env.iter().any(|(name, _)| name == GC_STRESS) {
        return Ok(env);
    }
    match harness {
        Ok(value) => env.push((GC_STRESS.to_string(), value)),
        Err(VarError::NotPresent) => {}
        Err(VarError::NotUnicode(raw)) => {
            return Err(Failed::from(format!(
                "{GC_STRESS} is {raw:?}, which is not UTF-8, so the case cannot run under it"
            )));
        }
    }
    Ok(env)
}

/// Registers the meta-test of the pass-through.
pub(crate) fn trials() -> Vec<Trial> {
    vec![Trial::test("harness/gc_stress_env", pass_through_check).with_kind("golden")]
}

/// The case's own setting wins, the empty string included, even over a
/// value that is not UTF-8; otherwise the harness's value is added as it is,
/// left out when unset, and a value that is not UTF-8 fails the case.
fn pass_through_check() -> Result<(), Failed> {
    let pair = |value: &str| (GC_STRESS.to_string(), value.to_string());
    let other = ("OTHER".to_string(), "1".to_string());
    let not_utf8 = || Err(VarError::NotUnicode(OsString::from("\u{fffd}")));
    let checks = [
        (vec![pair("")], not_utf8(), Some(vec![pair("")])),
        (
            vec![pair("4")],
            Ok("16,poison".to_string()),
            Some(vec![pair("4")]),
        ),
        (
            vec![other.clone()],
            Ok("16,poison".to_string()),
            Some(vec![other.clone(), pair("16,poison")]),
        ),
        (vec![], Ok(String::new()), Some(vec![pair("")])),
        (
            vec![other.clone()],
            Err(VarError::NotPresent),
            Some(vec![other.clone()]),
        ),
        (vec![other], not_utf8(), None),
    ];
    for (vars, harness, expected) in checks {
        let got = with_harness_value(&vars, harness.clone()).ok();
        if got != expected {
            return Err(Failed::from(format!(
                "case {vars:?} with harness {harness:?}: expected {expected:?}, got {got:?}"
            )));
        }
    }
    Ok(())
}
