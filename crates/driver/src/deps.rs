//! Binary format checks and dynamic dependency inspection (RFC-0007 §4.5).
//!
//! Reads ELF (`DT_NEEDED`) and Mach-O (`LC_LOAD_DYLIB`, `LC_LOAD_WEAK_DYLIB`,
//! `LC_REEXPORT_DYLIB`, `LC_LAZY_LOAD_DYLIB`, `LC_LOAD_UPWARD_DYLIB`) headers
//! directly in Rust, without spawning `ldd` or `otool`.

use std::path::Path;

use crate::DriverError;

/// Static Unix archive magic (`!<arch>\n`); thin archives (`!<thin>\n`) and
/// linker scripts are rejected (§4.5 #3).
const ARCHIVE_MAGIC: &[u8; 8] = b"!<arch>\n";

/// ELF magic bytes.
const ELF_MAGIC: &[u8; 4] = b"\x7fELF";

/// ELF64 class.
const ELF_CLASS_64: u8 = 2;
/// ELF little-endian data encoding.
const ELF_DATA_LE: u8 = 1;
/// ELF big-endian data encoding.
const ELF_DATA_BE: u8 = 2;
/// ELF relocatable object type (`ET_REL`).
const ET_REL: u16 = 1;
/// ELF loadable program header (`PT_LOAD`).
const PT_LOAD: u32 = 1;
/// ELF dynamic linking info (`PT_DYNAMIC`).
const PT_DYNAMIC: u32 = 2;
/// ELF dynamic section tags.
const DT_NULL: i64 = 0;
const DT_NEEDED: i64 = 1;
const DT_STRTAB: i64 = 5;

/// Mach-O 64-bit little-endian magic (`MH_MAGIC_64`).
const MH_MAGIC_64: u32 = 0xFEED_FACF;
/// Mach-O 32-bit little-endian magic (`MH_MAGIC`).
const MH_MAGIC_32: u32 = 0xFEED_FACE;
/// Mach-O relocatable object file type (`MH_OBJECT`).
const MH_OBJECT: u32 = 1;

/// Mach-O dynamic library load commands (§4.5 #2, §4.17 #8).
const LC_LOAD_DYLIB: u32 = 0x0000_000C;
const LC_LOAD_WEAK_DYLIB: u32 = 0x8000_0018;
const LC_REEXPORT_DYLIB: u32 = 0x8000_001F;
const LC_LAZY_LOAD_DYLIB: u32 = 0x0000_0020;
const LC_LOAD_UPWARD_DYLIB: u32 = 0x8000_0023;

/// Whether `bytes` begins with the standard static archive signature `!<arch>\n`
/// (rejecting thin archives and linker scripts, §4.5 #3).
pub(crate) fn is_valid_static_archive(bytes: &[u8]) -> bool {
    bytes.starts_with(ARCHIVE_MAGIC)
}

/// Whether `bytes` is a relocatable object file for the current target (§4.5 #3).
pub(crate) fn is_valid_relocatable_object(bytes: &[u8]) -> bool {
    if cfg!(target_os = "macos") {
        is_macho_relocatable(bytes)
    } else if cfg!(target_os = "linux") {
        is_elf_relocatable(bytes)
    } else {
        is_elf_relocatable(bytes) || is_macho_relocatable(bytes)
    }
}

/// Whether `bytes` is an ELF64 relocatable object (`ET_REL`).
pub(crate) fn is_elf_relocatable(bytes: &[u8]) -> bool {
    if bytes.len() < 20 || &bytes[0..4] != ELF_MAGIC || bytes[4] != ELF_CLASS_64 {
        return false;
    }
    let Some(le) = elf_is_le(bytes[5]) else {
        return false;
    };
    read_u16(bytes, 16, le) == Some(ET_REL)
}

/// Whether `bytes` is a Mach-O relocatable object (`MH_OBJECT`).
pub(crate) fn is_macho_relocatable(bytes: &[u8]) -> bool {
    if bytes.len() < 16 {
        return false;
    }
    let Some(magic) = read_u32(bytes, 0, true) else {
        return false;
    };
    if magic != MH_MAGIC_64 && magic != MH_MAGIC_32 {
        return false;
    }
    read_u32(bytes, 12, true) == Some(MH_OBJECT)
}

