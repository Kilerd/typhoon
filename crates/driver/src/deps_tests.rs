//! Unit tests for ELF/Mach-O dynamic dependency and archive/object format checks.

use std::fs;
use std::process::Command;

use crate::temp::TempDir;
use crate::toolchain;

use super::{
    BinaryFormatError, check_binary_deps, is_elf_relocatable, is_macho_relocatable,
    is_valid_static_archive, parse_dynamic_deps, parse_elf_needed, parse_macho_dylibs,
};

#[test]
fn static_archive_magic_checks() {
    assert!(is_valid_static_archive(b"!<arch>\nrest"));
    assert!(!is_valid_static_archive(b"!<thin>\nrest"));
    assert!(!is_valid_static_archive(b"GROUP ( /usr/lib/libfoo.so )\n"));
    assert!(!is_valid_static_archive(b"INPUT(libfoo.so)"));
    assert!(!is_valid_static_archive(b""));
}

#[test]
fn relocatable_object_magic_checks() {
    // Minimal ELF64 LE ET_REL header.
    let mut elf_rel = vec![0u8; 20];
    elf_rel[0..4].copy_from_slice(b"\x7fELF");
    elf_rel[4] = 2; // 64-bit
    elf_rel[5] = 1; // LE
    elf_rel[16..18].copy_from_slice(&1u16.to_le_bytes()); // ET_REL
    assert!(is_elf_relocatable(&elf_rel));

    // ELF64 ET_DYN (shared object) must be rejected.
    let mut elf_dyn = elf_rel.clone();
    elf_dyn[16..18].copy_from_slice(&3u16.to_le_bytes());
    assert!(!is_elf_relocatable(&elf_dyn));

    // Minimal Mach-O 64-bit LE MH_OBJECT header.
    let mut macho_obj = vec![0u8; 16];
    macho_obj[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
    macho_obj[12..16].copy_from_slice(&1u32.to_le_bytes()); // MH_OBJECT
    assert!(is_macho_relocatable(&macho_obj));

    // Mach-O MH_DYLIB (filetype = 6) must be rejected.
    let mut macho_dylib = macho_obj.clone();
    macho_dylib[12..16].copy_from_slice(&6u32.to_le_bytes());
    assert!(!is_macho_relocatable(&macho_dylib));
}

#[test]
fn parses_synthetic_elf64_dt_needed() {
    // Layout:
    // 0..64:   ELF64 header (e_phoff=64, e_phentsize=56, e_phnum=2)
    // 64..120: PT_LOAD (vaddr=0x400000, offset=0, filesz=512)
    // 120..176: PT_DYNAMIC (offset=256, filesz=64)
    // 256..320: Elf64_Dyn[4]: DT_STRTAB(0x400180), DT_NEEDED(1), DT_NEEDED(11), DT_NULL
    // 384..:   "\0libc.so.6\0libssl.so.3\0" (vaddr = 0x400000 + 384 = 0x400180)
    let mut buf = vec![0u8; 512];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELF64
    buf[5] = 1; // LE
    buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    buf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    buf[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum

    // PT_LOAD at 64
    buf[64..68].copy_from_slice(&1u32.to_le_bytes()); // p_type = PT_LOAD
    buf[72..80].copy_from_slice(&0u64.to_le_bytes()); // p_offset
    buf[80..88].copy_from_slice(&0x400000u64.to_le_bytes()); // p_vaddr
    buf[96..104].copy_from_slice(&512u64.to_le_bytes()); // p_filesz

    // PT_DYNAMIC at 120
    buf[120..124].copy_from_slice(&2u32.to_le_bytes()); // p_type = PT_DYNAMIC
    buf[128..136].copy_from_slice(&256u64.to_le_bytes()); // p_offset
    buf[152..160].copy_from_slice(&64u64.to_le_bytes()); // p_filesz

    // Dyn entries at 256
    buf[256..264].copy_from_slice(&5i64.to_le_bytes()); // DT_STRTAB
    buf[264..272].copy_from_slice(&0x400180u64.to_le_bytes());
    buf[272..280].copy_from_slice(&1i64.to_le_bytes()); // DT_NEEDED
    buf[280..288].copy_from_slice(&1u64.to_le_bytes());
    buf[288..296].copy_from_slice(&1i64.to_le_bytes()); // DT_NEEDED
    buf[296..304].copy_from_slice(&11u64.to_le_bytes());
    buf[304..312].copy_from_slice(&0i64.to_le_bytes()); // DT_NULL

    let strtab = b"\0libc.so.6\0libssl.so.3\0";
    buf[384..384 + strtab.len()].copy_from_slice(strtab);

    let deps = parse_elf_needed(&buf).expect("valid ELF64");
    assert_eq!(deps, vec!["libc.so.6", "libssl.so.3"]);
}

#[test]
fn parses_synthetic_macho64_dylibs() {
    fn dylib_cmd(cmd: u32, path: &[u8]) -> Vec<u8> {
        let mut raw = Vec::new();
        let name_off = 24u32;
        let len = (name_off as usize + path.len() + 1).div_ceil(8) * 8;
        raw.extend_from_slice(&cmd.to_le_bytes());
        raw.extend_from_slice(&(len as u32).to_le_bytes());
        raw.extend_from_slice(&name_off.to_le_bytes());
        raw.resize(24, 0);
        raw.extend_from_slice(path);
        raw.push(0);
        raw.resize(len, 0);
        raw
    }

    let c1 = dylib_cmd(0x0000_000C, b"/usr/lib/libSystem.B.dylib");
    let c2 = dylib_cmd(0x8000_0018, b"/opt/homebrew/lib/libfoo.dylib");
    let sizeofcmds = (c1.len() + c2.len()) as u32;

    let mut buf = vec![0u8; 32];
    buf[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes()); // MH_MAGIC_64
    buf[16..20].copy_from_slice(&2u32.to_le_bytes()); // ncmds
    buf[20..24].copy_from_slice(&sizeofcmds.to_le_bytes());
    buf.extend_from_slice(&c1);
    buf.extend_from_slice(&c2);

    let deps = parse_macho_dylibs(&buf).expect("valid Mach-O 64");
    assert_eq!(
        deps,
        vec![
            "/usr/lib/libSystem.B.dylib",
            "/opt/homebrew/lib/libfoo.dylib"
        ]
    );
}

#[test]
fn malformed_headers_are_rejected_without_panicking() {
    // Truncated / unknown format.
    assert!(parse_dynamic_deps(b"").is_err());
    assert!(parse_dynamic_deps(b"not a binary").is_err());
    assert!(parse_elf_needed(b"\x7fELF").is_err());
    assert!(parse_macho_dylibs(&0xFEED_FACFu32.to_le_bytes()).is_err());

    // ELF32 (class = 1) must be rejected.
    let mut elf32 = vec![0u8; 64];
    elf32[0..4].copy_from_slice(b"\x7fELF");
    elf32[4] = 1;
    elf32[5] = 1;
    assert!(parse_elf_needed(&elf32).is_err());

    // ELF64 with overflowing / out-of-bounds phoff.
    let mut bad_phoff = vec![0u8; 64];
    bad_phoff[0..4].copy_from_slice(b"\x7fELF");
    bad_phoff[4] = 2;
    bad_phoff[5] = 1;
    bad_phoff[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    bad_phoff[54..56].copy_from_slice(&56u16.to_le_bytes());
    bad_phoff[56..58].copy_from_slice(&1u16.to_le_bytes());
    assert!(parse_elf_needed(&bad_phoff).is_err());

    // ELF64 with DT_STRTAB outside PT_LOAD.
    let mut bad_strtab = vec![0u8; 256];
    bad_strtab[0..4].copy_from_slice(b"\x7fELF");
    bad_strtab[4] = 2;
    bad_strtab[5] = 1;
    bad_strtab[32..40].copy_from_slice(&64u64.to_le_bytes());
    bad_strtab[54..56].copy_from_slice(&56u16.to_le_bytes());
    bad_strtab[56..58].copy_from_slice(&1u16.to_le_bytes());
    bad_strtab[64..68].copy_from_slice(&2u32.to_le_bytes()); // PT_DYNAMIC
    bad_strtab[72..80].copy_from_slice(&128u64.to_le_bytes());
    bad_strtab[96..104].copy_from_slice(&48u64.to_le_bytes());
    bad_strtab[128..136].copy_from_slice(&5i64.to_le_bytes()); // DT_STRTAB
    bad_strtab[136..144].copy_from_slice(&0x9999u64.to_le_bytes());
    bad_strtab[144..152].copy_from_slice(&1i64.to_le_bytes()); // DT_NEEDED
    bad_strtab[152..160].copy_from_slice(&1u64.to_le_bytes());
    assert!(parse_elf_needed(&bad_strtab).is_err());

    // Mach-O fat binary (0xCAFEBABE) must be rejected.
    let mut fat = vec![0u8; 32];
    fat[0..4].copy_from_slice(&0xCAFE_BABEu32.to_be_bytes());
    assert!(parse_dynamic_deps(&fat).is_err());

    // Mach-O with cmdsize < 8.
    let mut small_cmd = vec![0u8; 48];
    small_cmd[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
    small_cmd[16..20].copy_from_slice(&1u32.to_le_bytes());
    small_cmd[20..24].copy_from_slice(&16u32.to_le_bytes());
    small_cmd[32..36].copy_from_slice(&0x0000_000Cu32.to_le_bytes());
    small_cmd[36..40].copy_from_slice(&4u32.to_le_bytes());
    assert!(parse_macho_dylibs(&small_cmd).is_err());

    // Mach-O dylib with name_off out of bounds.
    let mut bad_name = vec![0u8; 64];
    bad_name[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes());
    bad_name[16..20].copy_from_slice(&1u32.to_le_bytes());
    bad_name[20..24].copy_from_slice(&32u32.to_le_bytes());
    bad_name[32..36].copy_from_slice(&0x0000_000Cu32.to_le_bytes());
    bad_name[36..40].copy_from_slice(&32u32.to_le_bytes());
    bad_name[40..44].copy_from_slice(&999u32.to_le_bytes());
    assert!(parse_macho_dylibs(&bad_name).is_err());
}

#[test]
fn check_binary_deps_deletes_unreadable_or_truncated_output() {
    let dir = TempDir::new("typhoon-deps-corrupt").expect("temp dir");
    let bad = dir.path().join("corrupt_bin");
    fs::write(&bad, b"\x7fELFtruncated").expect("write corrupt binary");
    assert!(bad.is_file());

    let err = check_binary_deps(&bad, &[]).expect_err("truncated binary must fail");
    assert!(
        err.to_string().contains("invalid ELF64 header"),
        "got: {err}"
    );
    assert!(
        !bad.exists(),
        "fail-closed check must delete unreadable output binary"
    );
}

/// Links a throwaway executable against a throwaway shared library and verifies
/// that the dynamic-dependency check (§4.5 #2) rejects it and deletes the output.
#[test]
fn dynamic_dependency_check_rejects_extra_shared_library_and_deletes_output() {
    let dir = TempDir::new("typhoon-deps-shared").expect("temp dir");
    let clang = toolchain::clang();

    let lib_c = dir.path().join("throwaway.c");
    fs::write(&lib_c, "int throwaway_val(void) { return 7; }\n").expect("write lib_c");
    let main_c = dir.path().join("main.c");
    fs::write(
        &main_c,
        "int throwaway_val(void);\nint main(void) { return throwaway_val() - 7; }\n",
    )
    .expect("write main_c");

    let (lib_name, shared_flag) = if cfg!(target_os = "macos") {
        ("libthrowaway.dylib", "-dynamiclib")
    } else {
        ("libthrowaway.so", "-shared")
    };
    let lib_path = dir.path().join(lib_name);
    let exe_path = dir.path().join("throwaway_exe");

    let mut build_lib = Command::new(&clang);
    build_lib.args([shared_flag, "-fPIC"]).arg(&lib_c);
    if cfg!(target_os = "macos") {
        build_lib.args(["-install_name", "@rpath/libthrowaway.dylib"]);
    }
    let res = build_lib
        .arg("-o")
        .arg(&lib_path)
        .output()
        .expect("clang shared");
    assert!(
        res.status.success(),
        "building shared lib failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    let res = Command::new(&clang)
        .arg(&main_c)
        .arg(&lib_path)
        .arg("-o")
        .arg(&exe_path)
        .output()
        .expect("clang exe");
    assert!(
        res.status.success(),
        "building throwaway exe failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    assert!(exe_path.is_file());

    let err = check_binary_deps(&exe_path, &["vendor/libthrowaway.a".to_string()])
        .expect_err("extra shared library must be rejected");
    let rendered = err.to_string();
    assert!(
        rendered.contains("libthrowaway"),
        "expected shared lib name in error:\n{rendered}"
    );
    assert!(
        rendered.contains("which a Typhoon binary may not depend on"),
        "got:\n{rendered}"
    );
    assert!(
        !exe_path.exists(),
        "non-conforming output binary must be deleted"
    );
}

#[test]
fn rejects_truncated_elf_pt_load_segment() {
    // Same layout as `parses_synthetic_elf64_dt_needed`, then drop the last
    // 64 bytes so PT_LOAD's `p_offset + p_filesz` (512) exceeds file length (448)
    // while headers, PT_DYNAMIC, and DT_STRTAB remain intact.
    let mut buf = vec![0u8; 512];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELF64
    buf[5] = 1; // LE
    buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    buf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    buf[56..58].copy_from_slice(&2u16.to_le_bytes()); // e_phnum

    // PT_LOAD: p_offset = 0, p_vaddr = 0x400000, p_filesz = 512
    buf[64..68].copy_from_slice(&1u32.to_le_bytes());
    buf[72..80].copy_from_slice(&0u64.to_le_bytes());
    buf[80..88].copy_from_slice(&0x400000u64.to_le_bytes());
    buf[96..104].copy_from_slice(&512u64.to_le_bytes());

    // PT_DYNAMIC: p_offset = 256, p_filesz = 64
    buf[120..124].copy_from_slice(&2u32.to_le_bytes());
    buf[128..136].copy_from_slice(&256u64.to_le_bytes());
    buf[152..160].copy_from_slice(&64u64.to_le_bytes());

    buf[256..264].copy_from_slice(&5i64.to_le_bytes()); // DT_STRTAB
    buf[264..272].copy_from_slice(&0x400180u64.to_le_bytes());
    buf[272..280].copy_from_slice(&1i64.to_le_bytes()); // DT_NEEDED
    buf[280..288].copy_from_slice(&1u64.to_le_bytes());
    buf[288..296].copy_from_slice(&0i64.to_le_bytes()); // DT_NULL

    let strtab = b"\0libc.so.6\0";
    buf[384..384 + strtab.len()].copy_from_slice(strtab);

    assert_eq!(parse_elf_needed(&buf), Ok(vec!["libc.so.6".to_string()]));

    buf.truncate(buf.len() - 64);
    assert_eq!(
        parse_elf_needed(&buf),
        Err(BinaryFormatError::TruncatedElf(
            "truncated ELF PT_LOAD segment"
        ))
    );
}

#[test]
fn accepts_elf_bss_only_pt_load_with_zero_filesz() {
    // A stripped ELF binary may carry a BSS-only PT_LOAD (p_filesz == 0) whose
    // p_offset points past EOF; it has no file-backed bytes to truncate.
    let mut buf = vec![0u8; 256];
    buf[0..4].copy_from_slice(b"\x7fELF");
    buf[4] = 2; // ELF64
    buf[5] = 1; // LE
    buf[32..40].copy_from_slice(&64u64.to_le_bytes()); // e_phoff
    buf[54..56].copy_from_slice(&56u16.to_le_bytes()); // e_phentsize
    buf[56..58].copy_from_slice(&1u16.to_le_bytes()); // e_phnum

    // PT_LOAD: p_offset = 4096 (> file len 256), p_filesz = 0
    buf[64..68].copy_from_slice(&1u32.to_le_bytes());
    buf[72..80].copy_from_slice(&4096u64.to_le_bytes());
    buf[80..88].copy_from_slice(&0x600000u64.to_le_bytes());
    buf[96..104].copy_from_slice(&0u64.to_le_bytes());

    assert_eq!(parse_elf_needed(&buf), Ok(Vec::new()));
}

#[test]
fn rejects_truncated_macho_segments() {
    // Mach-O 64 with one LC_SEGMENT_64 whose fileoff + filesize = 256.
    let mut seg64 = vec![0u8; 72];
    seg64[0..4].copy_from_slice(&0x0000_0019u32.to_le_bytes()); // LC_SEGMENT_64
    seg64[4..8].copy_from_slice(&72u32.to_le_bytes()); // cmdsize
    seg64[40..48].copy_from_slice(&0u64.to_le_bytes()); // fileoff
    seg64[48..56].copy_from_slice(&256u64.to_le_bytes()); // filesize

    let mut m64 = vec![0u8; 32];
    m64[0..4].copy_from_slice(&0xFEED_FACFu32.to_le_bytes()); // MH_MAGIC_64
    m64[16..20].copy_from_slice(&1u32.to_le_bytes()); // ncmds
    m64[20..24].copy_from_slice(&(seg64.len() as u32).to_le_bytes());
    m64.extend_from_slice(&seg64);
    m64.resize(256, 0);

    assert_eq!(parse_macho_dylibs(&m64), Ok(Vec::new()));
    m64.truncate(256 - 64);
    assert_eq!(
        parse_macho_dylibs(&m64),
        Err(BinaryFormatError::TruncatedMachO(
            "truncated Mach-O segment"
        ))
    );

    // Mach-O 32 with one LC_SEGMENT whose fileoff + filesize = 256.
    let mut seg32 = vec![0u8; 56];
    seg32[0..4].copy_from_slice(&0x0000_0001u32.to_le_bytes()); // LC_SEGMENT
    seg32[4..8].copy_from_slice(&56u32.to_le_bytes()); // cmdsize
    seg32[32..36].copy_from_slice(&0u32.to_le_bytes()); // fileoff
    seg32[36..40].copy_from_slice(&256u32.to_le_bytes()); // filesize

    let mut m32 = vec![0u8; 28];
    m32[0..4].copy_from_slice(&0xFEED_FACEu32.to_le_bytes()); // MH_MAGIC_32
    m32[16..20].copy_from_slice(&1u32.to_le_bytes()); // ncmds
    m32[20..24].copy_from_slice(&(seg32.len() as u32).to_le_bytes());
    m32.extend_from_slice(&seg32);
    m32.resize(256, 0);

    assert_eq!(parse_macho_dylibs(&m32), Ok(Vec::new()));
    m32.truncate(256 - 64);
    assert_eq!(
        parse_macho_dylibs(&m32),
        Err(BinaryFormatError::TruncatedMachO(
            "truncated Mach-O segment"
        ))
    );
}

/// Truncating the final 64 bytes of a real native executable (within the last
/// segment while keeping headers intact) must be rejected and deleted.
#[test]
fn check_binary_deps_rejects_tail_truncated_native_binary_and_deletes_output() {
    let dir = TempDir::new("typhoon-deps-tail-trunc").expect("temp dir");
    let clang = toolchain::clang();

    let main_c = dir.path().join("main.c");
    fs::write(&main_c, "int main(void) { return 0; }\n").expect("write main.c");
    let exe_path = dir.path().join("intact_exe");
    let res = Command::new(&clang)
        .arg(&main_c)
        .arg("-o")
        .arg(&exe_path)
        .output()
        .expect("clang exe");
    assert!(
        res.status.success(),
        "building intact exe failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );

    // Intact binary passes the check.
    check_binary_deps(&exe_path, &[]).expect("intact binary must pass");

    // Truncate 64 bytes off the end of the last file-backed segment (so headers
    // and dynamic tables stay intact, matching the tail-truncation case).
    let mut raw = fs::read(&exe_path).expect("read exe");
    let last_seg_end = if raw.starts_with(b"\x7fELF") && raw.len() >= 64 {
        let phoff = u64::from_le_bytes(raw[32..40].try_into().unwrap()) as usize;
        let phentsize = u16::from_le_bytes(raw[54..56].try_into().unwrap()) as usize;
        let phnum = u16::from_le_bytes(raw[56..58].try_into().unwrap()) as usize;
        (0..phnum)
            .filter_map(|i| {
                let b = phoff + i * phentsize;
                let p_type = u32::from_le_bytes(raw[b..b + 4].try_into().unwrap());
                (p_type == 1).then(|| {
                    let off = u64::from_le_bytes(raw[b + 8..b + 16].try_into().unwrap()) as usize;
                    let sz = u64::from_le_bytes(raw[b + 32..b + 40].try_into().unwrap()) as usize;
                    off + sz
                })
            })
            .max()
            .expect("ELF executable has at least one PT_LOAD segment")
    } else {
        raw.len()
    };
    assert!(last_seg_end > 64);
    raw.truncate(last_seg_end - 64);

    let trunc_path = dir.path().join("truncated_exe");
    fs::write(&trunc_path, &raw).expect("write truncated exe");
    assert!(trunc_path.is_file());

    let err = check_binary_deps(&trunc_path, &[])
        .expect_err("binary with truncated last segment must be rejected");
    let expected = if cfg!(target_os = "macos") {
        "truncated Mach-O segment"
    } else {
        "truncated ELF PT_LOAD segment"
    };
    assert!(
        err.to_string().contains(expected),
        "expected `{expected}`, got: {err}"
    );
    assert!(
        !trunc_path.exists(),
        "truncated binary must be deleted by check_binary_deps"
    );
}
