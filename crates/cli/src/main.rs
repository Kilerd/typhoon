//! `typhoon` — the compiler's command line interface (DESIGN section 6.1).
//!
//! ```text
//! typhoon build <file> [-o OUT] [-O 0..3] [--target native|wasm] [--emit-ir] [--keep-temps]
//! typhoon run   <file> [-- ARGS...]
//! typhoon emit-ir <file> [-o OUT]
//! typhoon check <file>
//! ```
//!
//! `<file>` is the entry file of the program: every module it imports is
//! loaded from the directory it is in (RFC-0005 §4.2 #1).
//!
//! `--target wasm` (DESIGN §6.2.1) writes a directory rather than an
//! executable: the compiled program, the Typhoon runtime as a second wasm
//! module, an ES-module loader that runs them under Node or in a browser, and a
//! `README.txt` saying how.
//!
//! Exit codes: `0` success, `1` compile or link error (diagnostics on stderr),
//! or, on Unix, a compilation that would cross the memory limit
//! (DESIGN §6.4), `2` usage error (bad flags, or an input file that cannot be
//! read).

mod memory;
mod run;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use typhoon_driver::{
    BuildOptions, DriverError, Target, compile_path_in_memory, compile_path_to_ir_with_provider,
    dump_ast_path_with_provider, dump_hir_path_with_provider, dump_tokens_path_with_provider,
};

use memory::{Limit, MeteredFs};

/// Exit code for a compile/link failure, and fallback in `run` for a
/// non-representable child exit status.
pub(crate) const EXIT_ERROR: u8 = 1;
/// Exit code for a usage error, matching clap's own convention.
const EXIT_USAGE: u8 = 2;

