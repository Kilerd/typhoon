//! What a rename finds on the disk before it says which files to change: a file that
//! nobody may write, one that has two paths, and things that are no files.

use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use crate::compiler::Compiler;
use crate::lsp_client::{Client, Files, Options};
use crate::lsp_edits::{Edits, renaming};
use crate::proc::{give_away, is_root, unprivileged};
use crate::run::{Test, tests};

pub(super) fn tests() -> Vec<Test> {
    tests![
        a_file_that_nobody_may_write_stays,
        one_file_with_two_links_stays,
        one_directory_at_two_places_stays,
        what_is_no_file_is_in_the_way,
        a_link_out_of_the_folder_is_not_followed,
    ]
}

const RENAME: &str = "textDocument/rename";
const LIB: &str = "pub fn far() {}\n";
const MAIN: &str = "import lib;\nfn main() { lib.far(); }\n";

/// Asks to call `far` another name in the open document `name` with the text `text`.
/// Returns the edits, or why there are none.
fn renamed(client: &mut Client, files: &Files, name: &str, text: &str) -> Vec<String> {
    let params = renaming(&files.uri(name), text, "|far(", "near");
    let answer = client.ask(RENAME, &params);
    match answer.find("error") {
        Some(error) => vec![format!("! {}", error.get("message").str())],
        None => Edits::of(&answer).shown(&files.base()),
    }
}

fn chmod(path: &Path, mode: u32) {
    let mode = std::fs::Permissions::from_mode(mode);
    std::fs::set_permissions(path, mode).expect("change the mode");
}

/// A server that the permissions of files stop, for `files`, which it owns.
fn start_unprivileged(compiler: &Compiler, files: &Files, names: &[&str]) -> Client {
    chmod(&files.root, 0o755);
    give_away(&files.root);
    for name in names {
        give_away(&files.root.join(name));
    }
    let mut cmd = Client::command(compiler, true);
    let mut client = Client::spawn_as(unprivileged(&mut cmd), &Options::default());
    client.initialize(&[&files.root], &["main.ty"]);
    client
}

fn a_file_that_nobody_may_write_stays(compiler: &Compiler) {
    let files = Files::new(&[
        ("lib.ty", LIB),
        ("main.ty", MAIN),
        ("sub/other.ty", "fn main() {}\n"),
    ]);
    let names = ["lib.ty", "main.ty", "sub", "sub/other.ty"];
    let mut client = start_unprivileged(compiler, &files, &names);
    client.open(&files.uri("main.ty"), 1, MAIN);
    let all = ["lib.ty 0:7-10", "main.ty 1:16-19"];
    let ask = |client: &mut Client| renamed(client, &files, "main.ty", MAIN);
    assert_eq!(ask(&mut client), all);
    let lib = files.root.join("lib.ty");
    chmod(&lib, 0o444);
    assert_eq!(ask(&mut client), ["! lib.ty cannot be written"]);
    chmod(&lib, 0o644);
    // Nothing is to be made in the directory, so that may be read-only.
    chmod(&files.root, 0o555);
    assert_eq!(ask(&mut client), all);
    chmod(&files.root, 0o755);
    // The path of another document says nothing any more about which file that is.
    let sub = files.root.join("sub");
    client.open(&files.uri("sub/other.ty"), 1, "fn main() {}\n");
    assert_eq!(ask(&mut client), all);
    chmod(&sub, 0o000);
    let told = ask(&mut client);
    chmod(&sub, 0o755);
    assert_eq!(told.len(), 1, "{told:?}");
    assert!(
        told[0].starts_with("! cannot tell whether sub/other.ty is the same file: ")
            || told[0] == "! cannot tell which file sub/other.ty is",
        "{told:?}"
    );
    assert_eq!(ask(&mut client), all);
    client.stop();
    if is_root() {
        eprintln!(
            "note: lsp_rename_disk/a_file_that_nobody_may_write_stays: root may write any file, so \
             the server ran as another user"
        );
    }
}

/// `one/main.ty` and `two/main.ty` with a module `lib.ty` each.
fn two_programs() -> Files {
    let files = Files::new(&[("one/main.ty", MAIN), ("two/main.ty", MAIN)]);
    files.write("one/lib.ty", LIB);
    files
}

const TWO: &str = "! one/lib.ty can also be reached as two/lib.ty";

fn one_file_with_two_links_stays(compiler: &Compiler) {
    let files = two_programs();
    let two = files.root.join("two/lib.ty");
    std::fs::hard_link(files.root.join("one/lib.ty"), &two).expect("another link");
    let mut client = files.start(compiler, &["one/main.ty", "two/main.ty"]);
    client.open(&files.uri("one/main.ty"), 1, MAIN);
    let ask = |client: &mut Client| renamed(client, &files, "one/main.ty", MAIN);
    assert_eq!(ask(&mut client), [TWO]);
    // With the same text in a file of its own the two have nothing to do with each other.
    std::fs::remove_file(&two).expect("remove the link");
    files.write("two/lib.ty", LIB);
    let one = ["one/lib.ty 0:7-10", "one/main.ty 1:16-19"];
    assert_eq!(ask(&mut client), one);
    // A symbolic link is followed, and leads to one path.
    std::fs::remove_file(&two).expect("remove the file");
    symlink("../one/lib.ty", &two).expect("a link");
    let all = [&one[..], &["two/main.ty 1:16-19"]].concat();
    assert_eq!(ask(&mut client), all);
    client.stop();
}

const APART_TEST: &str = "lsp_rename_disk/one_directory_at_two_places_stays";

/// The ways in which a command may get a view of the file system for itself, where
/// it can mount something.
#[cfg(target_os = "linux")]
const APART: [&[&str]; 3] = [
    &["unshare", "--mount"],
    &["unshare", "--user", "--map-root-user", "--mount"],
    &["sudo", "-n", "unshare", "--mount"],
];

