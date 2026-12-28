//! The shared libraries that an executable needs (RFC-0007 §4.5 #2), as the
//! tools of the system list them.
//!
//! The compiler refuses to link a program that needs any other library, by
//! reading the file itself (`compiler/driver/deps.ty`). This is the same list
//! checked independently of it: `readelf -d` names what the file asks for and
//! `ldd` the files that this makes the system load, `otool -L` is both on macOS.
//!
//! Their output is read strictly. A line that is not understood, or a name that
//! is only nearly one of the list, is an error.

use std::path::Path;
use std::process::Command;

use libtest_mimic::{Failed, Trial};

use super::build::output;

/// All that a program may need on Linux. The Boehm GC is not here: it is linked
/// statically (DESIGN §5.1).
const LINUX_LIBS: &[&str] = &[
    "libc.so.6",
    "libm.so.6",
    "libgcc_s.so.1",
    "libpthread.so.0",
    "libdl.so.2",
    "librt.so.1",
    "libutil.so.1",
    "ld-linux-x86-64.so.2",
    "ld-linux-aarch64.so.1",
];

/// Where a Linux system has them.
const LINUX_DIRS: &[&str] = &[
    "/lib",
    "/lib64",
    "/lib/x86_64-linux-gnu",
    "/lib/aarch64-linux-gnu",
    "/usr/lib",
    "/usr/lib64",
    "/usr/lib/x86_64-linux-gnu",
    "/usr/lib/aarch64-linux-gnu",
];

/// What `ldd` lists besides: the kernel provides it, there is no such file.
const LINUX_VDSO: &str = "linux-vdso.so.1";

/// All that a program may need on macOS.
const MACOS_LIBS: &[&str] = &["/usr/lib/libSystem.B.dylib"];

/// Checks that `binary` needs nothing but libraries of the system.
pub(super) fn assert_system_only(binary: &Path) {
    if cfg!(target_os = "macos") {
        assert_listed(&["otool", "-L"], binary, |listed| {
            check_otool(listed, binary)
        });
    } else {
        assert_listed(&["readelf", "-d", "-W"], binary, check_readelf);
        assert_listed(&["ldd"], binary, check_ldd);
    }
}

/// Checks what `tool` prints about `binary`.
fn assert_listed(tool: &[&str], binary: &Path, check: impl Fn(&str) -> Result<(), String>) {
    let mut command = Command::new(tool[0]);
    // Their messages are translated otherwise.
    command.args(&tool[1..]).arg(binary).env("LC_ALL", "C");
    let out = output(&mut command);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success(),
        "{command:?} ended with {}:\n{stderr}",
        out.status
    );
    let listed = String::from_utf8(out.stdout).expect("UTF-8 output");
    if let Err(problem) = check(&listed) {
        panic!("{command:?}: {problem}\n{listed}{stderr}");
    }
}

/// Whether `names` are the libraries of a program that only needs the system.
/// It always needs the first of `allowed`: a list without it was not understood.
fn check_names(names: &[&str], allowed: &[&str]) -> Result<(), String> {
    if let Some(other) = names.iter().find(|name| !allowed.contains(name)) {
        return Err(format!("needs `{other}`, which is not part of the system"));
    }
    if !names.contains(&allowed[0]) {
        return Err(format!("`{}` is not among its libraries", allowed[0]));
    }
    Ok(())
}

/// Checks that no word of `line` is the Boehm GC (`libgc.so*`, `libgc.*.dylib`),
/// in any directory. `libgcc_s` is another library.
fn check_no_libgc(line: &str) -> Result<(), String> {
    let is_libgc = |word: &str| {
        let base = word.rsplit('/').next().unwrap_or(word).to_ascii_lowercase();
        base.starts_with("libgc.") || base.starts_with("libgc-")
    };
    if line.split_whitespace().any(is_libgc) {
        return Err(format!("needs libgc: {line:?}"));
    }
    Ok(())
}

