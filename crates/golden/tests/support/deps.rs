//! The shared libraries that an executable needs (RFC-0007 §4.5 #2), as the
//! tools of the system list them.
//!
//! The compiler refuses to link a program that needs any other library, by
//! reading the file itself (`compiler/driver/deps.ty`). This is the same list
//! checked independently of it.

use std::path::Path;
use std::process::Command;

use libtest_mimic::{Failed, Trial};

use super::build::output;

/// All that a Typhoon program may need, as `ldd` or `otool -L` names it. The
/// Boehm GC is not here: it is linked statically (DESIGN §5.1).
const SYSTEM_LIBS: &[&str] = if cfg!(target_os = "macos") {
    &["/usr/lib/libSystem.B.dylib"]
} else {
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
        // From the kernel, not from a file.
        "linux-vdso.so.1",
    ]
};

/// The library that every program needs. A list without it was not understood.
const ALWAYS: &str = SYSTEM_LIBS[0];

/// Checks that `binary` needs nothing but libraries of the system.
pub(super) fn assert_system_only(binary: &Path) {
    let mut command = if cfg!(target_os = "macos") {
        let mut otool = Command::new("otool");
        otool.arg("-L");
        otool
    } else {
        Command::new("ldd")
    };
    let out = output(command.arg(binary));
    let listed = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{command:?} ended with {}:\n{listed}{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    if let Err(problem) = check(&libraries(&listed)) {
        panic!("{}: {problem}\n{listed}", binary.display());
    }
}

/// Whether `names` are the libraries of a program that only needs the system.
fn check(names: &[&str]) -> Result<(), String> {
    if let Some(other) = names.iter().find(|name| !SYSTEM_LIBS.contains(name)) {
        return Err(format!("needs `{other}`, which is not part of the system"));
    }
    if !names.contains(&ALWAYS) {
        return Err(format!("`{ALWAYS}` is not among its libraries"));
    }
    Ok(())
}

/// The names in the output of `otool -L`: the first word of each line after the
/// path of the executable.
#[cfg(target_os = "macos")]
fn libraries(listed: &str) -> Vec<&str> {
    let lines = listed.lines().skip(1);
    lines
        .filter_map(|line| line.split_whitespace().next())
        .collect()
}

/// The names in the output of `ldd`: the first word of each line, which is a
/// name, or for the dynamic linker the path of the file.
#[cfg(not(target_os = "macos"))]
fn libraries(listed: &str) -> Vec<&str> {
    listed
        .lines()
        .filter_map(|line| line.split_whitespace().next())
        .map(|name| name.rsplit('/').next().unwrap_or(name))
        .collect()
}

/// Checks that the output of the tool of this system is understood, and that a
/// library too many is found in it.
pub(super) fn trials() -> Vec<Trial> {
    vec![Trial::test("harness/deps/listed", listed_check)]
}

#[cfg(target_os = "macos")]
const LISTED: &str = "\
/tmp/hello:
\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1356.0.0)
";
#[cfg(target_os = "macos")]
const OTHERS: &[&str] = &[
    "\t/opt/homebrew/opt/bdw-gc/lib/libgc.1.dylib (compatibility version 7.0.0, current version 7.5.0)\n",
    "\t@rpath/libSystem.B.dylib (compatibility version 1.0.0, current version 1.0.0)\n",
];

#[cfg(not(target_os = "macos"))]
const LISTED: &str = "\
\tlinux-vdso.so.1 (0x00007ffd8b5f2000)
\tlibgcc_s.so.1 => /lib/x86_64-linux-gnu/libgcc_s.so.1 (0x00007f1c2a000000)
\tlibm.so.6 => /lib/x86_64-linux-gnu/libm.so.6 (0x00007f1c29f00000)
\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f1c29c00000)
\t/lib64/ld-linux-x86-64.so.2 (0x00007f1c2a200000)
";
#[cfg(not(target_os = "macos"))]
const OTHERS: &[&str] = &[
    "\tlibgc.so.1 => /lib/x86_64-linux-gnu/libgc.so.1 (0x00007f1c2a100000)\n",
    "\tlibthrowaway.so => not found\n",
    "\t/opt/lib/libother.so (0x00007f1c2a100000)\n",
];

fn listed_check() -> Result<(), Failed> {
    check(&libraries(LISTED))?;
    for other in OTHERS {
        let more = format!("{LISTED}{other}");
        match check(&libraries(&more)) {
            Err(problem) if problem.contains("is not part of the system") => {}
            found => return Err(Failed::from(format!("{more}gave {found:?}"))),
        }
    }
    for nothing in ["", "\tstatically linked\n", "/tmp/hello:\n"] {
        if check(&libraries(nothing)).is_ok() {
            return Err(Failed::from(format!("accepted {nothing:?}")));
        }
    }
    Ok(())
}
