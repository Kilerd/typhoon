//! `typhoon-driver` — the compile → link → run pipeline behind the `typhoon` CLI.
//!
//! See `docs/DESIGN.md` §6.2 and §6.3. The driver owns the two steps that sit
//! after `typhoon-codegen`:
//!
//! ```text
//! source (.ty) --codegen--> text LLVM IR --clang -O2--> native binary
//! ```
//!
//! and, for [`Target::Wasm`] (DESIGN §6.2.1):
//!
//! ```text
//! source (.ty) --codegen-wasm--> a wasm module + the embedded wasm runtime
//!                                + a JS loader, written to a directory
//! ```
//!
//! It is a library so that the golden test harness can drive exactly the same
//! pipeline the CLI does.
//!
//! # Environment overrides
//!
//! See [`toolchain`] for `TYPHOON_CLANG`, `TYPHOON_RUNTIME_LIB` and
//! `TYPHOON_GC_LIB_DIR`. Set `TYPHOON_TIMINGS=1` (or `TYPHOON_TIMINGS=json`)
//! to print per-phase compile timings to stderr.
//!
//! # Example
//!
//! ```no_run
//! use typhoon_driver::{BuildOptions, compile_source, run_binary};
//!
//! let opts = BuildOptions::default();
//! let artifact = compile_source("hello.ty", "fn main() {\n    print(\"hi\")\n}\n", &opts)?;
//! let output = run_binary(artifact.binary(), &[])?;
//! assert_eq!(output.stdout, "hi\n");
//! # Ok::<(), typhoon_driver::DriverError>(())
//! ```

pub mod toolchain;
pub mod wasm;

pub(crate) mod temp;

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use temp::TempDir;

/// What a build produces (DESIGN §6.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Target {
    /// A native executable, through textual LLVM IR and `clang`.
    #[default]
    Native,
    /// A WebAssembly build: the program, the wasm runtime and a JS loader,
    /// written into a directory.
    Wasm,
}

impl Target {
    /// The spelling accepted by `typhoon build --target`.
    pub fn as_str(self) -> &'static str {
        match self {
            Target::Native => "native",
            Target::Wasm => "wasm",
        }
    }
}

impl std::str::FromStr for Target {
    type Err = String;

    fn from_str(text: &str) -> Result<Target, String> {
        match text {
            "native" => Ok(Target::Native),
            "wasm" => Ok(Target::Wasm),
            other => Err(format!(
                "unknown target `{other}`: expected `native` or `wasm`"
            )),
        }
    }
}

/// How to build a Typhoon program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuildOptions {
    /// `clang` optimisation level, 0 to 3. Defaults to 2 (DESIGN §6.2).
    pub opt_level: u8,
    /// Keep the generated LLVM IR in [`Artifact::ir`].
    pub emit_ir: bool,
    /// Leave the intermediate `.ll` file and scratch directory on disk.
    pub keep_temps: bool,
    /// Where to write the executable — or, for [`Target::Wasm`], the directory
    /// the build's files go in. `None` means a scratch directory owned by the
    /// returned [`Artifact`].
    pub output: Option<PathBuf>,
    /// What to build.
    pub target: Target,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            opt_level: 2,
            emit_ir: false,
            keep_temps: false,
            output: None,
            target: Target::Native,
        }
    }
}

/// A successfully built program.
#[derive(Debug)]
pub struct Artifact {
    binary: PathBuf,
    ir: Option<String>,
    package: Option<wasm::WasmPackage>,
    /// Kept alive so that a scratch-directory binary outlives this value, and
    /// is deleted with it.
    _scratch: Option<TempDir>,
}

impl Artifact {
    /// Path of the linked executable.
    pub fn binary(&self) -> &Path {
        &self.binary
    }

    /// The textual LLVM IR, present when [`BuildOptions::emit_ir`] was set.
    pub fn ir(&self) -> Option<&str> {
        self.ir.as_deref()
    }