/// The dynamic dependencies a Typhoon binary is allowed to record on the
/// current target (RFC-0007 §4.5 #2).
pub(crate) fn allowed_dynamic_deps() -> &'static [&'static str] {
    if cfg!(target_os = "macos") {
        &["/usr/lib/libSystem.B.dylib"]
    } else if cfg!(target_os = "linux") {
        &[
            "libc.so.6",
            "libm.so.6",
            "libgcc_s.so.1",
            "libpthread.so.0",
            "libdl.so.2",
            "librt.so.1",
            "libutil.so.1",
            "ld-linux-x86-64.so.2",
            "ld-linux-aarch64.so.1",
        ]
    } else {
        &[]
    }
}

/// Reads the dynamic library dependencies recorded in the native executable at
/// `path` (RFC-0007 §4.5 #2).
///
/// # Errors
///
/// Returns an I/O error if `path` cannot be read or is not a recognised ELF or
/// Mach-O binary.
pub(crate) fn read_dynamic_deps(path: &Path) -> Result<Vec<String>, std::io::Error> {
    let bytes = std::fs::read(path)?;
    parse_dynamic_deps(&bytes)
        .map_err(|msg| std::io::Error::new(std::io::ErrorKind::InvalidData, msg))
}

/// Parses dynamic dependencies from raw ELF or Mach-O bytes.
pub(crate) fn parse_dynamic_deps(bytes: &[u8]) -> Result<Vec<String>, String> {
    if bytes.len() >= 4 && &bytes[0..4] == ELF_MAGIC {
        parse_elf_needed(bytes)
    } else if bytes.len() >= 4
        && matches!(read_u32(bytes, 0, true), Some(MH_MAGIC_64 | MH_MAGIC_32))
    {
        parse_macho_dylibs(bytes)
    } else {
        Err("unrecognised native executable format".to_string())
    }
}

/// Verifies that the native executable at `binary` depends dynamically only on
/// [`allowed_dynamic_deps`] (RFC-0007 §4.5 #2).
///
/// Deletes `binary` on any violation or unreadable binary so no non-conforming
/// output is left behind (fail-closed).
pub(crate) fn check_binary_deps(binary: &Path, user_inputs: &[String]) -> Result<(), DriverError> {
    let allowed = allowed_dynamic_deps();
    if allowed.is_empty() {
        return Ok(());
    }
    let deps = match read_dynamic_deps(binary) {
        Ok(deps) => deps,
        Err(err) => {
            let _ = std::fs::remove_file(binary);
            return Err(err.into());
        }
    };
    let Some(bad) = deps.iter().find(|dep| !allowed.contains(&dep.as_str())) else {
        return Ok(());
    };
    let _ = std::fs::remove_file(binary);
    let help = if user_inputs.is_empty() {
        "link only static code that needs no other shared library".to_string()
    } else {
        let joined = format_input_list(user_inputs);
        format!(
            "the program links {joined}; link only static code that needs no other shared library"
        )
    };
    let message = format!(
        "error: the linked binary depends on `{bad}`, which a Typhoon binary may not depend on\n\
         note: on this target, a Typhoon binary may depend only on {}\n\
         help: {help}",
        allowed.join(", ")
    );
    Err(DriverError::Compile(vec![message]))
}

/// Formats `["a", "b"]` as `` `a` and `b` ``.
fn format_input_list(inputs: &[String]) -> String {
    let quoted: Vec<String> = inputs.iter().map(|s| format!("`{s}`")).collect();
    match quoted.as_slice() {
        [] => String::new(),
        [only] => only.clone(),
        [a, b] => format!("{a} and {b}"),
        [head @ .., last] => format!("{}, and {last}", head.join(", ")),
    }
}

