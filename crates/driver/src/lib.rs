//! `typhoon-driver` — the compile → link → run pipeline behind the `typhoon` CLI.
//!
//! See `docs/DESIGN.md` §6.2 and §6.3. The driver owns the two steps that sit
//! after `typhoon-codegen`:
//!
//! ```text
//! source (.ty) --codegen--> text LLVM IR --clang -O2--> native binary
//! ```
//!
//! A program of several modules (RFC-0005) starts from its entry file:
//! [`compile_path`] loads every module it imports with `typhoon-loader`,
//! checks them together and hands the one checked program to the same
//! backends; [`compile_source`] compiles one in-memory file.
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
//! let artifact = compile_source("hello.ty", "fn main() {\n    print(\"hi\");\n}\n", &opts)?;
//! let output = run_binary(artifact.binary(), &[], b"", None)?;
//! assert_eq!(output.stdout, b"hi\n");
//! # Ok::<(), typhoon_driver::DriverError>(())
//! ```

pub(crate) mod deps;
mod link;
mod program;
pub mod toolchain;
pub mod wasm;

pub(crate) mod temp;

pub use program::{
    check_path, check_path_with_std_sources, compile_path, compile_path_in_memory,
    compile_path_to_ir, compile_path_to_ir_with_provider, compile_path_to_ir_with_std_sources,
    compile_path_to_wasm, compile_path_to_wasm_with_std_sources, compile_path_with_std_sources,
    dump_ast_path_with_provider, dump_hir_path_with_provider, dump_tokens_path_with_provider,
};
/// The file access [`compile_path_in_memory`] and
/// [`compile_path_to_ir_with_provider`] read a program through.
pub use typhoon_loader::{DirEntry, EntryKind, FsProvider, SourceProvider};

use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use link::ResolvedLinks;
use temp::TempDir;
use typhoon_std_sources::StdSources;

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

/// A program compiled as far as it goes in memory — loaded, checked, and
/// turned into LLVM IR and the `@link` inputs it needs, or into a wasm
/// module — with nothing written yet: no file, no scratch directory, no
/// `clang`.
///
/// [`compile_path_in_memory`] makes one and [`Compiled::write`] finishes it;
/// the two halves are [`compile_path`]. The CLI lifts its memory limit in
/// between, so that the limit never stops a build halfway through writing it
/// (DESIGN §6.4).
#[derive(Debug)]
pub struct Compiled {
    /// The entry file, as `clang` and the wasm package name it.
    name: String,
    opts: BuildOptions,
    code: Code,
}

/// What [`Compiled`] holds for its target.
#[derive(Debug)]
enum Code {
    /// LLVM IR, the `@link` inputs it needs, and how long producing them
    /// took, for `TYPHOON_TIMINGS`.
    Native {
        ir: String,
        links: ResolvedLinks,
        frontend: Duration,
    },
    /// A wasm module.
    Wasm(Vec<u8>),
}

impl Compiled {
    /// The second half of [`compile_path`]: links the executable with
    /// `clang`, or writes the wasm package, where the options it was compiled
    /// with say.
    ///
    /// # Errors
    ///
    /// [`DriverError::Link`] if `clang` fails, [`DriverError::Toolchain`] if
    /// part of the toolchain is missing, [`DriverError::InvalidOptLevel`] for
    /// `opt_level > 3`, [`DriverError::Io`] if a file cannot be written.
    pub fn write(self) -> Result<Artifact, DriverError> {
        match self.code {
            Code::Native {
                ir,
                links,
                frontend,
            } => build_native(&self.name, ir, &links, frontend, &self.opts),
            Code::Wasm(module) => package_wasm(&self.name, &module, &self.opts),
        }
    }
}

/// The result of running a compiled program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunOutput {
    /// Exit status; `128 + signal` when the process was killed by a signal.
    pub status: i32,
    /// Captured standard output, byte for byte.
    pub stdout: Vec<u8>,
    /// Captured standard error, byte for byte.
    pub stderr: Vec<u8>,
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
    compile_to_ir_with_std_sources(name, src, StdSources::production())
}