    /// The files of a [`Target::Wasm`] build.
    pub fn wasm_package(&self) -> Option<&wasm::WasmPackage> {
        self.package.as_ref()
    }
}

/// The result of running a compiled program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    /// Exit status; `128 + signal` when the process was killed by a signal.
    pub status: i32,
    /// Captured standard output, lossily decoded as UTF-8.
    pub stdout: String,
    /// Captured standard error, lossily decoded as UTF-8.
    pub stderr: String,
}

/// Everything that can go wrong between a `.ty` file and a running binary.
#[derive(Debug)]
pub enum DriverError {
    /// The frontend rejected the program; carries the rendered diagnostics.
    Compile(Vec<String>),
    /// `clang` failed; carries its combined output.
    Link(String),
    /// A required external tool or library could not be found.
    Toolchain(String),
    /// `opt_level` was outside `0..=3`.
    InvalidOptLevel(u8),
    /// A filesystem or process-spawn failure.
    Io(std::io::Error),
}

impl DriverError {
    /// The rendered diagnostics of a [`DriverError::Compile`], if any.
    pub fn diagnostics(&self) -> &[String] {
        match self {
            DriverError::Compile(diags) => diags,
            _ => &[],
        }
    }
}

impl fmt::Display for DriverError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DriverError::Compile(diags) => {
                for (i, d) in diags.iter().enumerate() {
                    if i > 0 {
                        writeln!(f)?;
                    }
                    write!(f, "{d}")?;
                }
                Ok(())
            }
            DriverError::Link(message) => write!(f, "linking failed:\n{message}"),
            DriverError::Toolchain(message) => write!(f, "{message}"),
            DriverError::InvalidOptLevel(level) => {
                write!(
                    f,
                    "invalid optimisation level `{level}`: expected 0, 1, 2 or 3"
                )
            }
            DriverError::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for DriverError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            DriverError::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<std::io::Error> for DriverError {
    fn from(err: std::io::Error) -> Self {
        DriverError::Io(err)
    }
}

/// Compiles Typhoon source to LLVM IR.
///
/// This is a thin wrapper over [`typhoon_codegen::compile_to_llvm_ir`] that
/// turns the diagnostics into a [`DriverError`].
///
/// # Errors
///
/// [`DriverError::Compile`] with the rendered diagnostics.
pub fn compile_to_ir(name: &str, src: &str) -> Result<String, DriverError> {
    typhoon_codegen::compile_to_llvm_ir(name, src).map_err(DriverError::Compile)
}

/// Compiles Typhoon source all the way to a native executable.
///
/// With `opts.output` unset the binary is placed in a scratch directory owned
/// by the returned [`Artifact`] and deleted when it is dropped.
///
/// # Errors
///
/// [`DriverError::Compile`] if the frontend rejects the program,
/// [`DriverError::Link`] if `clang` fails, [`DriverError::Toolchain`] if part
/// of the toolchain is missing.
pub fn compile_source(name: &str, src: &str, opts: &BuildOptions) -> Result<Artifact, DriverError> {
    if opts.target == Target::Wasm {
        return compile_source_wasm(name, src, opts);
    }

    let frontend_start = Instant::now();
    let ir = compile_to_ir(name, src)?;
    let frontend_ir = frontend_start.elapsed();

    let (binary, scratch) = match &opts.output {
        Some(path) => (path.clone(), None),
        None => {
            let mut scratch = TempDir::new("typhoon-build")?;
            if opts.keep_temps {
                scratch.keep();
            }
            let stem = Path::new(name)
                .file_stem()
                .map_or_else(|| "a.out".to_string(), |s| s.to_string_lossy().into_owned());
            (scratch.path().join(stem), Some(scratch))
        }
    };

    let link_start = Instant::now();
    link_ll(&ir, &binary, opts)?;
    let clang_link = link_start.elapsed();

    if let Some(format) = timings_format() {
        eprintln!(
            "{}",
            format_timings(format, frontend_ir, clang_link, opts.opt_level)
        );
    }

    Ok(Artifact {
        binary,
        ir: opts.emit_ir.then_some(ir),
        package: None,
        _scratch: scratch,
    })
}

