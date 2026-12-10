//! Build script for `typhoon-runtime`.
//!
//! The runtime is shipped as a `staticlib`: Boehm GC is *not* linked into the
//! archive, it is linked by `clang` at the final link of a Typhoon binary (see
//! `typhoon-driver`). This script therefore only does two things:
//!
//! 1. it records `static=gc` (plus a search path) as a native static library, so
//!    that Rust's own test binary for this crate — which does a real link and
//!    must resolve `GC_init` / `GC_malloc` — builds and runs without a dynamic
//!    dependency on `libgc`;
//! 2. it makes the emitted `--print native-static-libs` list self-describing.
//!
//! `TYPHOON_GC_LIB_DIR` overrides the search path for Boehm GC.
//!
//! The wasm build (`--target wasm32-unknown-unknown`, DESIGN §6.2.1) has no
//! GC at all — it allocates from Rust's global allocator and never frees — so
//! none of this applies there and `-lgc` must *not* be recorded: a native
//! archive is not a wasm object and `rust-lld` would complain about every
//! member of it.

use std::path::Path;
use std::process::Command;

const GC_FALLBACK_DIRS: &[&str] = &[
    "/opt/homebrew/opt/bdw-gc/lib",
    "/opt/homebrew/lib",
    "/usr/local/opt/bdw-gc/lib",
    "/usr/local/lib",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
    "/usr/lib64",
    "/usr/lib",
];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=src/lib.rs");
    println!("cargo:rerun-if-env-changed=TYPHOON_GC_LIB_DIR");

    if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("wasm32") {
        return;
    }

    if let Some(dir) = gc_lib_dir() {
        println!("cargo:rustc-link-search=native={dir}");
    }
    println!("cargo:rustc-link-lib=static=gc");
}

/// Best-effort location of the directory holding `libgc.a`.
fn gc_lib_dir() -> Option<String> {
    if let Ok(dir) = std::env::var("TYPHOON_GC_LIB_DIR")
        && !dir.is_empty()
    {
        return Some(dir);
    }
    for candidate in GC_FALLBACK_DIRS {
        if Path::new(candidate).join("libgc.a").is_file() {
            return Some((*candidate).to_string());
        }
    }
    if let Ok(out) = Command::new("brew").args(["--prefix", "bdw-gc"]).output()
        && out.status.success()
    {
        let prefix = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if !prefix.is_empty() {
            let lib = format!("{prefix}/lib");
            if Path::new(&lib).join("libgc.a").is_file() {
                return Some(lib);
            }
        }
    }
    None
}
