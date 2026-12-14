//! Unit tests of the wasm build output: the JS loaders, the README and the runtime module.

use super::*;

#[test]
fn the_loader_is_embedded() {
    assert!(LOADER_JS.contains("export async function runTyphoon"));
    for import in [
        "host_write",
        "host_exit",
        "host_read",
        "host_open",
        "host_close",
        "host_args_count",
        "host_arg_len",
        "host_arg_copy",
        "host_env_get",
        "host_clock",
        "host_write_file",
        "host_list_dir",
        "host_stat",
        "host_take",
    ] {
        assert!(LOADER_JS.contains(import), "missing {import}");
    }
    assert!(LOADER_JS.contains("ignoreBOM: true"));
}

#[test]
fn the_program_loader_names_both_modules() {
    let js = program_loader("hello");
    assert!(js.contains("export async function runTyphoon"), "{js}");
    assert!(js.contains("\"./hello.wasm\""), "{js}");
    assert!(js.contains("\"./typhoon_rt.wasm\""), "{js}");
    assert!(
        js.contains("export async function run(options = {})"),
        "{js}"
    );
    // Under Node.js the program gets the process's arguments, standard
    // input and files, and writes synchronously (RFC-0006 §4.9 #3).
    for wiring in [
        "process.argv.slice(2)",
        "readSync(0, buf",
        "readFileSync(path)",
        "writeSync(fd, bytes",
    ] {
        assert!(js.contains(wiring), "missing {wiring}: {js}");
    }
    // No stray `{{` from the format string.
    assert!(!js.contains("{{"), "{js}");
    assert!(!js.contains("}}"), "{js}");
}

#[test]
fn the_readme_says_how_to_run_it() {
    let text = readme("demo");
    assert!(text.contains("node demo.js"), "{text}");
    assert!(text.contains("typhoon_rt.wasm"), "{text}");
}

#[test]
fn the_runtime_module_is_a_wasm_binary() {
    match runtime_module() {
        Ok(bytes) => {
            assert_eq!(&bytes[..4], b"\0asm", "not a wasm module");
            assert!(bytes.len() > 1024, "suspiciously small: {}", bytes.len());
        }
        // A build without the wasm target must still explain itself.
        Err(err) => {
            let message = err.to_string();
            assert!(message.contains("rustup target add"), "{message}");
        }
    }
}