fn not_understood(line: &str) -> String {
    format!("cannot read {line:?}")
}

/// Checks the output of `readelf -d`.
fn check_readelf(listed: &str) -> Result<(), String> {
    let needed = listed.lines().filter(|line| line.contains("(NEEDED)"));
    let names: Vec<&str> = needed
        .map(|line| needed_name(line).ok_or_else(|| not_understood(line)))
        .collect::<Result<_, _>>()?;
    check_names(&names, LINUX_LIBS)
}

/// `NAME` of the whole line ` 0x1 (NEEDED)  Shared library: [NAME]`.
fn needed_name(line: &str) -> Option<&str> {
    let (tag, entry) = line.trim().split_once(char::is_whitespace)?;
    let name = entry
        .trim_start()
        .strip_prefix("(NEEDED)")?
        .trim_start()
        .strip_prefix("Shared library: [")?
        .strip_suffix(']')?;
    (is_hex(tag) && !name.is_empty() && !name.contains(['[', ']'])).then_some(name)
}

fn is_hex(number: &str) -> bool {
    number.strip_prefix("0x").is_some_and(|digits| {
        !digits.is_empty() && digits.bytes().all(|digit| digit.is_ascii_hexdigit())
    })
}

/// Checks the output of `ldd`.
fn check_ldd(listed: &str) -> Result<(), String> {
    let mut names = Vec::new();
    for line in listed.lines() {
        check_no_libgc(line)?;
        if line.ends_with(" => not found") {
            return Err(format!("needs a library that is not there: {line:?}"));
        }
        let (asked, file) = loaded_file(line).ok_or_else(|| not_understood(line))?;
        if (asked, file) != (LINUX_VDSO, LINUX_VDSO) {
            names.push(system_file(asked, file)?);
        }
    }
    check_names(&names, LINUX_LIBS)
}

/// What a program asks for and the file that is loaded for it: `NAME` and `FILE`
/// of the whole line `\tNAME => FILE (0xADDRESS)`, or `FILE` twice when the line
/// is `\tFILE (0xADDRESS)`.
fn loaded_file(line: &str) -> Option<(&str, &str)> {
    let (library, address) = line.strip_prefix('\t')?.rsplit_once(" (")?;
    if !is_hex(address.strip_suffix(')')?) {
        return None;
    }
    Some(library.split_once(" => ").unwrap_or((library, library)))
}

/// The name of the library `file`, when it is in a directory of the system, and
/// not another one than the program `asked` for.
fn system_file<'a>(asked: &str, file: &'a str) -> Result<&'a str, String> {
    let (dir, name) = file.rsplit_once('/').unwrap_or(("", file));
    // Only the dynamic linker is asked for by its path.
    let same = match asked.rsplit_once('/') {
        Some((dir, asked)) => LINUX_DIRS.contains(&dir) && asked == name,
        None => asked == name,
    };
    if !LINUX_DIRS.contains(&dir) || !same {
        return Err(format!(
            "loads `{file}` for `{asked}`, which is not part of the system"
        ));
    }
    Ok(name)
}

/// Checks the output of `otool -L` for `binary`: its name, then a library on
/// each line.
fn check_otool(listed: &str, binary: &Path) -> Result<(), String> {
    let mut lines = listed.lines();
    let first = lines.next().unwrap_or_default();
    if first.strip_suffix(':').map(Path::new) != Some(binary) {
        return Err(format!(
            "starts with {first:?} instead of the name of the file"
        ));
    }
    let mut names = Vec::new();
    for line in lines {
        check_no_libgc(line)?;
        names.push(install_name(line).ok_or_else(|| not_understood(line))?);
    }
    check_names(&names, MACOS_LIBS)
}

/// `NAME`, spaces and all, of the whole line
/// `\tNAME (compatibility version 1.0.0, current version 1.2.3)`.
fn install_name(line: &str) -> Option<&str> {
    let (name, versions) = line
        .strip_prefix('\t')?
        .strip_suffix(')')?
        .rsplit_once(" (compatibility version ")?;
    let (compatible, current) = versions.split_once(", current version ")?;
    let whole = [name, compatible, current]
        .iter()
        .all(|part| !part.is_empty());
    (whole && !versions.contains(['(', ')'])).then_some(name)
}

