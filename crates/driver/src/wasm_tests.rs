//! Unit tests of the wasm build output: the JS loaders, the README and the runtime module.

use super::*;

#[test]
fn the_loader_is_embedded() {
    assert!(LOADER_JS.contains("export async function runTyphoon"));
    assert!(LOADER_JS.contains("host_write"));
    assert!(LOADER_JS.contains("host_exit"));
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