/// Builds a WebAssembly package: the program, the runtime and a JS loader.
///
/// `opts.output` names the *directory* the three files go in; `None` uses a
/// scratch directory owned by the returned [`Artifact`].
fn compile_source_wasm(
    name: &str,
    src: &str,
    opts: &BuildOptions,
) -> Result<Artifact, DriverError> {
    let module = wasm::compile_to_wasm(name, src)?;
    let stem = Path::new(name).file_stem().map_or_else(
        || "program".to_string(),
        |s| s.to_string_lossy().into_owned(),
    );

    let (dir, scratch) = match &opts.output {
        Some(path) => (path.clone(), None),
        None => {
            let mut scratch = TempDir::new("typhoon-wasm")?;
            if opts.keep_temps {
                scratch.keep();
            }
            (scratch.path().to_path_buf(), Some(scratch))
        }
    };

    let package = wasm::write_package(&stem, &module, &dir)?;
    Ok(Artifact {
        binary: package.program.clone(),
        ir: None,
        package: Some(package),
        _scratch: scratch,
    })
}

/// Optimises and links textual LLVM IR into the executable at `output`.
///
/// Runs
///
/// ```sh
/// clang -O<n> -Wno-override-module -x ir - -x none libtyphoon_runtime.a \
///     <gcdir>/libgc.a <native libs> -o <output>
/// ```
///
/// When [`BuildOptions::keep_temps`] is set, the IR is written to
/// `<output>.ll` and passed on the command line instead of stdin.
///
/// # Errors
///
/// [`DriverError::Link`] carrying `clang`'s own diagnostics when it fails,
/// [`DriverError::Toolchain`] when `clang`, the runtime archive or static
/// Boehm GC (`libgc.a`) cannot be found, [`DriverError::InvalidOptLevel`] for
/// `opt_level > 3`.
pub fn link_ll(ll_text: &str, output: &Path, opts: &BuildOptions) -> Result<(), DriverError> {
    if opts.opt_level > 3 {
        return Err(DriverError::InvalidOptLevel(opts.opt_level));
    }

    let runtime = toolchain::runtime_lib()?;
    let gc_lib = toolchain::gc_static_lib()?;
    let clang = toolchain::clang();

    if let Some(parent) = output.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }

    let mut cmd = Command::new(&clang);
    cmd.arg(format!("-O{}", opts.opt_level))
        // The generated module carries no target triple, so clang supplies the
        // host's; that is intended and must not warn.
        .arg("-Wno-override-module");

    if opts.keep_temps {
        let ll_path = output.with_extension("ll");
        if let Some(parent) = ll_path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&ll_path, ll_text)?;
        cmd.arg(&ll_path);
    } else {
        // Feed LLVM IR over stdin to avoid temporary file churn; `-x none`
        // resets the input language so the archives that follow are linked as
        // static libraries rather than parsed as IR.
        cmd.args(["-x", "ir", "-", "-x", "none"]);
    }

    // Argument order is load-bearing for single-pass linkers (GNU ld):
    // user IR -> runtime archive (calls GC_*) -> libgc.a -> system libs.
    cmd.arg(&runtime)
        .arg(&gc_lib)
        .args(toolchain::native_static_libs())
        .arg("-o")
        .arg(output);

    let out = if opts.keep_temps {
        run_clang_command(&mut cmd, &clang)?
    } else {
        run_clang_with_stdin(&mut cmd, &clang, ll_text.as_bytes())?
    };

    if !out.status.success() {
        let mut message = String::new();
        message.push_str(&String::from_utf8_lossy(&out.stderr));
        message.push_str(&String::from_utf8_lossy(&out.stdout));
        if message.trim().is_empty() {
            message = format!("`{}` exited with {}", clang.display(), out.status);
        }
        return Err(DriverError::Link(message));
    }

    Ok(())
}

