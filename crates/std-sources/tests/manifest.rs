//! Permanent manifest invariants for `typhoon-std-sources`
//! (RFC-0012 §4.1 #4, §4.9 #2).

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use typhoon_std_sources::{STD_SOURCE_MODULES, StdSourceModule, StdSources, Targets};

const BUILTIN_TRAITS: &[&str] = &[
    "Eq", "Ord", "Hash", "Repr", "Add", "Sub", "Mul", "Div", "FloorDiv", "Mod", "Neg",
];

fn collect_disk_std_files(root: &Path, dir: &Path, out: &mut BTreeMap<String, String>) {
    let entries = fs::read_dir(dir).expect("read std directory");
    for entry in entries {
        let path = entry.expect("dir entry").path();
        if path.is_dir() {
            collect_disk_std_files(root, &path, out);
            continue;
        }
        if path.extension().and_then(|e| e.to_str()) != Some("ty") {
            continue;
        }
        let rel = path
            .strip_prefix(root)
            .expect("within root")
            .to_string_lossy()
            .replace('\\', "/");
        let stem_rel = rel.strip_suffix(".ty").expect(".ty suffix");
        let dotted = format!("std.{}", stem_rel.replace('/', "."));
        let display = format!("<std>/{rel}");
        out.insert(dotted, display);
    }
}

fn is_valid_segment(seg: &str) -> bool {
    let mut chars = seg.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
        && seg != "self"
        && seg != "Self"
        && seg != "__init__"
        && !BUILTIN_TRAITS.contains(&seg)
}

#[test]
fn production_manifest_matches_disk_files_and_invariants() {
    let prod = StdSources::production();
    assert_eq!(prod.0, STD_SOURCE_MODULES);

    let std_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("std");
    let mut on_disk = BTreeMap::new();
    if std_dir.exists() {
        collect_disk_std_files(&std_dir, &std_dir, &mut on_disk);
    }

    let mut manifest = BTreeMap::new();
    let mut prev_path: Option<&str> = None;
    for entry in STD_SOURCE_MODULES {
        if let Some(prev) = prev_path {
            assert!(
                prev < entry.path,
                "STD_SOURCE_MODULES must be sorted with unique paths: `{prev}` vs `{}`",
                entry.path
            );
        }
        prev_path = Some(entry.path);

        let rest = entry
            .path
            .strip_prefix("std.")
            .unwrap_or_else(|| panic!("path `{}` must start with `std.`", entry.path));
        let segments: Vec<&str> = rest.split('.').collect();
        assert!(!segments.is_empty(), "empty module path `{}`", entry.path);
        for seg in &segments {
            assert!(
                is_valid_segment(seg),
                "invalid path segment `{seg}` in `{}`",
                entry.path
            );
        }
        let expected_display = format!("<std>/{}.ty", segments.join("/"));
        assert_eq!(
            entry.display_name, expected_display,
            "unexpected display_name for `{}`",
            entry.path
        );
        let inserted = manifest.insert(entry.path.to_string(), entry.display_name.to_string());
        assert!(inserted.is_none(), "duplicate path `{}`", entry.path);
    }

    assert_eq!(
        manifest, on_disk,
        "STD_SOURCE_MODULES must be a 1-to-1 bijection with crates/std-sources/std/**/*.ty"
    );
}

#[test]
fn std_sources_lookup_helpers() {
    static TABLE: &[StdSourceModule] = &[
        StdSourceModule {
            path: "std.alpha",
            display_name: "<std>/alpha.ty",
            source: "",
            targets: Targets::Both,
        },
        StdSourceModule {
            path: "std.alpha.sub",
            display_name: "<std>/alpha/sub.ty",
            source: "",
            targets: Targets::Both,
        },
        StdSourceModule {
            path: "std.alpha.sub.deep",
            display_name: "<std>/alpha/sub/deep.ty",
            source: "",
            targets: Targets::NativeOnly,
        },
        StdSourceModule {
            path: "std.beta.only",
            display_name: "<std>/beta/only.ty",
            source: "",
            targets: Targets::Both,
        },
    ];
    let sources = StdSources(TABLE);
    assert_eq!(
        sources.find("std.alpha.sub").map(|m| m.display_name),
        Some("<std>/alpha/sub.ty")
    );
    assert!(sources.find("std.beta").is_none());
    assert_eq!(
        sources.first_with_prefix("std.beta").map(|m| m.path),
        Some("std.beta.only")
    );
    assert!(sources.first_with_prefix("std.alp").is_none());
    assert_eq!(sources.direct_submodules("std.alpha"), vec!["sub"]);
    assert_eq!(sources.direct_submodules("std.alpha.sub"), vec!["deep"]);
    assert!(sources.direct_submodules("std.beta.only").is_empty());
}
