//! How much of its heap a program still uses, as the program itself asks the
//! collector through a few lines of C.

use std::fs;
use std::os::unix::fs::symlink;
use std::process::Command;
use std::time::Duration;

use crate::build::{clang, output};
use crate::compiler::{Compiler, GC_STRESS, repo_root};
use crate::lsp_client::LIMIT;
use crate::proc::run_text;
use crate::scratch::Scratch;

/// What a program declares as `@link("probe.o") extern gc { ... }`, as far as it
/// needs that. Declared by hand, as in `alloc_elision.rs`: the header is not
/// always there.
const PROBE_C: &str = r#"
#include <stddef.h>
#include <stdint.h>
#include <string.h>

extern void GC_gcollect(void);
extern void GC_disable(void);
extern size_t GC_get_heap_size(void);
extern size_t GC_get_free_bytes(void);
extern size_t GC_get_total_bytes(void);
typedef void (*visitor)(void *object, size_t size, void *sum);
extern void GC_enumerate_reachable_objects_inner(visitor visit, void *sum);
extern void *GC_call_with_alloc_lock(void *(*act)(void *), void *arg);

/* What is in use, or was and nobody has collected it yet. */
int64_t probe_used_bytes(void) {
    return (int64_t)(GC_get_heap_size() - GC_get_free_bytes());
}

/* Collects what is garbage now. The collector leaves the addresses of objects below the part
   of the stack that is in use, and would take them for references the next time. So a text
   stayed once in some hundred runs. */
static __attribute__((noinline)) void clear_stack(void) {
    volatile int64_t left[1 << 15];
    for (size_t i = 0; i < sizeof left / sizeof *left; i++) left[i] = 0;
}

static void collect(void) {
    clear_stack();
    GC_gcollect();
}

int64_t probe_live_bytes(void) {
    collect();
    return probe_used_bytes();
}

static void add_size(void *object, size_t size, void *sum) {
    (void)object;
    *(size_t *)sum += size;
}

static void *add_sizes(void *sum) {
    GC_enumerate_reachable_objects_inner(add_size, sum);
    return 0;
}

/* The same, but object by object. Memory is in use by whole blocks, so a few small
   objects in each of many blocks look like much more than they are. */
int64_t probe_object_bytes(void) {
    size_t sum = 0;
    collect();
    GC_call_with_alloc_lock(add_sizes, &sum);
    return (int64_t)sum;
}

struct begins { const char *start; size_t length; int64_t count; };

/* A `str` is its length in bytes, that in characters, and the bytes. */
static void add_text(void *object, size_t size, void *arg) {
    struct begins *with = arg;
    int64_t length;
    if (size < 16 + with->length) return;
    memcpy(&length, object, sizeof length);
    if (length < (int64_t)with->length || length > (int64_t)size - 16) return;
    with->count += memcmp((char *)object + 16, with->start, with->length) == 0;
}

static void *add_texts(void *with) {
    GC_enumerate_reachable_objects_inner(add_text, with);
    return 0;
}

/* How many texts there are that begin with `start`. That is exact, whatever else there is. */
int64_t probe_texts(const char *start) {
    struct begins with = { start, strlen(start), 0 };
    collect();
    GC_call_with_alloc_lock(add_texts, &with);
    return with.count;
}

/* All that was ever asked for. */
int64_t probe_total_bytes(void) { return (int64_t)GC_get_total_bytes(); }
int64_t probe_heap_bytes(void) { return (int64_t)GC_get_heap_size(); }
void probe_disable(void) { GC_disable(); }
"#;

/// A program that can use the modules `parts` of the compiler, and call the
/// functions of `PROBE_C`.
pub struct Program {
    scratch: Scratch,
}

impl Program {
    pub fn build(compiler: &Compiler, source: &str, parts: &[&str]) -> Program {
        let scratch = Scratch::new("heap");
        let path = |name: &str| scratch.join(name);
        for part in parts {
            symlink(repo_root().join("compiler").join(part), path(part)).expect("a link");
        }
        fs::write(path("probe.c"), PROBE_C).expect("write the C part");
        fs::write(path("main.ty"), source).expect("write the program");
        let mut compile = clang();
        compile.args(["-O2", "-c"]).arg(path("probe.c"));
        let out = output(compile.arg("-o").arg(path("probe.o")));
        assert!(out.status.success(), "{out:?}");
        compiler
            .build(&path("main.ty"), &path("main"), &[])
            .unwrap_or_else(|err| panic!("the program did not compile:\n{err}"));
        Program { scratch }
    }

    /// The same for a program that can use all of the compiler.
    pub fn build_with_all(compiler: &Compiler, source: &str) -> Program {
        let parts: Vec<String> = fs::read_dir(repo_root().join("compiler"))
            .expect("the compiler")
            .map(|entry| entry.expect("an entry"))
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().into_string().expect("a name"))
            .collect();
        let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
        Program::build(compiler, source, &parts)
    }

    /// The command that runs it. Its heap is that of a normal run, whatever
    /// `TYPHOON_GC_STRESS` says.
    pub fn command(&self) -> Command {
        let mut cmd = Command::new(self.scratch.join("main"));
        cmd.env_remove(GC_STRESS);
        cmd
    }
}

/// What `cmd`, that of a [`Program`], prints.
pub fn printed_by(mut cmd: Command, limit: Duration) -> String {
    let (code, stdout, stderr) = run_text(&mut cmd, limit);
    assert_eq!((code, stderr.as_str()), (0, ""), "{cmd:?}");
    stdout
}

/// Runs some programs and checks what they print.
pub type Task<'a> = Box<dyn FnOnce() + Send + 'a>;

/// Does all of `tasks` at the same time. If one of them panics, so does this, and says the
/// same. A scope by itself says only that there was a panic.
pub fn at_once(tasks: Vec<Task<'_>>) {
    std::thread::scope(|scope| {
        let threads: Vec<_> = tasks.into_iter().map(|task| scope.spawn(task)).collect();
        for thread in threads {
            if let Err(panic) = thread.join() {
                std::panic::resume_unwind(panic);
            }
        }
    });
}

/// Builds the program `source` with the modules `parts`, runs it, and returns what it
/// prints.
pub fn output_of(compiler: &Compiler, source: &str, parts: &[&str]) -> String {
    printed_by(Program::build(compiler, source, parts).command(), LIMIT)
}

/// The numbers in `text`, which has nothing else.
pub fn numbers_in(text: &str) -> Vec<i64> {
    let words = text.split_whitespace();
    words.map(|word| word.parse().expect("a number")).collect()
}

/// The same as [`output_of`] for a program that prints nothing but numbers.
pub fn numbers_of(compiler: &Compiler, source: &str, parts: &[&str]) -> Vec<i64> {
    numbers_in(&output_of(compiler, source, parts))
}
