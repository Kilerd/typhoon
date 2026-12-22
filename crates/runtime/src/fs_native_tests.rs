//! Pure-function unit tests for `fs_native` helpers (RFC-0017 §4.8, §4.11 #2).
//!
//! All dangerous `remove_dir_all` paths (`"/"`, `"///"`, `"."`, `".."`, `"./"`,
//! `"../"`, `"a/."`, `"a/.."`, `""`, embedded NUL) are verified purely against
//! [`parse_remove_dir_target`] with zero filesystem I/O.

use super::{
    RemoveDirTarget, build_temp_dir_template, create_dir_parent, is_valid_temp_prefix,
    parse_remove_dir_target, strip_all_trailing_slashes, strip_trailing_slashes_keep_root,
};
use crate::io::IoErrKind;

#[test]
fn strip_trailing_slashes_helpers_preserve_semantics() {
    assert_eq!(strip_trailing_slashes_keep_root(b"/"), b"/");
    assert_eq!(strip_trailing_slashes_keep_root(b"///"), b"/");
    assert_eq!(strip_trailing_slashes_keep_root(b"/a/b///"), b"/a/b");
    assert_eq!(strip_trailing_slashes_keep_root(b"a/b/"), b"a/b");
    assert_eq!(strip_trailing_slashes_keep_root(b"./"), b".");

    assert_eq!(strip_all_trailing_slashes(b"/"), b"");
    assert_eq!(strip_all_trailing_slashes(b"///"), b"");
    assert_eq!(strip_all_trailing_slashes(b"link/"), b"link");
    assert_eq!(strip_all_trailing_slashes(b"link//"), b"link");
}

#[test]
fn create_dir_parent_stops_at_root_and_dot() {
    assert_eq!(create_dir_parent(b"a/b/c"), Some(&b"a/b"[..]));
    assert_eq!(create_dir_parent(b"a//b"), Some(&b"a"[..]));
    assert_eq!(create_dir_parent(b"/a/b"), Some(&b"/a"[..]));
    assert_eq!(create_dir_parent(b"/a"), None);
    assert_eq!(create_dir_parent(b"a"), None);
    assert_eq!(create_dir_parent(b"./a"), None);
    assert_eq!(create_dir_parent(b"/"), None);
    assert_eq!(create_dir_parent(b"."), None);
}

#[test]
fn parse_remove_dir_target_rejects_dangerous_paths_without_disk_io() {
    // Empty and embedded NUL map to NotFound.
    assert_eq!(parse_remove_dir_target(b""), Err(IoErrKind::NotFound));
    assert_eq!(parse_remove_dir_target(b"a\0b"), Err(IoErrKind::NotFound));

    // Root and dot/dotdot components map to Other before touching disk.
    for dangerous in [
        &b"/"[..],
        b"///",
        b".",
        b"..",
        b"./",
        b"../",
        b".///",
        b"..///",
        b"a/.",
        b"a/..",
        b"a/.//",
        b"a/..//",
        b"/.",
        b"/..",
        b"///.",
        b"///..",
    ] {
        assert_eq!(
            parse_remove_dir_target(dangerous),
            Err(IoErrKind::Other),
            "expected Other for {:?}",
            String::from_utf8_lossy(dangerous)
        );
    }
}

#[test]
fn parse_remove_dir_target_strips_trailing_slashes_and_splits_parent() {
    assert_eq!(
        parse_remove_dir_target(b"link"),
        Ok(RemoveDirTarget {
            normalized: b"link",
            parent: b".",
            base: b"link",
        })
    );
    assert_eq!(
        parse_remove_dir_target(b"link/"),
        Ok(RemoveDirTarget {
            normalized: b"link",
            parent: b".",
            base: b"link",
        })
    );
    assert_eq!(
        parse_remove_dir_target(b"link//"),
        Ok(RemoveDirTarget {
            normalized: b"link",
            parent: b".",
            base: b"link",
        })
    );
    assert_eq!(
        parse_remove_dir_target(b"/tmp/dir///"),
        Ok(RemoveDirTarget {
            normalized: b"/tmp/dir",
            parent: b"/tmp",
            base: b"dir",
        })
    );
    assert_eq!(
        parse_remove_dir_target(b"/dir"),
        Ok(RemoveDirTarget {
            normalized: b"/dir",
            parent: b"/",
            base: b"dir",
        })
    );
    assert_eq!(
        parse_remove_dir_target(b"a//b/"),
        Ok(RemoveDirTarget {
            normalized: b"a//b",
            parent: b"a",
            base: b"b",
        })
    );
}

#[test]
fn temp_dir_prefix_and_template_validation() {
    assert!(is_valid_temp_prefix(b""));
    assert!(is_valid_temp_prefix(b"typhoon-run-"));
    assert!(is_valid_temp_prefix(b"a.b"));
    assert!(!is_valid_temp_prefix(b"/"));
    assert!(!is_valid_temp_prefix(b"a/b"));
    assert!(!is_valid_temp_prefix(b".."));
    assert!(!is_valid_temp_prefix(b"a..b"));
    assert!(!is_valid_temp_prefix(b"bad\0p"));

    // Unset or empty TMPDIR falls back to /tmp.
    assert_eq!(
        build_temp_dir_template(b"p-", None),
        Ok((b"/tmp".to_vec(), b"/tmp/p-XXXXXX\0".to_vec()))
    );
    assert_eq!(
        build_temp_dir_template(b"", Some(b"")),
        Ok((b"/tmp".to_vec(), b"/tmp/XXXXXX\0".to_vec()))
    );

    // TMPDIR="/" must not produce a leading double slash "//".
    assert_eq!(
        build_temp_dir_template(b"p-", Some(b"/")),
        Ok((b"/".to_vec(), b"/p-XXXXXX\0".to_vec()))
    );
    assert_eq!(
        build_temp_dir_template(b"p-", Some(b"///")),
        Ok((b"/".to_vec(), b"/p-XXXXXX\0".to_vec()))
    );

    // Trailing slashes stripped from normal TMPDIR.
    assert_eq!(
        build_temp_dir_template(b"run-", Some(b"/var/tmp///")),
        Ok((b"/var/tmp".to_vec(), b"/var/tmp/run-XXXXXX\0".to_vec()))
    );

    // Invalid UTF-8 TMPDIR fails before mkdtemp with InvalidUtf8.
    assert_eq!(
        build_temp_dir_template(b"run-", Some(b"/tmp/\xffbad")),
        Err(IoErrKind::InvalidUtf8)
    );

    // Invalid prefix rejected before checking TMPDIR.
    assert_eq!(
        build_temp_dir_template(b"../escape", Some(b"/tmp/\xffbad")),
        Err(IoErrKind::Other)
    );
}
