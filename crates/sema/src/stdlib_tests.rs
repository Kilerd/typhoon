//! Invariant tests for the built-in virtual standard library table.

use std::collections::HashSet;

use super::{
    NetFn, ProcessFn, STD_ITEMS, STD_MODULES, StdFn, StdItemKind, Targets, find_item_elsewhere,
    has_module, is_native_only_module, lookup_fn, lookup_item, lookup_key, lookup_type,
};
use crate::types::OpaqueKind;

#[test]
fn std_modules_are_sorted_and_unique() {
    let mut sorted = STD_MODULES.to_vec();
    sorted.sort();
    sorted.dedup();
    assert_eq!(STD_MODULES, sorted.as_slice());
}

#[test]
fn std_items_belong_to_known_modules_without_duplicates() {
    let mut seen = HashSet::new();
    for item in STD_ITEMS {
        assert!(
            has_module(item.module),
            "item `{}.{}` refers to unknown module `{}`",
            item.module,
            item.name,
            item.module
        );
        assert!(
            seen.insert((item.module, item.name)),
            "duplicate std item `{}.{}`",
            item.module,
            item.name
        );
        let expected_target = if matches!(item.module, "std.net" | "std.signal")
            || (item.module == "std.process" && item.name != "exit")
            || (item.module == "std.env" && item.name == "current_exe")
            || (item.module == "std.fs"
                && matches!(
                    item.name,
                    "create_dir_all"
                        | "remove_file"
                        | "remove_dir_all"
                        | "make_temp_dir"
                        | "canonicalize"
                )) {
            Targets::NativeOnly
        } else {
            Targets::Both
        };
        assert_eq!(item.targets, expected_target);
    }
    assert!(is_native_only_module("std.net"));
    assert!(is_native_only_module("std.signal"));
    assert!(!is_native_only_module("std.process"));
    assert!(!is_native_only_module("std.fs"));
    assert!(!is_native_only_module("std.env"));
    assert!(!is_native_only_module("std.os"));
}

/// RFC-0006 §4.1 #3 / RFC-0005 §4.2 #5 / RFC-0012 §4.2 #3–#4: virtual and
/// source `std` module tables are strictly disjoint, and no standard module
/// may declare an item with the same name as a module in either table.
#[test]
fn no_std_item_collides_with_a_submodule() {
    let source_modules: HashSet<&str> = typhoon_std_sources::STD_SOURCE_MODULES
        .iter()
        .map(|m| m.path)
        .collect();
    for &virtual_mod in STD_MODULES {
        assert!(
            !source_modules.contains(virtual_mod),
            "std module `{virtual_mod}` appears in both virtual STD_MODULES and STD_SOURCE_MODULES"
        );
    }
    let all_modules: HashSet<&str> = STD_MODULES
        .iter()
        .copied()
        .chain(source_modules.iter().copied())
        .collect();
    for item in STD_ITEMS {
        let full = format!("{}.{}", item.module, item.name);
        assert!(
            !all_modules.contains(full.as_str()),
            "std item `{full}` collides with a standard module of the same path"
        );
    }
}

