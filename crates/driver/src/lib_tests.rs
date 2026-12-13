//! Unit tests of the driver pipeline: linking, timings and errors.

use super::*;

#[test]
fn default_options_are_o2() {
    let opts = BuildOptions::default();
    assert_eq!(opts.opt_level, 2);
    assert!(!opts.emit_ir);
    assert!(!opts.keep_temps);
    assert_eq!(opts.output, None);
    assert_eq!(opts.target, Target::Native);
}

#[test]
fn targets_round_trip_through_their_names() {
    for target in [Target::Native, Target::Wasm] {
        assert_eq!(target.as_str().parse::<Target>().unwrap(), target);
    }
    let err = "llvm".parse::<Target>().unwrap_err();
    assert!(err.contains("unknown target `llvm`"), "{err}");
    assert!(err.contains("`native` or `wasm`"), "{err}");
}

#[test]
fn a_wasm_build_writes_a_runnable_package() {
    if !wasm::is_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("typhoon-wasm-pkg-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let opts = BuildOptions {
        output: Some(dir.clone()),
        target: Target::Wasm,
        ..BuildOptions::default()
    };
    let artifact =
        compile_source("greet.ty", "fn main() {\n    print(\"hi\")\n}\n", &opts).unwrap();
    let package = artifact.wasm_package().expect("a wasm package");
    assert_eq!(package.program, dir.join("greet.wasm"));
    assert!(package.program.is_file());
    assert!(package.runtime.is_file());
    assert!(package.loader.is_file());
    assert!(package.readme.is_file());
    let program = std::fs::read(&package.program).unwrap();
    assert_eq!(&program[..4], b"\0asm");
    let loader = std::fs::read_to_string(&package.loader).unwrap();
    assert!(loader.contains("./greet.wasm"), "{loader}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compile_to_ir_produces_a_module() {
    let ir = compile_to_ir("x.ty", "fn main() {\n    print(1)\n}\n").unwrap();
    assert!(ir.contains("define i32 @main()"), "{ir}");
}

#[test]
fn compile_error_carries_frontend_diagnostics() {
    let err = compile_to_ir("x.ty", "fn main() {\n    print(nope)\n}\n").unwrap_err();
    assert!(matches!(err, DriverError::Compile(_)));
    assert_eq!(err.diagnostics().len(), 1);
    assert!(err.to_string().contains("cannot find value `nope`"));
}

#[test]
fn invalid_opt_level_is_rejected_before_spawning_clang() {
    let opts = BuildOptions {
        opt_level: 4,
        ..BuildOptions::default()
    };
    let err = link_ll("", Path::new("/nonexistent/out"), &opts).unwrap_err();
    assert!(matches!(err, DriverError::InvalidOptLevel(4)));
    assert!(err.to_string().contains("invalid optimisation level"));
}

#[test]
fn missing_clang_is_reported_with_a_fix() {
    let err = clang_not_found(Path::new("/no/such/clang"));
    let msg = err.to_string();
    assert!(matches!(err, DriverError::Toolchain(_)));
    assert!(msg.contains("/no/such/clang"), "{msg}");
    assert!(msg.contains("TYPHOON_CLANG"), "{msg}");
    assert!(msg.contains("brew install llvm"), "{msg}");
}

#[test]
fn link_error_displays_clang_output() {
    let err = DriverError::Link("error: expected type".into());
    assert!(err.to_string().contains("linking failed"));
    assert!(err.to_string().contains("expected type"));
}

#[test]
fn temp_dir_is_removed_on_drop() {
    let path = {
        let dir = TempDir::new("typhoon-test").unwrap();
        assert!(dir.path().is_dir());
        dir.path().to_path_buf()
    };
    assert!(!path.exists());
}

#[test]
fn temp_dir_can_be_kept() {
    let path = {
        let mut dir = TempDir::new("typhoon-test-keep").unwrap();
        dir.keep();
        dir.path().to_path_buf()
    };
    assert!(path.is_dir());
    std::fs::remove_dir_all(&path).unwrap();
}

#[test]
fn native_libs_are_known_for_this_platform() {
    let libs = toolchain::native_static_libs();
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        assert!(libs.contains(&"-lc"), "{libs:?}");
        assert!(libs.contains(&"-lm"), "{libs:?}");
    }
}

#[test]
fn timings_format_parsing_and_rendering() {
    assert_eq!(parse_timings_format(""), None);
    assert_eq!(parse_timings_format("0"), None);
    assert_eq!(parse_timings_format(" 0 "), None);
    assert_eq!(parse_timings_format("1"), Some(TimingsFormat::Text));
    assert_eq!(parse_timings_format("json"), Some(TimingsFormat::Json));
    assert_eq!(parse_timings_format("JSON"), Some(TimingsFormat::Json));

    let fe = Duration::from_micros(1_250);
    let cl = Duration::from_micros(42_500);
    let text = format_timings(TimingsFormat::Text, fe, cl, 0);
    assert_eq!(
        text,
        "timings: frontend_ir=1.25ms clang_link=42.50ms total=43.75ms (O0)"
    );
    let json = format_timings(TimingsFormat::Json, fe, cl, 2);
    assert_eq!(
        json,
        r#"{"frontend_ir_ms":1.250,"clang_link_ms":42.500,"total_ms":43.750,"opt_level":2}"#
    );
}

/// A writer that fails every write with `kind`.
struct FailingPipe(std::io::ErrorKind);

impl Write for FailingPipe {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        Err(self.0.into())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn feeding_stdin_tolerates_only_a_broken_pipe() {
    use std::io::ErrorKind;

    assert!(feed(Some(FailingPipe(ErrorKind::BrokenPipe)), b"input").is_ok());
    assert!(feed(None::<FailingPipe>, b"input").is_ok());
    let err = feed(Some(FailingPipe(ErrorKind::Other)), b"input").unwrap_err();
    assert_eq!(err.kind(), ErrorKind::Other);
}

#[test]
fn clang_flags_disable_fp_contraction() {
    let flags = clang_compile_flags(2);
    assert_eq!(flags[0], "-O2");
    assert!(
        flags.iter().any(|f| f == "-Wno-override-module"),
        "{flags:?}"
    );
    assert!(flags.iter().any(|f| f == "-ffp-contract=off"), "{flags:?}");
}
