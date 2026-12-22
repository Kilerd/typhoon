//! Unit tests for `env_native` (`std.env.current_exe`, RFC-0017 §4.8 #6).

use super::current_exe_bytes;

#[test]
fn current_exe_returns_valid_utf8_existing_path() {
    let bytes = current_exe_bytes().expect("current_exe should succeed");
    assert!(!bytes.is_empty());
    let path_str = std::str::from_utf8(&bytes).expect("current_exe path should be valid UTF-8");
    assert!(
        path_str.starts_with('/'),
        "expected absolute executable path, got: {path_str}"
    );
    assert!(
        std::path::Path::new(path_str).is_file(),
        "expected current_exe to point at an existing file: {path_str}"
    );
}