/// Parses `DT_NEEDED` entries from an ELF64 binary.
pub(crate) fn parse_elf_needed(bytes: &[u8]) -> Result<Vec<String>, String> {
    if bytes.len() < 64 || &bytes[0..4] != ELF_MAGIC || bytes[4] != ELF_CLASS_64 {
        return Err("invalid ELF64 header".to_string());
    }
    let le = elf_is_le(bytes[5]).ok_or_else(|| "invalid ELF endianness".to_string())?;
    let phoff = read_u64(bytes, 32, le).ok_or_else(|| "truncated ELF header".to_string())? as usize;
    let phentsize =
        read_u16(bytes, 54, le).ok_or_else(|| "truncated ELF header".to_string())? as usize;
    let phnum = read_u16(bytes, 56, le).ok_or_else(|| "truncated ELF header".to_string())? as usize;

    if phentsize < 56 && phnum > 0 {
        return Err("invalid ELF64 program header size".to_string());
    }

    let mut loads: Vec<(u64, u64, u64)> = Vec::new();
    let mut dynamic: Option<(usize, usize)> = None;

    for i in 0..phnum {
        let base = phoff
            .checked_add(i.checked_mul(phentsize).ok_or("ELF phdr overflow")?)
            .ok_or("ELF phdr overflow")?;
        let p_type = read_u32(bytes, base, le).ok_or("truncated ELF program header")?;
        let p_offset = base
            .checked_add(8)
            .and_then(|o| read_u64(bytes, o, le))
            .ok_or("truncated ELF program header")?;
        let p_vaddr = base
            .checked_add(16)
            .and_then(|o| read_u64(bytes, o, le))
            .ok_or("truncated ELF program header")?;
        let p_filesz = base
            .checked_add(32)
            .and_then(|o| read_u64(bytes, o, le))
            .ok_or("truncated ELF program header")?;
        if p_type == PT_LOAD {
            loads.push((p_vaddr, p_offset, p_filesz));
        } else if p_type == PT_DYNAMIC {
            dynamic = Some((p_offset as usize, p_filesz as usize));
        }
    }

    let Some((dyn_off, dyn_sz)) = dynamic else {
        // Static ELF binary with no PT_DYNAMIC segment.
        return Ok(Vec::new());
    };
    let dyn_end = dyn_off
        .checked_add(dyn_sz)
        .filter(|&end| end <= bytes.len())
        .ok_or("truncated ELF dynamic segment")?;

    let mut needed_offsets: Vec<u64> = Vec::new();
    let mut strtab_vaddr: Option<u64> = None;

    let mut pos = dyn_off;
    while let Some(next_pos) = pos.checked_add(16)
        && next_pos <= dyn_end
    {
        let d_tag = read_i64(bytes, pos, le).ok_or("truncated ELF dynamic entry")?;
        let d_val = pos
            .checked_add(8)
            .and_then(|o| read_u64(bytes, o, le))
            .ok_or("truncated ELF dynamic entry")?;
        pos = next_pos;
        if d_tag == DT_NULL {
            break;
        }
        if d_tag == DT_NEEDED {
            needed_offsets.push(d_val);
        } else if d_tag == DT_STRTAB {
            strtab_vaddr = Some(d_val);
        }
    }

    if needed_offsets.is_empty() {
        return Ok(Vec::new());
    }
    let strtab_vaddr = strtab_vaddr.ok_or("ELF dynamic segment missing DT_STRTAB")?;
    let strtab_off = vaddr_to_file_offset(&loads, strtab_vaddr)
        .ok_or("ELF DT_STRTAB outside PT_LOAD segments")?;

    let mut deps = Vec::with_capacity(needed_offsets.len());
    for off in needed_offsets {
        let start = strtab_off
            .checked_add(off as usize)
            .filter(|&s| s < bytes.len())
            .ok_or("ELF DT_NEEDED string offset out of bounds")?;
        let name =
            read_c_str(bytes, start, bytes.len()).ok_or("unterminated ELF DT_NEEDED string")?;
        deps.push(name);
    }
    Ok(deps)
}

/// Maps a virtual address to a file offset using the binary's `PT_LOAD` segments.
fn vaddr_to_file_offset(loads: &[(u64, u64, u64)], vaddr: u64) -> Option<usize> {
    for &(seg_vaddr, seg_offset, seg_filesz) in loads {
        if vaddr >= seg_vaddr && vaddr - seg_vaddr < seg_filesz {
            let file_off = seg_offset.checked_add(vaddr - seg_vaddr)?;
            return usize::try_from(file_off).ok();
        }
    }
    None
}