fn run_clang_command(cmd: &mut Command, clang: &Path) -> Result<Output, DriverError> {
    cmd.output().map_err(|err| map_clang_spawn_err(err, clang))
}

fn run_clang_with_stdin(cmd: &mut Command, clang: &Path, ir: &[u8]) -> Result<Output, DriverError> {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| map_clang_spawn_err(err, clang))?;

    let Some(mut stdin) = child.stdin.take() else {
        return Err(DriverError::Io(std::io::Error::other(
            "clang stdin was not captured",
        )));
    };

    // Write IR on a scoped thread while the main thread drains stdout/stderr
    // via `wait_with_output`, preventing pipe deadlocks on large modules.
    let (write_res, output_res) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || -> std::io::Result<()> {
            stdin.write_all(ir)?;
            drop(stdin);
            Ok(())
        });
        let output_res = child.wait_with_output();
        let write_res = match writer.join() {
            Ok(res) => res,
            Err(_) => Err(std::io::Error::other("IR stdin writer thread panicked")),
        };
        (write_res, output_res)
    });

    let output = output_res?;
    // If clang exited with an error after closing stdin early, surface clang's
    // own diagnostics rather than a generic BrokenPipe error.
    if let Err(err) = write_res
        && (output.status.success() || err.kind() != std::io::ErrorKind::BrokenPipe)
    {
        return Err(DriverError::Io(err));
    }
    Ok(output)
}

fn map_clang_spawn_err(err: std::io::Error, clang: &Path) -> DriverError {
    if err.kind() == std::io::ErrorKind::NotFound {
        clang_not_found(clang)
    } else {
        DriverError::Io(err)
    }
}

/// Output format selected by the `TYPHOON_TIMINGS` environment variable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimingsFormat {
    Text,
    Json,
}

fn timings_format() -> Option<TimingsFormat> {
    let value = std::env::var("TYPHOON_TIMINGS").ok()?;
    parse_timings_format(&value)
}

fn parse_timings_format(raw: &str) -> Option<TimingsFormat> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "0" {
        return None;
    }
    if trimmed.eq_ignore_ascii_case("json") {
        Some(TimingsFormat::Json)
    } else {
        Some(TimingsFormat::Text)
    }
}

fn format_timings(
    format: TimingsFormat,
    frontend_ir: Duration,
    clang_link: Duration,
    opt_level: u8,
) -> String {
    let frontend_ms = frontend_ir.as_secs_f64() * 1_000.0;
    let clang_ms = clang_link.as_secs_f64() * 1_000.0;
    let total_ms = frontend_ms + clang_ms;
    match format {
        TimingsFormat::Text => format!(
            "timings: frontend_ir={frontend_ms:.2}ms clang_link={clang_ms:.2}ms \
             total={total_ms:.2}ms (O{opt_level})"
        ),
        TimingsFormat::Json => format!(
            "{{\"frontend_ir_ms\":{frontend_ms:.3},\"clang_link_ms\":{clang_ms:.3},\
             \"total_ms\":{total_ms:.3},\"opt_level\":{opt_level}}}"
        ),
    }
}

/// The actionable error reported when the C compiler cannot be spawned.
fn clang_not_found(clang: &Path) -> DriverError {
    DriverError::Toolchain(format!(
        "cannot run the C compiler `{}`\n\
         help: install clang (`brew install llvm` / `apt-get install clang`), \
         or set TYPHOON_CLANG to its path",
        clang.display()
    ))
}

/// Runs a compiled program, capturing its output.
///
/// # Errors
///
/// [`DriverError::Io`] when the process cannot be spawned.
pub fn run_binary(path: &Path, args: &[String]) -> Result<RunOutput, DriverError> {
    let out = Command::new(path).args(args).output()?;
    Ok(RunOutput {
        status: exit_status_code(&out.status),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// Normalises an exit status to an integer, mapping signals to `128 + signal`
/// the way a POSIX shell does.
fn exit_status_code(status: &std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    -1
}

#[cfg(test)]
mod tests {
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
}
