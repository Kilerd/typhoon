//! The memory limit of a playground compilation (DESIGN §6.4).
//!
//! In the browser the module installs [`Capped`](typhoon_memlimit::Capped) as
//! its global allocator, and each of [`compile`](crate::compile) and
//! [`compile_wasm`](crate::compile_wasm) limits its own heap to
//! [`PLAYGROUND_BUDGET`] for the program in the editor: 64 MiB plus 1 KiB per
//! byte of it, at most 1 GiB. A compilation that would cross the limit cannot
//! be stopped from inside: wasm has no process to exit and the module is
//! built with `panic = "abort"`. So the allocator records the limit and fails
//! the allocation, `std` aborts, and the module traps back into the page. The
//! page then reads the limit with [`memory_limit_hit`] from the trapped
//! instance, replaces it with a fresh one (`__wbg_reset_state`), and shows
//! [`memory_limit_output`] or [`memory_limit_wasm_output`] from there; see
//! `web/compiler.js`. The old instance's memory, grown to the limit, is the
//! host's to reclaim once nothing refers to it, not necessarily at once.
//!
//! The limit counts this module's heap only: the strings the page keeps in
//! JavaScript, the source it passes in and the result it parses, are not in
//! it.
//!
//! Native builds of this crate, its unit tests among them, keep the system
//! allocator: [`Armed`] then only sets a limit nobody reads.

use std::sync::atomic::{AtomicUsize, Ordering};

use typhoon_memlimit::{Message, PLAYGROUND_BUDGET};
use wasm_bindgen::prelude::*;

use crate::{PlaygroundOutput, Timings, WasmOutput, playground_json, wasm_json};

// SAFETY: `record_hit` only stores a number into an atomic: it neither
// unwinds nor allocates.
#[cfg(target_arch = "wasm32")]
#[global_allocator]
static ALLOCATOR: typhoon_memlimit::Capped = unsafe { typhoon_memlimit::Capped::new(record_hit) };

/// The limit the current compilation crossed, in bytes; 0 while it has not.
static HIT: AtomicUsize = AtomicUsize::new(0);

/// Remembers the limit a compilation crossed, for [`memory_limit_hit`]. Runs
/// inside the allocator, so it only stores a number.
#[cfg(target_arch = "wasm32")]
fn record_hit(limit: usize) {
    HIT.store(limit, Ordering::Relaxed);
}

/// The limit of one compilation, from when it is armed until it is dropped.
pub(crate) struct Armed(());

impl Armed {
    /// Limits the heap to [`PLAYGROUND_BUDGET`] for `source`, which is already
    /// in memory and counted: its length is its size in UTF-8 bytes.
    pub(crate) fn for_source(source: &str) -> Armed {
        HIT.store(0, Ordering::Relaxed);
        typhoon_memlimit::set_limit(PLAYGROUND_BUDGET.limit_for(source.len()));
        Armed(())
    }
}

impl Drop for Armed {
    /// Lifts the limit, so that the glue can copy the result out and copy the
    /// next program in whatever their sizes.
    fn drop(&mut self) {
        typhoon_memlimit::clear_limit();
    }
}

/// The limit the last compilation crossed, in bytes, or 0 if it crossed none.
///
/// A compilation over the limit traps the module; the page calls this on the
/// trapped instance, before it resets it, to tell the limit from a compiler
/// bug.
#[wasm_bindgen]
pub fn memory_limit_hit() -> usize {
    HIT.load(Ordering::Relaxed)
}

/// The error and help shown for a compilation that crossed `limit` bytes: the
/// command-line compiler's error, with help that fits the page.
fn report(limit: usize) -> String {
    format!(
        "{}\nhelp: the command-line compiler takes a higher limit from TYPHOON_MEMORY_LIMIT",
        Message::new(limit).as_str()
    )
}

/// What [`compile`](crate::compile) returns for a compilation that crossed
/// `limit` bytes, as JSON: `ok: false` and the one diagnostic.
#[wasm_bindgen]
pub fn memory_limit_output(limit: usize) -> String {
    playground_json(&PlaygroundOutput {
        ok: false,
        diagnostics: vec![report(limit)],
        tokens: String::new(),
        ast: String::new(),
        hir: None,
        llvm_ir: None,
        timings_ms: Timings {
            lex: 0.0,
            parse: 0.0,
            sema: 0.0,
            codegen: 0.0,
        },
    })
}

/// What [`compile_wasm`](crate::compile_wasm) returns for a compilation that
/// crossed `limit` bytes, as JSON: `ok: false` and the one diagnostic.
#[wasm_bindgen]
pub fn memory_limit_wasm_output(limit: usize) -> String {
    wasm_json(&WasmOutput {
        ok: false,
        diagnostics: vec![report(limit)],
        wasm: None,
        compile_ms: 0.0,
    })
}