/// Like [`compile_to_ir`], with an explicit [`StdSources`] table for
/// integration tests (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// As [`compile_to_ir`].
#[doc(hidden)]
pub fn compile_to_ir_with_std_sources(
    name: &str,
    src: &str,
    std_sources: StdSources,
) -> Result<String, DriverError> {
    typhoon_codegen::compile_to_llvm_ir_with_std_sources(name, src, std_sources)
        .map_err(DriverError::Compile)
}

/// Compiles Typhoon source all the way to a native executable.
///
/// With `opts.output` unset the binary is placed in a scratch directory owned
/// by the returned [`Artifact`] and deleted when it is dropped.
///
/// Relative `@link("...")` file paths are resolved against `name`'s parent
/// directory when `name` includes one, and against the current working
/// directory otherwise (for example when `name` is a bare file name such as
/// `"main.ty"`). Use [`compile_path`] to compile a file on disk with relative
/// `@link` paths resolved against that file's directory.
///
/// # Errors
///
/// [`DriverError::Compile`] if the frontend rejects the program,
/// [`DriverError::Link`] if `clang` fails, [`DriverError::Toolchain`] if part
/// of the toolchain is missing.
pub fn compile_source(name: &str, src: &str, opts: &BuildOptions) -> Result<Artifact, DriverError> {
    compile_source_with_std_sources(name, src, opts, StdSources::production())
}

/// Like [`compile_source`], with an explicit [`StdSources`] table for
/// integration tests (RFC-0012 §4.9 #1).
///
/// # Errors
///
/// As [`compile_source`].
#[doc(hidden)]
pub fn compile_source_with_std_sources(
    name: &str,
    src: &str,
    opts: &BuildOptions,
    std_sources: StdSources,
) -> Result<Artifact, DriverError> {
    if opts.target == Target::Wasm {
        let module = wasm::compile_to_wasm_with_std_sources(name, src, std_sources)?;
        return package_wasm(name, &module, opts);
    }

    let frontend_start = Instant::now();
    let (program, sources) = program::check_source_with_sources(name, src, std_sources)?;
    let links = link::resolve_active_links(&program, &sources)?;
    let ir = typhoon_codegen::emit_program(&program);
    build_native(name, ir, &links, frontend_start.elapsed(), opts)
}

/// Links the IR of the program `name` into an executable, as
/// [`compile_source`] describes; `frontend_ir` is how long producing the IR
/// took, for `TYPHOON_TIMINGS`.
fn build_native(
    name: &str,
    ir: String,
    links: &ResolvedLinks,
    frontend_ir: Duration,
    opts: &BuildOptions,
) -> Result<Artifact, DriverError> {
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
    link_ll_with_inputs(&ir, &binary, opts, links)?;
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

/// Writes a WebAssembly package for the compiled program `name`: the
/// program, the runtime and a JS loader.
///
/// `opts.output` names the *directory* the three files go in; `None` uses a
/// scratch directory owned by the returned [`Artifact`].
fn package_wasm(name: &str, module: &[u8], opts: &BuildOptions) -> Result<Artifact, DriverError> {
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

    let package = wasm::write_package(&stem, module, &dir)?;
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
    link_ll_with_inputs(ll_text, output, opts, &ResolvedLinks::default())
}

fn link_ll_with_inputs(
    ll_text: &str,
    output: &Path,
    opts: &BuildOptions,
    links: &ResolvedLinks,
) -> Result<(), DriverError> {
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
    cmd.args(clang_compile_flags(opts.opt_level));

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
        // resets the input language so the C sources, objects and archives that
        // follow are handled by their file suffix (RFC-0007 §4.4 #3).
        cmd.args(["-x", "ir", "-", "-x", "none"]);
    }

    // Argument order is load-bearing for single-pass linkers (GNU ld):
    // user IR -> user C/archives/objects -> runtime archive -> libgc.a -> system libs.
    cmd.args(&links.files)
        .arg(&runtime)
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

    // RFC-0007 §4.5 #2: enforce single-binary dynamic dependencies on every build.
    deps::check_binary_deps(output, &links.labels)?;

    Ok(())
}