#[derive(Debug, Parser)]
#[command(
    name = "typhoon",
    version,
    about = "The Typhoon compiler: Python-flavoured syntax, static types, native binaries",
    long_about = None,
    after_help = "Environment:\n  \
        TYPHOON_MEMORY_LIMIT  The most memory compiling may take, on Unix: a positive whole \
        number of MiB, or `off` for no limit [default: grows with the size of the program]",
)]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Compile a Typhoon source file to a native executable or a wasm build.
    Build {
        /// The `.ty` file to compile.
        file: PathBuf,
        /// Where to write the executable — or, with `--target wasm`, the
        /// directory the build goes in (defaults to the source file's stem,
        /// plus `-wasm` for a wasm build).
        #[arg(short = 'o', long = "output", value_name = "OUT")]
        output: Option<PathBuf>,
        /// What to build: a native executable, or a WebAssembly package that
        /// runs under Node and in browsers.
        #[arg(long, value_name = "TARGET", default_value = "native")]
        target: String,
        /// Optimisation level passed to clang.
        #[arg(
            short = 'O',
            value_name = "LEVEL",
            default_value_t = 2,
            value_parser = clap::value_parser!(u8).range(0..=3),
        )]
        opt_level: u8,
        /// Also write the generated LLVM IR next to the executable.
        #[arg(long)]
        emit_ir: bool,
        /// Keep the intermediate `.ll` file.
        #[arg(long)]
        keep_temps: bool,
    },

    /// Compile and immediately run a Typhoon source file.
    Run {
        /// The `.ty` file to compile and run.
        file: PathBuf,
        /// Optimisation level passed to clang.
        #[arg(
            short = 'O',
            value_name = "LEVEL",
            default_value_t = 2,
            value_parser = clap::value_parser!(u8).range(0..=3),
        )]
        opt_level: u8,
        /// Arguments forwarded to the compiled program, after `--`, byte for
        /// byte: they need not be UTF-8.
        #[arg(last = true, value_name = "ARGS")]
        args: Vec<OsString>,
    },

    /// Print the generated LLVM IR and stop (DESIGN section 6.3).
    EmitIr {
        /// The `.ty` file to compile.
        file: PathBuf,
        /// Where to write the `.ll` text (defaults to stdout).
        #[arg(short = 'o', long = "output", value_name = "OUT")]
        output: Option<PathBuf>,
    },

    /// Type-check a Typhoon source file without producing a binary.
    Check {
        /// The `.ty` file to check.
        file: PathBuf,
    },

    /// Print the textual token dump of a Typhoon source file.
    #[command(hide = true)]
    DumpTokens {
        /// The `.ty` file to lex.
        file: PathBuf,
    },

    /// Print the textual AST dump of a Typhoon source file.
    #[command(hide = true)]
    DumpAst {
        /// The `.ty` file to parse.
        file: PathBuf,
    },

    /// Print the textual HIR dump of a Typhoon program.
    #[command(hide = true)]
    DumpHir {
        /// The entry `.ty` file to load and check.
        file: PathBuf,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = Limit::from_env()
        .map_err(Error::Usage)
        .and_then(|limit| run(cli.command, limit));
    match result {
        Ok(code) => code,
        Err(Error::Usage(message)) => {
            eprintln!("error: {message}");
            ExitCode::from(EXIT_USAGE)
        }
        Err(Error::Driver(err)) => {
            eprintln!("{err}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}

/// A CLI-level failure, carrying the exit code it should map to.
enum Error {
    /// Bad input that is the user's fault: exit 2.
    Usage(String),
    /// The compiler or linker rejected the program: exit 1.
    Driver(DriverError),
}

impl From<DriverError> for Error {
    fn from(err: DriverError) -> Self {
        Error::Driver(err)
    }
}

/// Reads the entry file ahead of compiling, reporting an unreadable path as a
/// usage error; the modules it imports are read while compiling.
fn read_source(files: &MeteredFs, file: &Path) -> Result<(), Error> {
    files
        .read_entry(file)
        .map_err(|err| Error::Usage(format!("cannot read `{}`: {err}", file.display())))
}

/// Does the compiler's work in memory under `limit`, once the command line
/// has been checked: reads `file`, then runs `compile`, which loads, checks
/// and generates IR or wasm, reading the program through the file access it
/// is handed. Lifts the limit as soon as that returns, whatever it returns:
/// only then is anything written, a scratch directory made or `clang`
/// started (DESIGN §6.4).
fn in_memory<T>(
    limit: Limit,
    file: &Path,
    compile: impl FnOnce(&MeteredFs) -> Result<T, DriverError>,
) -> Result<T, Error> {
    let files = limit.arm();
    let done = read_source(&files, file).and_then(|()| compile(&files).map_err(Error::Driver));
    files.lift();
    done
}

/// Default output path for `build`: the source file's stem in the current
/// directory, with `-wasm` appended for a wasm build so that it cannot
/// overwrite the native executable of the same program.
fn default_output(file: &Path, target: Target) -> PathBuf {
    let stem = file.file_stem().unwrap_or(file.as_os_str());
    match target {
        Target::Native => PathBuf::from(stem),
        Target::Wasm => PathBuf::from(format!("{}-wasm", stem.to_string_lossy())),
    }
}

/// The file name of a path, for the one-line summary of a wasm build.
fn file_name(path: &Path) -> String {
    path.file_name()
        .map_or_else(String::new, |name| name.to_string_lossy().into_owned())
}

/// Writes `text` to stdout, ensuring a trailing newline when `text` is non-empty.
fn write_stdout_text(text: &str) -> Result<(), Error> {
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(text.as_bytes()).map_err(DriverError::Io)?;
    if !text.is_empty() && !text.ends_with('\n') {
        stdout.write_all(b"\n").map_err(DriverError::Io)?;
    }
    stdout.flush().map_err(DriverError::Io)?;
    Ok(())
}

/// Parameters for the `build` subcommand.
struct BuildArgs {
    file: PathBuf,
    output: Option<PathBuf>,
    target: String,
    opt_level: u8,
    emit_ir: bool,
    keep_temps: bool,
}

/// Runs the `build` subcommand under `limit`.
fn run_build(args: BuildArgs, limit: Limit) -> Result<ExitCode, Error> {
    let target: Target = args.target.parse().map_err(Error::Usage)?;
    let output = args
        .output
        .unwrap_or_else(|| default_output(&args.file, target));
    let opts = BuildOptions {
        opt_level: args.opt_level,
        emit_ir: args.emit_ir,
        keep_temps: args.keep_temps,
        output: Some(output.clone()),
        target,
    };
    let compiled = in_memory(limit, &args.file, |files| {
        compile_path_in_memory(files, &args.file, &opts)
    })?;
    let artifact = compiled.write()?;
    if let Some(ir) = artifact.ir() {
        let ir_path = output.with_extension("ll");
        std::fs::write(&ir_path, ir).map_err(DriverError::Io)?;
    }
    // A wasm build is a directory of four files, so say what it wrote
    // and how to run it; a native build is one executable at a path the
    // user just typed, and stays silent.
    if let Some(package) = artifact.wasm_package() {
        println!(
            "wrote {} ({}, {}, {})\nrun it with: node {}",
            output.display(),
            file_name(&package.program),
            file_name(&package.runtime),
            file_name(&package.loader),
            package.loader.display(),
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// Runs a dump subcommand under `limit` and writes the result to stdout.
fn run_dump(
    file: &Path,
    limit: Limit,
    dump: impl FnOnce(&MeteredFs) -> Result<String, DriverError>,
) -> Result<ExitCode, Error> {
    let text = in_memory(limit, file, dump)?;
    write_stdout_text(&text)?;
    Ok(ExitCode::SUCCESS)
}

/// Runs `cmd`, compiling under `limit`.
fn run(cmd: Cmd, limit: Limit) -> Result<ExitCode, Error> {
    match cmd {
        Cmd::Build {
            file,
            output,
            target,
            opt_level,
            emit_ir,
            keep_temps,
        } => run_build(
            BuildArgs {
                file,
                output,
                target,
                opt_level,
                emit_ir,
                keep_temps,
            },
            limit,
        ),

        Cmd::Run {
            file,
            opt_level,
            args,
        } => {
            let opts = BuildOptions {
                opt_level,
                ..BuildOptions::default()
            };
            let compiled = in_memory(limit, &file, |files| {
                compile_path_in_memory(files, &file, &opts)
            })?;
            let artifact = compiled.write()?;
            // Inherit stdio, leave Ctrl-C to the program, and report signal
            // death n as 128 + n (RFC-0010 §4.3 #5, §4.5 #8).
            let code = run::exec_compiled(artifact.binary(), &args).map_err(DriverError::Io)?;
            Ok(code)
        }

        Cmd::EmitIr { file, output } => {
            let ir = in_memory(limit, &file, |files| {
                compile_path_to_ir_with_provider(files, &file)
            })?;
            match output {
                Some(path) => std::fs::write(&path, ir).map_err(DriverError::Io)?,
                None => write_stdout_text(&ir)?,
            }
            Ok(ExitCode::SUCCESS)
        }

        Cmd::Check { file } => {
            in_memory(limit, &file, |files| {
                compile_path_to_ir_with_provider(files, &file)
            })?;
            Ok(ExitCode::SUCCESS)
        }

        Cmd::DumpTokens { file } => run_dump(&file, limit, |files| {
            dump_tokens_path_with_provider(files, &file)
        }),

        Cmd::DumpAst { file } => run_dump(&file, limit, |files| {
            dump_ast_path_with_provider(files, &file)
        }),

        Cmd::DumpHir { file } => run_dump(&file, limit, |files| {
            dump_hir_path_with_provider(files, &file)
        }),
    }
}