/// Parses `LC_LOAD*_DYLIB` and `LC_REEXPORT_DYLIB` commands from a Mach-O binary.
pub(crate) fn parse_macho_dylibs(bytes: &[u8]) -> Result<Vec<String>, String> {
    if bytes.len() < 28 {
        return Err("truncated Mach-O header".to_string());
    }
    let magic = read_u32(bytes, 0, true).ok_or("truncated Mach-O header")?;
    let header_size = match magic {
        MH_MAGIC_64 => 32usize,
        MH_MAGIC_32 => 28usize,
        _ => return Err("unsupported Mach-O magic".to_string()),
    };
    if bytes.len() < header_size {
        return Err("truncated Mach-O header".to_string());
    }
    let ncmds = read_u32(bytes, 16, true).ok_or("truncated Mach-O header")? as usize;
    let sizeofcmds = read_u32(bytes, 20, true).ok_or("truncated Mach-O header")? as usize;
    let cmds_end = header_size
        .checked_add(sizeofcmds)
        .filter(|&end| end <= bytes.len())
        .ok_or("truncated Mach-O load commands")?;

    let mut deps = Vec::new();
    let mut off = header_size;
    for _ in 0..ncmds {
        let Some(cmd_hdr_end) = off.checked_add(8) else {
            return Err("truncated Mach-O load command".to_string());
        };
        if cmd_hdr_end > cmds_end {
            return Err("truncated Mach-O load command".to_string());
        }
        let cmd = read_u32(bytes, off, true).ok_or("truncated Mach-O load command")?;
        let cmdsize = off
            .checked_add(4)
            .and_then(|o| read_u32(bytes, o, true))
            .ok_or("truncated Mach-O load command")? as usize;
        let cmd_end = off
            .checked_add(cmdsize)
            .filter(|&end| cmdsize >= 8 && end <= cmds_end)
            .ok_or("invalid Mach-O load command size")?;
        if matches!(
            cmd,
            LC_LOAD_DYLIB
                | LC_LOAD_WEAK_DYLIB
                | LC_REEXPORT_DYLIB
                | LC_LAZY_LOAD_DYLIB
                | LC_LOAD_UPWARD_DYLIB
        ) {
            if cmdsize < 24 {
                return Err("truncated Mach-O dylib_command".to_string());
            }
            let name_off = off
                .checked_add(8)
                .and_then(|o| read_u32(bytes, o, true))
                .ok_or("truncated dylib name")? as usize;
            let start = off
                .checked_add(name_off)
                .filter(|&s| s < cmd_end)
                .ok_or("Mach-O dylib name offset out of bounds")?;
            let name =
                read_c_str(bytes, start, cmd_end).ok_or("unterminated Mach-O dylib name")?;
            deps.push(name);
        }
        off = cmd_end;
    }
    Ok(deps)
}

fn elf_is_le(data_encoding: u8) -> Option<bool> {
    match data_encoding {
        ELF_DATA_LE => Some(true),
        ELF_DATA_BE => Some(false),
        _ => None,
    }
}

fn read_u16(bytes: &[u8], off: usize, le: bool) -> Option<u16> {
    let end = off.checked_add(2)?;
    let slice: [u8; 2] = bytes.get(off..end)?.try_into().ok()?;
    Some(if le {
        u16::from_le_bytes(slice)
    } else {
        u16::from_be_bytes(slice)
    })
}

fn read_u32(bytes: &[u8], off: usize, le: bool) -> Option<u32> {
    let end = off.checked_add(4)?;
    let slice: [u8; 4] = bytes.get(off..end)?.try_into().ok()?;
    Some(if le {
        u32::from_le_bytes(slice)
    } else {
        u32::from_be_bytes(slice)
    })
}

fn read_u64(bytes: &[u8], off: usize, le: bool) -> Option<u64> {
    let end = off.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(off..end)?.try_into().ok()?;
    Some(if le {
        u64::from_le_bytes(slice)
    } else {
        u64::from_be_bytes(slice)
    })
}

fn read_i64(bytes: &[u8], off: usize, le: bool) -> Option<i64> {
    let end = off.checked_add(8)?;
    let slice: [u8; 8] = bytes.get(off..end)?.try_into().ok()?;
    Some(if le {
        i64::from_le_bytes(slice)
    } else {
        i64::from_be_bytes(slice)
    })
}

fn read_c_str(bytes: &[u8], start: usize, limit: usize) -> Option<String> {
    let slice = bytes.get(start..limit)?;
    let nul = slice.iter().position(|&b| b == 0)?;
    Some(String::from_utf8_lossy(&slice[..nul]).into_owned())
}

#[cfg(test)]
#[path = "deps_tests.rs"]
mod tests;