/// Checks that the output of each tool is understood, and that whatever does not
/// belong in it is found. No tool runs, so all are checked on every system.
pub(super) fn trials() -> Vec<Trial> {
    vec![
        Trial::test("harness/deps/readelf", readelf_is_read_strictly),
        Trial::test("harness/deps/ldd", ldd_is_read_strictly),
        Trial::test("harness/deps/otool", otool_is_read_strictly),
    ]
}

/// Checks that `check` accepts `good`, and refuses each output of `bad` with an
/// error that has the text next to it.
fn accepts_only(
    check: impl Fn(&str) -> Result<(), String>,
    good: &str,
    bad: &[(String, &str)],
) -> Result<(), Failed> {
    check(good)?;
    for (listed, expected) in bad {
        match check(listed) {
            Err(problem) if problem.contains(expected) => {}
            found => return Err(format!("{listed}gave {found:?}, not {expected:?}").into()),
        }
    }
    Ok(())
}

const READELF: &str = "
Dynamic section at offset 0xb8dd70 contains 29 entries:
  Tag        Type                         Name/Value
 0x0000000000000001 (NEEDED)             Shared library: [libgcc_s.so.1]
 0x0000000000000001 (NEEDED)             Shared library: [libm.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]
 0x0000000000000001 (NEEDED)             Shared library: [ld-linux-x86-64.so.2]
 0x000000000000000c (INIT)               0x5000
 0x0000000000000000 (NULL)               0x0
";

fn readelf_is_read_strictly() -> Result<(), Failed> {
    let with = |name: &str| READELF.replace("libm.so.6", name);
    let line = |entry: &str| format!("{READELF} 0x0000000000000001 (NEEDED) {entry}\n");
    let other = "which is not part of the system";
    accepts_only(
        check_readelf,
        READELF,
        &[
            (with("libgc.so.1"), "needs `libgc.so.1`"),
            (with("/opt/lib/libc.so.6"), "needs `/opt/lib/libc.so.6`"),
            (with("/lib/libc.so.6"), other),
            (with("libc.so.6 (copy)"), other),
            (with("libc.so.6.1"), other),
            (with("LIBC.so.6"), other),
            (with("libstdc++.so.6"), other),
            (with("linux-vdso.so.1"), other),
            (with(""), "cannot read"),
            (line("Shared library: libgc.so.1"), "cannot read"),
            (line("Shared library: [libm.so.6] [x]"), "cannot read"),
            (line("Bibliothek: [libm.so.6]"), "cannot read"),
            (
                READELF.replace("[libc.so.6]", "[libm.so.6]"),
                "`libc.so.6` is not among",
            ),
            ("\nThere is no dynamic section.\n".into(), "is not among"),
            (String::new(), "is not among"),
        ],
    )
}

const LDD: &str = "\
\tlinux-vdso.so.1 (0x00007ffd8b5f2000)
\tlibgcc_s.so.1 => /lib/x86_64-linux-gnu/libgcc_s.so.1 (0x00007f1c2a000000)
\tlibm.so.6 => /usr/lib64/libm.so.6 (0x00007f1c29f00000)
\tlibc.so.6 => /lib/x86_64-linux-gnu/libc.so.6 (0x00007f1c29c00000)
\t/lib64/ld-linux-x86-64.so.2 (0x00007f1c2a200000)
";

