//! Unit tests of the toolchain lookup: the runtime library, static Boehm GC and `clang`.

use super::*;

#[test]
fn explicit_runtime_lib_must_exist() {
    let err = resolve_runtime_lib(Some("/definitely/not/here.a"), None).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("/definitely/not/here.a"), "{msg}");
    assert!(msg.contains("TYPHOON_RUNTIME_LIB"), "{msg}");
}

#[test]
fn explicit_runtime_lib_is_used_verbatim() {
    let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
    let lib = dir.path().join(RUNTIME_LIB_NAME);
    std::fs::write(&lib, b"!<arch>\n").unwrap();
    let found = resolve_runtime_lib(Some(lib.to_str().unwrap()), None).unwrap();
    assert_eq!(found, lib);
}

#[test]
fn runtime_lib_is_found_next_to_the_executable() {
    let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
    let lib = dir.path().join(RUNTIME_LIB_NAME);
    std::fs::write(&lib, b"!<arch>\n").unwrap();
    let fake_exe = dir.path().join("typhoon");
    assert_eq!(resolve_runtime_lib(None, Some(fake_exe)).unwrap(), lib);
}

#[test]
fn runtime_lib_is_found_one_directory_up() {
    // This is the `target/debug/deps/<test-binary>` layout.
    let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
    let lib = dir.path().join(RUNTIME_LIB_NAME);
    std::fs::write(&lib, b"!<arch>\n").unwrap();
    let deps = dir.path().join("deps");
    std::fs::create_dir_all(&deps).unwrap();
    assert_eq!(
        resolve_runtime_lib(None, Some(deps.join("golden-abc123"))).unwrap(),
        lib
    );
}

#[test]
fn runtime_lib_is_found_under_cargo_build_out_layout() {
    // Cargo 1.100+ `target/debug/build/<pkg>/<hash>/out/<test-binary>` layout.
    let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
    let lib = dir.path().join(RUNTIME_LIB_NAME);
    std::fs::write(&lib, b"!<arch>\n").unwrap();
    let out_dir = dir.path().join("build/typhoon-driver/abc123/out");
    std::fs::create_dir_all(&out_dir).unwrap();
    assert_eq!(
        resolve_runtime_lib(None, Some(out_dir.join("golden-abc123"))).unwrap(),
        lib
    );
}

#[test]
fn missing_runtime_lib_message_is_actionable() {
    let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
    let err = resolve_runtime_lib(None, Some(dir.path().join("deps/t"))).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("cargo build -p typhoon-runtime"), "{msg}");
    assert!(msg.contains("TYPHOON_RUNTIME_LIB"), "{msg}");
}

#[test]
fn explicit_gc_dir_must_be_a_directory() {
    let err = resolve_gc_static_lib(Some("/definitely/not/a/dir"), &[] as &[&Path], || {
        panic!("brew must not be called when TYPHOON_GC_LIB_DIR is set")
    })
    .unwrap_err();
    assert!(err.to_string().contains("TYPHOON_GC_LIB_DIR"), "{err}");
}

#[test]
fn explicit_gc_dir_must_contain_static_archive() {
    let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
    // A shared library alone is not sufficient for static linking.
    std::fs::write(dir.path().join("libgc.so"), b"").unwrap();
    let err = resolve_gc_static_lib(Some(dir.path().to_str().unwrap()), &[] as &[&Path], || {
        panic!("brew must not be called when TYPHOON_GC_LIB_DIR is set")
    })
    .unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("TYPHOON_GC_LIB_DIR"), "{msg}");
    assert!(msg.contains(GC_STATIC_LIB_NAME), "{msg}");
    assert!(msg.contains("libgc-dev"), "{msg}");
    assert!(msg.contains("brew install bdw-gc"), "{msg}");
}

#[test]
fn explicit_gc_dir_wins_without_invoking_brew() {
    let dir = crate::temp::TempDir::new("typhoon-toolchain").unwrap();
    let archive = dir.path().join(GC_STATIC_LIB_NAME);
    std::fs::write(&archive, b"!<arch>\n").unwrap();
    let found = resolve_gc_static_lib(Some(dir.path().to_str().unwrap()), &[] as &[&Path], || {
        panic!("brew must not be called when TYPHOON_GC_LIB_DIR is set")
    })
    .unwrap();
    assert_eq!(found, archive);
}

#[test]
fn fallback_dir_wins_without_invoking_brew() {
    let shared_only = crate::temp::TempDir::new("typhoon-toolchain-so").unwrap();
    std::fs::write(shared_only.path().join("libgc.dylib"), b"").unwrap();
    let with_static = crate::temp::TempDir::new("typhoon-toolchain-a").unwrap();
    let archive = with_static.path().join(GC_STATIC_LIB_NAME);
    std::fs::write(&archive, b"!<arch>\n").unwrap();

    let found = resolve_gc_static_lib(None, &[shared_only.path(), with_static.path()], || {
        panic!("brew must not be called when a fallback directory has libgc.a")
    })
    .unwrap();
    assert_eq!(found, archive);
}

#[test]
fn brew_fallback_is_used_only_when_fixed_dirs_miss() {
    let empty = crate::temp::TempDir::new("typhoon-toolchain-empty").unwrap();
    let brew_archive = PathBuf::from("/some/brew/prefix/lib/libgc.a");
    let mut called = false;
    let found = resolve_gc_static_lib(None, &[empty.path()], || {
        called = true;
        Some(brew_archive.clone())
    })
    .unwrap();
    assert!(called, "brew fallback should run when fixed dirs miss");
    assert_eq!(found, brew_archive);
}

#[test]
fn missing_gc_static_lib_message_is_actionable() {
    let empty = crate::temp::TempDir::new("typhoon-toolchain-none").unwrap();
    let err = resolve_gc_static_lib(None, &[empty.path()], || None).unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains(GC_STATIC_LIB_NAME), "{msg}");
    assert!(msg.contains("brew install bdw-gc"), "{msg}");
    assert!(msg.contains("libgc-dev"), "{msg}");
    assert!(msg.contains("TYPHOON_GC_LIB_DIR"), "{msg}");
}

#[test]
fn gc_static_lib_is_discoverable_on_this_machine() {
    // The build already links Boehm GC, so libgc.a must be findable.
    let archive = gc_static_lib().expect("bdw-gc static archive should be installed");
    assert!(archive.is_file(), "{} is not a file", archive.display());
    assert_eq!(
        archive.file_name().and_then(|n| n.to_str()),
        Some(GC_STATIC_LIB_NAME)
    );
    let dir = gc_lib_dir().expect("gc_lib_dir should succeed");
    assert_eq!(Some(dir.as_path()), archive.parent());
}

#[test]
fn clang_defaults_to_path_lookup() {
    // Without TYPHOON_CLANG this is a bare name resolved through PATH.
    if std::env::var_os("TYPHOON_CLANG").is_none() {
        assert_eq!(clang(), Path::new("clang"));
    }
}
