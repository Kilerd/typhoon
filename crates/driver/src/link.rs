//! Resolution and validation of active `@link(...)` inputs (RFC-0007 §4.4, §4.5 #3).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use typhoon_diag::{Diagnostic, SourceMap, render};
use typhoon_sema::hir::{LinkInput, LinkKind, Program};

use crate::DriverError;
use crate::deps::{is_valid_relocatable_object, is_valid_static_archive};

/// Canonical display order for allowed system libraries in diagnostics
/// (RFC-0007 §4.4 #5), decoupled from the linker flag order in
/// [`crate::toolchain::native_static_libs`].
const SYSTEM_LIB_DISPLAY_ORDER: &[&str] =
    &["System", "c", "m", "dl", "pthread", "rt", "util", "gcc_s"];

/// Allowed system library names per target, derived from the runtime's own
/// [`crate::toolchain::native_static_libs`] and ordered per RFC-0007 §4.4 #5.
pub(crate) fn allowed_system_libs() -> Vec<&'static str> {
    let mut libs: Vec<&'static str> = crate::toolchain::native_static_libs()
        .iter()
        .filter_map(|flag| flag.strip_prefix("-l"))
        .collect();
    libs.sort_by_key(|lib| {
        SYSTEM_LIB_DISPLAY_ORDER
            .iter()
            .position(|&name| name == *lib)
            .unwrap_or(SYSTEM_LIB_DISPLAY_ORDER.len())
    });
    libs
}

/// Active link inputs resolved for one native build.
#[derive(Debug, Default)]
pub(crate) struct ResolvedLinks {
    /// Deduplicated `.c`, `.a`, and `.o` paths to pass to `clang` after `-x none`
    /// and before `libtyphoon_runtime.a`, in module order then source order.
    pub(crate) files: Vec<PathBuf>,
    /// The raw `@link(...)` labels corresponding to `files`, for diagnostics.
    pub(crate) labels: Vec<String>,
}

/// Validates and resolves all active `@link(...)` inputs of `program`
/// (RFC-0007 §4.4 #2–#6, §4.5 #3).
///
/// When `program` has no native-only uses (§4.4 #6), every link input is
/// inactive and ignored, returning an empty [`ResolvedLinks`].
pub(crate) fn resolve_active_links(
    program: &Program,
    sources: &SourceMap,
) -> Result<ResolvedLinks, DriverError> {
    if program.native_only_uses.is_empty() {
        return Ok(ResolvedLinks::default());
    }
    resolve_links(&program.links, sources)
}

/// Validates and resolves `links` against `sources`.
fn resolve_links(links: &[LinkInput], sources: &SourceMap) -> Result<ResolvedLinks, DriverError> {
    let mut out = ResolvedLinks::default();
    let mut seen: HashSet<PathBuf> = HashSet::new();
    let mut diags: Vec<Diagnostic> = Vec::new();
    let allowed_sys = allowed_system_libs();

    for input in links {
        match input.kind {
            LinkKind::SystemLib => {
                if !allowed_sys.contains(&input.raw.as_str()) {
                    let allowed_list = allowed_sys
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    diags.push(
                        Diagnostic::error(format!(
                            "linking `{}` would add a dynamic dependency",
                            input.raw
                        ))
                        .with_label(input.span, "not an allowed system library on this target")
                        .with_note(format!(
                            "allowed system libraries on this target: {allowed_list}"
                        ))
                        .with_help(format!(
                            "link a static archive, as in `@link(\"vendor/lib{}.a\")`",
                            input.raw
                        )),
                    );
                }
            }
            LinkKind::CSource | LinkKind::Archive | LinkKind::Object => {
                let resolved = resolve_path(input, sources);
                if !resolved.is_file() {
                    diags.push(
                        Diagnostic::error(format!("cannot find `{}`", input.raw))
                            .with_label(input.span, "linked file does not exist"),
                    );
                    continue;
                }
                let canonical =
                    std::fs::canonicalize(&resolved).unwrap_or_else(|_| resolved.clone());
                if !seen.insert(canonical) {
                    continue;
                }
                // Make the path absolute without dereferencing symlinks so
                // `#include "x.h"` resolves relative to the symlink's directory
                // and clang never interprets a relative path as a flag (RFC-0007 §4.4 #2).
                let abs = std::path::absolute(&resolved).unwrap_or_else(|_| resolved.clone());
                if input.kind == LinkKind::Archive
                    && let Err(diag) = check_archive_format(&abs, input)
                {
                    diags.push(*diag);
                    continue;
                }
                if input.kind == LinkKind::Object
                    && let Err(diag) = check_object_format(&abs, input)
                {
                    diags.push(*diag);
                    continue;
                }
                let safe_path = if abs.to_string_lossy().starts_with('-') {
                    Path::new(".").join(&abs)
                } else {
                    abs
                };
                out.files.push(safe_path);
                out.labels.push(input.raw.clone());
            }
        }
    }

    if !diags.is_empty() {
        let rendered = diags.iter().map(|d| render(d, sources, false)).collect();
        return Err(DriverError::Compile(rendered));
    }

    Ok(out)
}

/// Resolves a relative `@link` path against the directory of the `.ty` file
/// containing the attribute (§4.4 #2).
fn resolve_path(input: &LinkInput, sources: &SourceMap) -> PathBuf {
    let raw = Path::new(&input.raw);
    if raw.is_absolute() {
        return raw.to_path_buf();
    }
    let source_path = Path::new(sources.name(input.span.file));
    match source_path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(raw),
        _ => raw.to_path_buf(),
    }
}

/// Checks that an active `.a` input starts with `!<arch>\n` (§4.5 #3).
fn check_archive_format(path: &Path, input: &LinkInput) -> Result<(), Box<Diagnostic>> {
    let bytes = read_prefix(path, 8);
    if is_valid_static_archive(&bytes) {
        return Ok(());
    }
    Err(Box::new(
        Diagnostic::error(format!("`{}` is not a static archive", input.raw))
            .with_label(input.span, "expected a standard static archive (`!<arch>`)")
            .with_note(
                "linker scripts and other inputs that the linker interprets are not accepted",
            ),
    ))
}

/// Checks that an active `.o` input is a relocatable ELF or Mach-O object (§4.5 #3).
fn check_object_format(path: &Path, input: &LinkInput) -> Result<(), Box<Diagnostic>> {
    let bytes = read_prefix(path, 32);
    if is_valid_relocatable_object(&bytes) {
        return Ok(());
    }
    Err(Box::new(
        Diagnostic::error(format!("`{}` is not a relocatable object file", input.raw))
            .with_label(
                input.span,
                "expected a relocatable object file for this target",
            )
            .with_note(
                "linker scripts and other inputs that the linker interprets are not accepted",
            ),
    ))
}

/// Reads up to `max_len` leading bytes from `path`.
fn read_prefix(path: &Path, max_len: usize) -> Vec<u8> {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let mut buf = vec![0u8; max_len];
    let n = file.read(&mut buf).unwrap_or(0);
    buf.truncate(n);
    buf
}
