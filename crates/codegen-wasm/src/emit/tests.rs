use super::*;

fn compile(source: &str) -> Vec<u8> {
    crate::compile_to_wasm("test.ty", source).expect("the program compiles")
}

#[test]
fn hello_world_is_a_valid_module() {
    let module = compile("fn main() {\n    print(\"hi\");\n}\n");
    assert_eq!(&module[..4], b"\0asm");
    wasmparser::Validator::new()
        .validate_all(&module)
        .expect("valid");
}

#[test]
fn the_entry_point_is_exported() {
    let module = compile("fn main() {\n    print(1);\n}\n");
    let mut exports = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&module) {
        if let wasmparser::Payload::ExportSection(section) = payload.unwrap() {
            for export in section {
                exports.push(export.unwrap().name.to_string());
            }
        }
    }
    assert_eq!(exports, [START_EXPORT]);
}

/// `tests/run/runtime_surface.ty` exists to call every runtime entry point
/// exactly once — together with its M3 companions
/// `tests/run/runtime_surface_dict.ty` for the dict / set / sorted /
/// slicing calls, `tests/run/runtime_surface_traits.ty` for `repr` and
/// `hash` (DESIGN §3.11) and `tests/run/runtime_surface_result.ty` for
/// `int.parse`, `float.parse` and a `main` returning `Err` (RFC-0004); if
/// they stop doing so, part of the C ABI is no longer covered by the golden
/// suite on either backend.
#[test]
fn the_runtime_surface_program_imports_every_runtime_function() {
    let mut imported = Vec::new();
    for program in [
        "runtime_surface.ty",
        "runtime_surface_dict.ty",
        "runtime_surface_traits.ty",
        "runtime_surface_result.ty",
        "runtime_surface_std_io.ty",
        "runtime_surface_bytes.ty",
        "runtime_surface_std_services.ty",
        "union_dict_set_tiers.ty",
    ] {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(std::path::Path::parent)
            .expect("crates/codegen-wasm always has two ancestors")
            .join("tests/run")
            .join(program);
        let source = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("cannot read {}: {err}", path.display()));
        let module = compile(&source);

        for payload in wasmparser::Parser::new(0).parse_all(&module) {
            if let wasmparser::Payload::ImportSection(section) = payload.unwrap() {
                for import in section.into_imports() {
                    imported.push(import.unwrap().name.to_string());
                }
            }
        }
    }
    let missing: Vec<&str> = Rt::ALL
        .iter()
        .map(|rt| rt.name())
        .filter(|name| !imported.iter().any(|import| import == name))
        .collect();
    assert!(
        missing.is_empty(),
        "tests/run/runtime_surface.ty no longer calls {missing:?}"
    );
}

#[test]
fn only_used_runtime_functions_are_imported() {
    let module = compile("fn main() {\n    print(1);\n}\n");
    let mut imports = Vec::new();
    for payload in wasmparser::Parser::new(0).parse_all(&module) {
        if let wasmparser::Payload::ImportSection(section) = payload.unwrap() {
            for import in section.into_imports() {
                let import = import.unwrap();
                imports.push(format!("{}.{}", import.module, import.name));
            }
        }
    }
    assert!(imports.contains(&"env.memory".to_string()), "{imports:?}");
    assert!(
        imports.contains(&"env.ty_print_int".to_string()),
        "{imports:?}"
    );
    assert!(
        !imports.contains(&"env.ty_str_split".to_string()),
        "{imports:?}"
    );
}