/// Base `clang` compilation flags: `-O<n>` plus `-Wno-override-module` (the
/// generated IR module carries no target triple so `clang` supplies the host's).
pub(crate) fn clang_compile_flags(opt_level: u8) -> [String; 2] {
    [format!("-O{opt_level}"), "-Wno-override-module".to_string()]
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

/// Environment configuration for [`run_binary_with_env`] (RFC-0010 §4.15 #2).
#[derive(Debug, Clone, Copy)]
pub enum RunEnv<'a> {
    /// Inherit the parent process's environment unchanged.
    Inherit,
    /// Clear the inherited environment and set only the given `(key, value)` pairs.
    Clear(&'a [(String, String)]),
}

/// Runs a compiled program with `args`, capturing its output.
///
/// `stdin` is piped to the program from a separate thread, so that a large
/// input cannot deadlock against its output, and `cwd`, when given, is its
/// working directory (RFC-0006 §4.12 #3).
///
/// # Errors
///
/// [`DriverError::Io`] when the process cannot be spawned or waited for, when
/// the thread that writes `stdin` cannot be started (the program is then
/// killed), or when writing `stdin` fails for any reason but the program
/// closing it early.
pub fn run_binary(
    path: &Path,
    args: &[String],
    stdin: &[u8],
    cwd: Option<&Path>,
) -> Result<RunOutput, DriverError> {
    run_binary_with_env(path, args, stdin, cwd, RunEnv::Inherit)
}

/// Runs a compiled program with `args`, `stdin`, optional `cwd`, and explicit
/// environment policy (`env`) (RFC-0010 §4.15 #2).
///
/// # Errors
///
/// Same as [`run_binary`].
pub fn run_binary_with_env(
    path: &Path,
    args: &[String],
    stdin: &[u8],
    cwd: Option<&Path>,
    env: RunEnv<'_>,
) -> Result<RunOutput, DriverError> {
    let mut command = Command::new(path);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = cwd {
        command.current_dir(dir);
    }
    if let RunEnv::Clear(vars) = env {
        command.env_clear();
        for (key, value) in vars {
            command.env(key, value);
        }
    }
    let mut child = command.spawn()?;
    let input = child.stdin.take();
    let out = std::thread::scope(|scope| {
        let feeder = std::thread::Builder::new()
            .name("run_binary stdin".to_owned())
            .spawn_scoped(scope, move || feed(input, stdin));
        let feeder = match feeder {
            Ok(feeder) => feeder,
            Err(err) => {
                // The failed spawn dropped the closure and closed the pipe.
                // Reap the program; the spawn error is the one to report.
                let _ = child.kill();
                let _ = child.wait();
                return Err(err);
            }
        };
        let out = child.wait_with_output();
        let fed = feeder
            .join()
            .unwrap_or_else(|_| Err(std::io::Error::other("the stdin thread panicked")));
        fed.and(out)
    })?;
    Ok(RunOutput {
        status: exit_status_code(&out.status),
        stdout: out.stdout,
        stderr: out.stderr,
    })
}

/// Writes all of `bytes` to a program's standard input, then closes it.
///
/// A program may exit without reading all of its input, so a broken pipe is
/// not an error of the run; any other write error is, since the program would
/// otherwise have run on part of its input as if it were all of it.
fn feed(input: Option<impl Write>, bytes: &[u8]) -> std::io::Result<()> {
    let Some(mut input) = input else {
        return Ok(());
    };
    match input.write_all(bytes) {
        Err(err) if err.kind() != std::io::ErrorKind::BrokenPipe => Err(err),
        _ => Ok(()),
    }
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
#[path = "lib_tests.rs"]
mod tests;