#[test]
fn lookups_and_suggestions_match_table() {
    assert_eq!(lookup_fn("std.env.args"), Some(StdFn::EnvArgs));
    assert_eq!(lookup_fn("std.env.get"), Some(StdFn::EnvGet));
    assert_eq!(lookup_fn("std.env.current_exe"), Some(StdFn::EnvCurrentExe));
    assert_eq!(lookup_fn("std.io.read_stdin"), Some(StdFn::IoReadStdin));
    assert_eq!(
        lookup_fn("std.io.read_stdin_bytes"),
        Some(StdFn::IoReadStdinBytes)
    );
    assert_eq!(lookup_fn("std.io.read_line"), Some(StdFn::IoReadLine));
    assert_eq!(lookup_fn("std.io.write"), Some(StdFn::IoWrite));
    assert_eq!(lookup_fn("std.io.write_err"), Some(StdFn::IoWriteErr));
    assert_eq!(lookup_fn("std.io.flush"), Some(StdFn::IoFlush));
    assert_eq!(lookup_fn("std.fs.read_text"), Some(StdFn::FsReadText));
    assert_eq!(lookup_fn("std.fs.read_bytes"), Some(StdFn::FsReadBytes));
    assert_eq!(lookup_fn("std.fs.write_text"), Some(StdFn::FsWriteText));
    assert_eq!(lookup_fn("std.fs.write_bytes"), Some(StdFn::FsWriteBytes));
    assert_eq!(lookup_fn("std.fs.list_dir"), Some(StdFn::FsListDir));
    assert_eq!(lookup_fn("std.fs.exists"), Some(StdFn::FsExists));
    assert_eq!(lookup_fn("std.fs.is_file"), Some(StdFn::FsIsFile));
    assert_eq!(lookup_fn("std.fs.is_dir"), Some(StdFn::FsIsDir));
    assert_eq!(
        lookup_fn("std.fs.create_dir_all"),
        Some(StdFn::FsCreateDirAll)
    );
    assert_eq!(lookup_fn("std.fs.remove_file"), Some(StdFn::FsRemoveFile));
    assert_eq!(
        lookup_fn("std.fs.remove_dir_all"),
        Some(StdFn::FsRemoveDirAll)
    );
    assert_eq!(
        lookup_fn("std.fs.make_temp_dir"),
        Some(StdFn::FsMakeTempDir)
    );
    assert_eq!(
        lookup_fn("std.fs.canonicalize"),
        Some(StdFn::FsCanonicalize)
    );
    assert_eq!(lookup_fn("std.net.listen"), Some(StdFn::Net(NetFn::Listen)));
    assert_eq!(
        lookup_fn("std.net.connect"),
        Some(StdFn::Net(NetFn::Connect))
    );
    assert_eq!(lookup_fn("std.net.poller"), Some(StdFn::Net(NetFn::Poller)));
    assert_eq!(lookup_fn("std.net.TcpListener"), None);
    assert_eq!(lookup_fn("std.net.TcpStream"), None);
    assert_eq!(lookup_fn("std.net.Poller"), None);
    assert_eq!(lookup_fn("std.net.PollEvent"), None);
    assert_eq!(lookup_fn("std.process.exit"), Some(StdFn::ProcessExit));
    assert_eq!(
        lookup_fn("std.signal.catch_shutdown"),
        Some(StdFn::SignalCatchShutdown)
    );
    assert_eq!(
        lookup_fn("std.signal.shutdown_requested"),
        Some(StdFn::SignalShutdownRequested)
    );
    assert_eq!(lookup_fn("std.time.time"), Some(StdFn::TimeTime));
    assert_eq!(lookup_fn("std.time.time_ns"), Some(StdFn::TimeTimeNs));
    assert_eq!(lookup_fn("std.time.monotonic"), Some(StdFn::TimeMonotonic));
    assert_eq!(
        lookup_fn("std.time.monotonic_ns"),
        Some(StdFn::TimeMonotonicNs)
    );
    assert_eq!(lookup_fn("std.io.IoError"), None);

    assert_eq!(lookup_type("std.io.IoError"), Some(OpaqueKind::IoError));
    assert_eq!(
        lookup_type("std.net.TcpListener"),
        Some(OpaqueKind::TcpListener)
    );
    assert_eq!(
        lookup_type("std.net.TcpStream"),
        Some(OpaqueKind::TcpStream)
    );
    assert_eq!(lookup_type("std.net.Poller"), Some(OpaqueKind::Poller));
    assert_eq!(
        lookup_type("std.net.PollEvent"),
        Some(OpaqueKind::PollEvent)
    );
    assert_eq!(lookup_type("std.io.read_line"), None);
    assert_eq!(lookup_type("std.net.listen"), None);

    assert_eq!(
        lookup_item("std.io", "IoError").map(|i| i.kind),
        Some(StdItemKind::Type(OpaqueKind::IoError))
    );
    assert!(lookup_key("std.io.read_text").is_none());
    let suggestion = find_item_elsewhere("read_text", "std.io").expect("suggestion");
    assert_eq!(suggestion.module, "std.fs");
    assert_eq!(suggestion.name, "read_text");
}

#[test]
fn std_sources_builtin_trait_names_match_sema_builtins() {
    let sema_names: Vec<&str> = crate::traits::Builtin::ALL
        .iter()
        .map(|b| b.name())
        .collect();
    assert_eq!(
        typhoon_std_sources::BUILTIN_TRAIT_NAMES,
        sema_names.as_slice()
    );
}

#[test]
fn process_lookups_match_table() {
    assert_eq!(
        lookup_fn("std.process.command"),
        Some(StdFn::Process(ProcessFn::Command))
    );
    assert_eq!(lookup_fn("std.process.Command"), None);
    assert_eq!(lookup_fn("std.process.Output"), None);
    assert_eq!(lookup_fn("std.process.ExitStatus"), None);
    assert_eq!(
        lookup_type("std.process.Command"),
        Some(OpaqueKind::Command)
    );
    assert_eq!(lookup_type("std.process.Output"), Some(OpaqueKind::Output));
    assert_eq!(
        lookup_type("std.process.ExitStatus"),
        Some(OpaqueKind::ExitStatus)
    );
    assert_eq!(lookup_type("std.process.command"), None);
}
