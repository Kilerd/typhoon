//! Unit tests for ELF/Mach-O dynamic dependency and archive/object format checks.

use super::{
    is_elf_relocatable, is_macho_relocatable, is_valid_static_archive, parse_elf_needed,
    parse_macho_dylibs,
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