fn ldd_is_read_strictly() -> Result<(), Failed> {
    let with = |line: &str| format!("{LDD}\t{line}\n");
    let other = "which is not part of the system";
    accepts_only(
        check_ldd,
        LDD,
        &[
            (with("/opt/lib/libc.so.6 (0x7f1c2a100000)"), other),
            (
                with("libc.so.6 => /opt/lib/libc.so.6 (0x7f1c2a100000)"),
                other,
            ),
            (
                with("libc.so.6 => /usr/lib/../../opt/libc.so.6 (0x7f1c2a100000)"),
                other,
            ),
            (with("libc.so.6 => /lib/libm.so.6 (0x7f1c2a100000)"), other),
            (
                with("/opt/libc.so.6 => /lib/libc.so.6 (0x7f1c2a100000)"),
                other,
            ),
            (with("libc.so.6 (0x7f1c2a100000)"), other),
            (with("libz.so.1 => /lib/libz.so.1 (0x7f1c2a100000)"), other),
            (with("/lib/linux-vdso.so.1 (0x7f1c2a100000)"), other),
            (with("libc.so.6 => not found"), "not there"),
            (with("libthrowaway.so => not found"), "not there"),
            (
                with("libgc.so.1 => /lib/x86_64-linux-gnu/libgc.so.1 (0x7f1c2a100000)"),
                "needs libgc",
            ),
            (
                with("libc.so.6 => /usr/lib/libgc.so.1 (0x7f1c2a100000)"),
                "needs libgc",
            ),
            (
                with("libGC-8.2.so => /lib/libGC-8.2.so (0x7f1c2a100000)"),
                "needs libgc",
            ),
            (with("libc.so.6 => /lib/libc.so.6"), "cannot read"),
            (with("libc.so.6 => /lib/libc.so.6 (7f1c)"), "cannot read"),
            (
                with("libc.so.6 => /lib/libc.so.6 (0x7f1c2a100000) x"),
                "cannot read",
            ),
            ("\tstatically linked\n".into(), "cannot read"),
            ("/tmp/hello:\n".into(), "cannot read"),
            (
                "\tlinux-vdso.so.1 (0x7ffd8b5f2000)\n".into(),
                "is not among",
            ),
            (String::new(), "is not among"),
        ],
    )
}

const OTOOL: &str = "\
/tmp/a b/hello:
\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1356.0.0)
";

fn otool_is_read_strictly() -> Result<(), Failed> {
    let versions = "(compatibility version 7.0.0, current version 7.5.0)";
    let with = |name: &str| format!("{OTOOL}\t{name} {versions}\n");
    let first = |line: &str| OTOOL.replace("/tmp/a b/hello:\n", line);
    let system = MACOS_LIBS[0];
    let other = "which is not part of the system";
    let wrong_start = "instead of the name of the file";
    accepts_only(
        |listed| check_otool(listed, Path::new("/tmp/a b/hello")),
        OTOOL,
        &[
            (
                with("/usr/lib/libSystem.B.dylib copy/libz.dylib"),
                "needs `/usr/lib/libSystem.B.dylib copy/libz.dylib`",
            ),
            (with(&format!("{system} {versions}")), other),
            (with("/usr/lib/../../opt/lib/libSystem.B.dylib"), other),
            (with("@rpath/libSystem.B.dylib"), other),
            (with("libSystem.B.dylib"), other),
            (with("/tmp/a b/hello"), other),
            (
                with("/opt/homebrew/opt/bdw-gc/lib/libgc.1.dylib"),
                "needs libgc",
            ),
            (with("/opt/my libs/libgc.1.dylib"), "needs libgc"),
            (first(""), wrong_start),
            (first("/tmp/a b/hello\n"), wrong_start),
            (first("/tmp/a b/other:\n"), wrong_start),
            (first("/tmp/a b/hello (architecture arm64):\n"), wrong_start),
            (String::new(), wrong_start),
            (format!("{OTOOL}/tmp/b:\n"), "cannot read"),
            (format!("{OTOOL}\t{system}\n"), "cannot read"),
            (format!("{OTOOL}{system} {versions}\n"), "cannot read"),
            (format!("{OTOOL}\t{system} {versions} x\n"), "cannot read"),
            ("/tmp/a b/hello:\n".into(), "is not among"),
        ],
    )
}