/// A directory that is mounted at a second place has other paths for the same files,
/// and there is no link that leads from one to the other.
#[cfg(target_os = "linux")]
fn one_directory_at_two_places_stays(compiler: &Compiler) {
    use std::process::{Command, Stdio};

    let files = Files::new(&[
        ("one/lib.ty", LIB),
        ("one/main.ty", MAIN),
        ("two/lib.ty", "pub fn far() {}\npub fn hidden() {}\n"),
        ("two/main.ty", MAIN),
    ]);
    let (one, two) = (files.root.join("one"), files.root.join("two"));
    let script = r#"mount --bind "$1" "$2" && shift 2 && exec "$@""#;
    let apart = |prefix: &[&str]| {
        let mut cmd = Command::new("timeout");
        cmd.args(["-s", "KILL", "60s"]);
        cmd.args(prefix).args(["sh", "-c", script, "sh"]);
        cmd.arg(&one).arg(&two);
        cmd
    };
    let works = |prefix: &&&[&str]| {
        let mut cmd = apart(prefix);
        cmd.arg("true").stdin(Stdio::null()).stdout(Stdio::null());
        let status = cmd.stderr(Stdio::null()).status();
        status.is_ok_and(|status| status.success())
    };
    let Some(prefix) = APART.iter().find(works) else {
        eprintln!("note: left out {APART_TEST}: nothing can be mounted here");
        return;
    };
    let mut cmd = apart(prefix);
    cmd.arg(&compiler.path).arg("lsp").stderr(Stdio::piped());
    let mut client = Client::spawn_as(&mut cmd, &Options::default());
    client.initialize(&[&files.root], &["one/main.ty", "two/main.ty"]);
    client.open(&files.uri("one/main.ty"), 1, MAIN);
    let told = renamed(&mut client, &files, "one/main.ty", MAIN);
    assert_eq!(told, [TWO], "with {prefix:?}");
    client.stop();
    eprintln!("note: {APART_TEST}: mounted with `{}`", prefix.join(" "));
}

#[cfg(not(target_os = "linux"))]
fn one_directory_at_two_places_stays(_: &Compiler) {
    eprintln!("note: left out {APART_TEST}: a directory can be mounted twice on Linux only");
}

fn mkfifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;

    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).expect("a path");
    // SAFETY: `name` ends with a NUL.
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
}

fn what_is_no_file_is_in_the_way(compiler: &Compiler) {
    let files = Files::new(&[("a.ty", LIB), ("other.ty", LIB)]);
    let mut client = files.start(compiler, &[]);
    client.open(&files.uri("a.ty"), 1, LIB);
    client.open(&files.uri("other.ty"), 1, LIB);
    let ask = |client: &mut Client| renamed(client, &files, "a.ty", LIB);
    assert_eq!(ask(&mut client), ["a.ty 0:7-10"]);
    // Nobody writes to that pipe, and nobody reads from it, so opening it may take forever.
    let other = files.root.join("other.ty");
    std::fs::remove_file(&other).expect("remove a file");
    mkfifo(&other);
    assert_eq!(
        ask(&mut client),
        ["! cannot tell whether other.ty is the same file: it is not a regular file"]
    );
    std::fs::remove_file(&other).expect("remove a pipe");
    std::fs::create_dir(&other).expect("a directory");
    assert_eq!(
        ask(&mut client),
        ["! cannot tell whether other.ty is the same file: it is not a regular file"]
    );
    std::fs::remove_dir(&other).expect("remove a directory");
    assert_eq!(ask(&mut client), ["a.ty 0:7-10"]);
    let a = files.root.join("a.ty");
    std::fs::remove_file(&a).expect("remove a file");
    mkfifo(&a);
    assert_eq!(
        ask(&mut client),
        ["! a.ty cannot be written: not a regular file"]
    );
    client.stop();
}

fn a_link_out_of_the_folder_is_not_followed(compiler: &Compiler) {
    let files = Files::new(&[
        ("lib.ty", LIB),
        ("in/main.ty", MAIN),
        ("in/free.ty", LIB),
        ("in/own.ty", "import free;\nfn main() { free.far(); }\n"),
    ]);
    symlink("../lib.ty", files.root.join("in/lib.ty")).expect("a link");
    let mut client = Client::start(compiler, &[&files.root.join("in")], &["main.ty"]);
    client.open(&files.uri("in/main.ty"), 1, MAIN);
    assert_eq!(
        renamed(&mut client, &files, "in/main.ty", MAIN),
        ["! the program has a syntax error or a missing import"]
    );
    client.open(&files.uri("in/free.ty"), 1, LIB);
    // The answer also says that the document was read while the file was still there.
    assert_eq!(
        renamed(&mut client, &files, "in/free.ty", LIB),
        ["in/free.ty 0:7-10"]
    );
    // A document that leads there by now, though nobody has told, would be saved there.
    let free = files.root.join("in/free.ty");
    std::fs::remove_file(&free).expect("remove a file");
    symlink("../lib.ty", &free).expect("a link");
    let told = "! in/free.ty now leads to another file; try again".replace("in/", "");
    assert_eq!(renamed(&mut client, &files, "in/free.ty", LIB), [told]);
    // Where a link leads to nothing, a file may be made that is the one with edits.
    std::fs::remove_file(&free).expect("remove a link");
    symlink("nothing.ty", &free).expect("a link");
    files.write("in/new.ty", LIB);
    client.open(&files.uri("in/new.ty"), 1, LIB);
    assert_eq!(
        renamed(&mut client, &files, "in/new.ty", LIB),
        ["! cannot tell whether free.ty is the same file: a symbolic link is in the way"]
    );
    client.stop();
}
