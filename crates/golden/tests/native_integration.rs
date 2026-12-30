//! The native integration tests (DESIGN section 7.1): what a case of the golden
//! corpus cannot express — the command line of the compiler, servers and their
//! clients, signals, pipes, C code to link, programs of thousands of lines.
//!
//! Like the `golden` test, this one links with no compiler: it builds programs
//! with the executable that `TYPHOON_COMPILER` names, and then runs them. The
//! environment variables are those of `golden`, but for `TYPHOON_MILESTONE`,
//! and one more: with `TYPHOON_REQUIRE_PID_NS=1` the tests that need a PID
//! namespace of their own fail on a host that allows none, instead of being
//! left out.
//!
//! `TYPHOON_GC_STRESS` reaches the programs with the rest of the environment.
//! The tests of `runtime_contract` and of `alloc_elision` that are about the
//! collector, and those that ask how much of the heap is in use, choose the mode
//! for their programs themselves, whatever it is set to.
//!
//! Without a compiler only the `harness/` checks run. No test is then reported
//! at all, not even as ignored; `TYPHOON_GOLDEN_REQUIRE_COMPILER=1` makes that
//! an error.
//!
//! The runtime that the programs need exists for Linux and macOS alone, so there
//! is nothing to build these tests for anywhere else.

#[path = "support/build.rs"]
mod build;
#[path = "support/compiler.rs"]
mod compiler;
#[path = "support/deps.rs"]
mod deps;
#[path = "support/heap.rs"]
mod heap;
#[path = "support/json.rs"]
mod json;
#[path = "support/lsp_client.rs"]
mod lsp_client;
#[path = "support/lsp_client_checks.rs"]
mod lsp_client_checks;
#[path = "support/lsp_edits.rs"]
mod lsp_edits;
#[path = "../../../tests/support/milestones.rs"]
mod milestones;
#[cfg(target_os = "linux")]
#[path = "support/pid_ns.rs"]
mod pid_ns;
#[path = "support/proc.rs"]
mod proc;
#[path = "support/run.rs"]
mod run;
#[path = "support/runtime_lib.rs"]
mod runtime_lib;
#[path = "../../../tests/support/scratch.rs"]
mod scratch;
#[path = "support/streams.rs"]
mod streams;
#[path = "support/terminal.rs"]
mod terminal;

#[path = "native/alloc_elision.rs"]
mod alloc_elision;
#[path = "native/cli.rs"]
mod cli;
#[path = "native/diag_color.rs"]
mod diag_color;
#[path = "native/dict_memory.rs"]
mod dict_memory;
#[path = "native/ffi.rs"]
mod ffi;
#[path = "native/fmt.rs"]
mod fmt;
#[path = "native/fs_native.rs"]
mod fs_native;
#[path = "native/lsp.rs"]
mod lsp;
#[path = "native/lsp_changes.rs"]
mod lsp_changes;
#[path = "native/lsp_completion.rs"]
mod lsp_completion;
#[path = "native/lsp_documents.rs"]
mod lsp_documents;
#[path = "native/lsp_memory.rs"]
mod lsp_memory;
#[path = "native/lsp_memory_requests.rs"]
mod lsp_memory_requests;
#[path = "native/lsp_outline.rs"]
mod lsp_outline;
#[path = "native/lsp_query.rs"]
mod lsp_query;
#[path = "native/lsp_references.rs"]
mod lsp_references;
#[path = "native/lsp_rename.rs"]
mod lsp_rename;
#[path = "native/lsp_rename_disk.rs"]
mod lsp_rename_disk;
#[path = "native/lsp_room.rs"]
mod lsp_room;
#[path = "native/match_scale.rs"]
mod match_scale;
#[path = "native/net.rs"]
mod net;
#[path = "native/net_poller.rs"]
mod net_poller;
#[path = "native/process.rs"]
mod process;
#[path = "native/runtime_contract.rs"]
mod runtime_contract;
#[path = "native/semantics.rs"]
mod semantics;
#[path = "native/source_std.rs"]
mod source_std;
#[path = "native/std_http.rs"]
mod std_http;
#[path = "native/std_io.rs"]
mod std_io;
#[path = "native/std_services.rs"]
mod std_services;
#[path = "native/std_services_fs_signal.rs"]
mod std_services_fs_signal;

use std::process::ExitCode;

use run::Suite;

/// Every suite, in the order in which its tests start: those that measure time
/// first, and those that keep the compiler busy last.
fn suites() -> Vec<Suite> {
    vec![
        ("std_http", std_http::tests()),
        ("net_poller", net_poller::tests()),
        ("net", net::tests()),
        ("process", process::tests()),
        ("std_services", std_services::tests()),
        ("std_services_fs_signal", std_services_fs_signal::tests()),
        ("cli", cli::tests()),
        ("diag_color", diag_color::tests()),
        ("fmt", fmt::tests()),
        ("lsp", lsp::tests()),
        ("lsp_changes", lsp_changes::tests()),
        ("lsp_completion", lsp_completion::tests()),
        ("lsp_documents", lsp_documents::tests()),
        ("lsp_memory", lsp_memory::tests()),
        ("lsp_memory_requests", lsp_memory_requests::tests()),
        ("lsp_outline", lsp_outline::tests()),
        ("lsp_query", lsp_query::tests()),
        ("lsp_references", lsp_references::tests()),
        ("lsp_rename", lsp_rename::tests()),
        ("lsp_rename_disk", lsp_rename_disk::tests()),
        ("lsp_room", lsp_room::tests()),
        ("std_io", std_io::tests()),
        ("fs_native", fs_native::tests()),
        ("ffi", ffi::tests()),
        ("runtime_contract", runtime_contract::tests()),
        ("alloc_elision", alloc_elision::tests()),
        ("dict_memory", dict_memory::tests()),
        ("source_std", source_std::tests()),
        ("semantics", semantics::tests()),
        ("match_scale", match_scale::tests()),
    ]
}

fn main() -> ExitCode {
    let mut checks = deps::trials();
    checks.extend(streams::trials());
    checks.extend(lsp_client_checks::trials());
    run::run(checks, suites)
}
