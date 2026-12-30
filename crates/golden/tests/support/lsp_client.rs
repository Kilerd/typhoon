//! A client of `typhoon lsp`, as an editor is one: it sends messages, and keeps
//! what every document has been told last.
//!
//! A thread reads the stdout of the server and accepts nothing but frames, from
//! the first byte on, so each test also checks that nothing else gets there.
//! Every wait has a limit.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Write};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::compiler::Compiler;
use super::json::{Json, quote};
use super::proc::{KillOnDrop, spawn_with_default_signals};
use super::scratch::Scratch;

/// How long anything may take that has to come.
pub(super) const LIMIT: Duration = Duration::from_secs(30);

/// How long nothing may come once all is as expected.
const QUIET: Duration = Duration::from_millis(400);

/// How to start a server.
#[derive(Default)]
pub(super) struct Options {
    /// Logs every message and every check.
    pub(super) debug: bool,
    /// Stops to read, and closes stdout, after so many frames.
    pub(super) frames: Option<usize>,
    /// Leaves stderr alone, for the test to close it.
    pub(super) hold_stderr: bool,
    /// Has room for much more input than the server reads at once, where the
    /// system allows that.
    pub(super) wide_stdin: bool,
}

/// The diagnostics of one document, as they were sent last.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Published {
    pub(super) version: Option<i64>,
    /// `line:character message`, with the first line of the message alone, and
    /// both numbers as they were sent.
    pub(super) items: Vec<String>,
}

/// What the thread that writes to the server has to do.
enum Job {
    /// Writes this once.
    Once(Vec<u8>),
    /// Writes this again and again, until the flag is set.
    Until(Vec<u8>, Arc<AtomicBool>),
}

/// The stdin of the server, which a thread of its own writes to: a server that
/// does not read keeps that thread waiting, but not the test.
struct Input {
    todo: mpsc::Sender<Job>,
    done: mpsc::Receiver<io::Result<()>>,
}

impl Input {
    fn new(mut stdin: impl Write + Send + 'static) -> Input {
        let (todo, jobs) = mpsc::channel();
        let (tx, done) = mpsc::channel();
        std::thread::spawn(move || {
            for job in jobs {
                let written = match job {
                    Job::Once(bytes) => stdin.write_all(&bytes),
                    Job::Until(bytes, stop) => {
                        let mut written = Ok(());
                        while written.is_ok() && !stop.load(Ordering::Relaxed) {
                            written = stdin.write_all(&bytes);
                        }
                        written
                    }
                };
                if tx.send(written).is_err() {
                    break;
                }
            }
            // Whoever waits for the thread to end finds stdin closed.
            drop(stdin);
            drop(tx);
        });
        Input { todo, done }
    }
}

pub(super) struct Client {
    child: KillOnDrop,
    /// How long it waits for anything that has to come.
    pub(super) limit: Duration,
    stdin: Option<Input>,
    stderr: Option<ChildStderr>,
    frames: mpsc::Receiver<Result<Json, String>>,
    log: Arc<Mutex<Vec<u8>>>,
    last_id: i64,
    /// By URI. A document that was told that it has none is there as well.
    pub(super) published: BTreeMap<String, Published>,
    /// Every message with diagnostics, in order.
    pub(super) history: Vec<Json>,
}

/// What comes next from the server.
enum Ending {
    Message(Json),
    /// Nothing in time.
    Late,
    /// The end of stdout.
    Closed,
}

/// The outer side of a terminal. Once nobody has the inner side open any more,
/// Linux reports an error there, and macOS the end.
struct Terminal(File);

impl Read for Terminal {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.0.read(buf) {
            Err(err) if err.raw_os_error() == Some(libc::EIO) => Ok(0),
            read => read,
        }
    }
}

/// `body` as a frame.
pub(super) fn frame(body: &[u8]) -> Vec<u8> {
    let mut out = format!("Content-Length: {}\r\n\r\n", body.len()).into_bytes();
    out.extend_from_slice(body);
    out
}

/// The body of a notification.
pub(super) fn notification(method: &str, params: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","method":"{method}","params":{params}}}"#)
}

/// The body of a request.
pub(super) fn request(id: i64, method: &str, params: &str) -> String {
    format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"{method}","params":{params}}}"#)
}

/// The URI of `path`, written as most editors do.
pub(super) fn uri(path: &Path) -> String {
    let mut out = String::from("file://");
    for &b in path.to_str().expect("a UTF-8 path").as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
            out.push(char::from(b));
        } else {
            write!(out, "%{b:02X}").expect("write to a string");
        }
    }
    out
}

/// What a client says of itself that shows all there is.
const ABILITIES: &str =
    r#"{"textDocument":{"publishDiagnostics":{"relatedInformation":true,"versionSupport":true}}}"#;

/// The parameters of `initialize` for a client that shows all there is.
pub(super) fn initialize_params(folders: &[&Path], entries: &[&str]) -> String {
    params_of_client(ABILITIES, folders, entries)
}

/// The same for a client with these `abilities`.
pub(super) fn params_of_client(abilities: &str, folders: &[&Path], entries: &[&str]) -> String {
    let folders: Vec<String> = folders
        .iter()
        .map(|folder| format!(r#"{{"uri":{},"name":"it"}}"#, quote(&uri(folder))))
        .collect();
    let entries: Vec<String> = entries.iter().map(|entry| quote(entry)).collect();
    format!(
        r#"{{"processId":null,"capabilities":{abilities},"workspaceFolders":[{}],"initializationOptions":{{"entries":[{}]}}}}"#,
        folders.join(","),
        entries.join(",")
    )
}

/// Makes `pipe` as large as a process may that has no privileges. It stays as it
/// is where that is not possible.
fn widen(pipe: &ChildStdin) {
    #[cfg(target_os = "linux")]
    // SAFETY: the descriptor is open, and the argument is a `c_int`. An error
    // changes nothing.
    unsafe {
        libc::fcntl(pipe.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20);
    }
    #[cfg(not(target_os = "linux"))]
    let _ = pipe;
}

/// Reads one frame, or `None` at the end of `stream`.
fn read_frame(stream: &mut impl BufRead) -> Result<Option<Json>, String> {
    let fail = |err: std::io::Error| err.to_string();
    let mut head = Vec::new();
    stream.read_until(b'\n', &mut head).map_err(fail)?;
    if head.is_empty() {
        return Ok(None);
    }
    let shown = || format!("not the head of a frame: {}", head.escape_ascii());
    let length = head
        .strip_prefix(b"Content-Length: ")
        .and_then(|rest| rest.strip_suffix(b"\r\n"))
        .and_then(|digits| str::from_utf8(digits).ok()?.parse().ok())
        .ok_or_else(shown)?;
    let mut body = vec![0; 2];
    stream.read_exact(&mut body).map_err(fail)?;
    if body != b"\r\n" {
        return Err(shown());
    }
    body.resize(length, 0);
    stream.read_exact(&mut body).map_err(fail)?;
    let text = String::from_utf8(body).map_err(|err| err.to_string())?;
    Json::parse(&text).map(Some)
}

/// Reads at most `limit` frames of `stdout` on a thread of its own.
fn spawn_frame_reader(
    stdout: impl Read + Send + 'static,
    limit: usize,
) -> mpsc::Receiver<Result<Json, String>> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut stream = BufReader::new(stdout);
        for _ in 0..limit {
            let read = match read_frame(&mut stream) {
                Ok(None) => break,
                Ok(Some(value)) => Ok(value),
                Err(why) => Err(why),
            };
            let failed = read.is_err();
            if tx.send(read).is_err() || failed {
                break;
            }
        }
        // Nobody can be told of the end before the pipe is closed.
        drop(stream);
        drop(tx);
    });
    rx
}

impl Client {
    /// The command that starts a server, with everything but its stdin and stdout.
    pub(super) fn command(compiler: &Compiler, debug: bool) -> Command {
        let mut cmd = compiler.command();
        cmd.arg("lsp")
            .env_remove("TYPHOON_LSP_LOG")
            .stderr(Stdio::piped());
        if debug {
            cmd.env("TYPHOON_LSP_LOG", "debug");
        }
        cmd
    }

    pub(super) fn spawn(compiler: &Compiler, options: &Options) -> Client {
        Client::spawn_as(&mut Client::command(compiler, options.debug), options)
    }

    /// The same with the command as the test has made it.
    pub(super) fn spawn_as(cmd: &mut Command, options: &Options) -> Client {
        cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
        let mut child = spawn_with_default_signals(cmd, None);
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        if options.wide_stdin {
            widen(&stdin);
        }
        Client::with(child, stdin, stdout, options)
    }

    /// A server whose stdin and stdout are both the terminal `inner`, of which
    /// `outer` is the other side.
    pub(super) fn spawn_on_terminal(compiler: &Compiler, outer: File, inner: File) -> Client {
        let mut cmd = Client::command(compiler, true);
        cmd.stdin(inner.try_clone().expect("another handle"))
            .stdout(inner);
        let child = spawn_with_default_signals(&mut cmd, None);
        // `cmd` still has the inner side open, and that would never end.
        drop(cmd);
        let input = outer.try_clone().expect("another handle");
        Client::with(child, input, Terminal(outer), &Options::default())
    }

    /// The client of a server that runs already, on these two ends of its pipes.
    pub(super) fn with(
        mut child: KillOnDrop,
        stdin: impl Write + Send + 'static,
        stdout: impl Read + Send + 'static,
        options: &Options,
    ) -> Client {
        let mut stderr = child.stderr.take();
        let log = Arc::new(Mutex::new(Vec::new()));
        if !options.hold_stderr {
            let mut stream = stderr.take().expect("piped stderr");
            let log = Arc::clone(&log);
            std::thread::spawn(move || {
                let mut part = [0; 4096];
                while let Ok(count @ 1..) = stream.read(&mut part) {
                    log.lock().expect("the log").extend(&part[..count]);
                }
            });
        }
        Client {
            child,
            limit: LIMIT,
            stdin: Some(Input::new(stdin)),
            stderr,
            frames: spawn_frame_reader(stdout, options.frames.unwrap_or(usize::MAX)),
            log,
            last_id: 0,
            published: BTreeMap::new(),
            history: Vec::new(),
        }
    }

    /// A server that has been told of `folders` and `entries`.
    pub(super) fn start(compiler: &Compiler, folders: &[&Path], entries: &[&str]) -> Client {
        let options = Options {
            debug: true,
            ..Options::default()
        };
        let mut client = Client::spawn(compiler, &options);
        client.initialize(folders, entries);
        client
    }

    pub(super) fn initialize(&mut self, folders: &[&Path], entries: &[&str]) -> Json {
        let answer = self.ask("initialize", &initialize_params(folders, entries));
        self.notify("initialized", "{}");
        answer
    }

    /// Gives the writing thread something to do, and waits until it is done. It
    /// has `limit`; after that the server is killed, which also ends a write that
    /// is still waiting, and then the test fails.
    fn write_within(&mut self, job: Job) -> io::Result<()> {
        let input = self.stdin.as_ref().expect("stdin is open");
        input.todo.send(job).expect("the writing thread");
        self.written()
    }

    fn written(&mut self) -> io::Result<()> {
        let input = self.stdin.as_ref().expect("stdin is open");
        match input.done.recv_timeout(self.limit) {
            Ok(written) => written,
            Err(why) => {
                self.kill();
                panic!("the server does not read: {why}; the log is {}", self.log());
            }
        }
    }

    fn kill(&mut self) {
        // It may have ended by itself.
        let _ = self.child.kill();
        let _ = self.child.wait();
    }

    /// Writes `bytes` as they are.
    #[track_caller]
    pub(super) fn write(&mut self, bytes: &[u8]) {
        let written = self.write_within(Job::Once(bytes.to_vec()));
        written.expect("write to the server");
    }

    pub(super) fn send(&mut self, body: &str) {
        self.write(&frame(body.as_bytes()));
    }

    /// Several messages in one go: the server reads all of them before it goes on
    /// with a request.
    pub(super) fn send_together(&mut self, bodies: &[String]) {
        let frames: Vec<u8> = bodies.iter().flat_map(|b| frame(b.as_bytes())).collect();
        self.write(&frames);
    }

    pub(super) fn notify(&mut self, method: &str, params: &str) {
        self.send(&notification(method, params));
    }

    /// Sends a request, and returns the whole answer.
    pub(super) fn ask(&mut self, method: &str, params: &str) -> Json {
        self.ask_with(method, &format!(r#","params":{params}"#))
    }

    /// The same without any `params`.
    pub(super) fn ask_without_params(&mut self, method: &str) -> Json {
        self.ask_with(method, "")
    }

    fn ask_with(&mut self, method: &str, rest: &str) -> Json {
        self.last_id += 1;
        let id = self.last_id;
        let method = quote(method);
        self.send(&format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":{method}{rest}}}"#
        ));
        let answer = self.answer();
        assert_eq!(answer.get("id").int(), Some(id), "{answer:?}");
        answer
    }

    /// The most memory that the server has had so far, in bytes, where the system
    /// tells it.
    pub(super) fn peak_memory(&self) -> Option<u64> {
        let status = std::fs::read_to_string(format!("/proc/{}/status", self.child.id())).ok()?;
        let line = status.lines().find(|line| line.starts_with("VmHWM:"))?;
        let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
        Some(kib * 1024)
    }

    /// The next message that is no notification.
    pub(super) fn answer(&mut self) -> Json {
        let deadline = Instant::now() + self.limit;
        loop {
            let message = self.next(deadline).unwrap_or_else(|| {
                panic!("no answer; the log is {}", self.log());
            });
            if message.find("method").is_none() {
                return message;
            }
        }
    }

    /// The next message, or `None` once `deadline` has passed. Diagnostics are
    /// kept as well.
    #[track_caller]
    pub(super) fn next(&mut self, deadline: Instant) -> Option<Json> {
        match self.next_or_end(deadline) {
            Ending::Message(message) => Some(message),
            Ending::Late => None,
            Ending::Closed => panic!("the server has closed stdout; the log is {}", self.log()),
        }
    }

    #[track_caller]
    fn next_or_end(&mut self, deadline: Instant) -> Ending {
        let left = deadline.saturating_duration_since(Instant::now());
        let message = match self.frames.recv_timeout(left) {
            Ok(Ok(message)) => message,
            Ok(Err(why)) => panic!("{why}; the log is {}", self.log()),
            Err(RecvTimeoutError::Timeout) => return Ending::Late,
            Err(RecvTimeoutError::Disconnected) => return Ending::Closed,
        };
        assert_eq!(message.get("jsonrpc").str(), "2.0", "{message:?}");
        match message.find("method") {
            Some(method) => {
                assert_eq!(method.str(), "textDocument/publishDiagnostics");
                assert_eq!(message.find("id"), None, "{message:?}");
                self.keep(&message);
            }
            None => {
                let has = |name| message.find(name).is_some();
                assert!(has("id"), "an answer to nothing: {message:?}");
                assert!(has("result") != has("error"), "no answer: {message:?}");
            }
        }
        Ending::Message(message)
    }

    fn keep(&mut self, message: &Json) {
        let params = message.get("params");
        let items = params.get("diagnostics").items().iter().map(|item| {
            assert_eq!(item.get("source").str(), "typhoon");
            let place = |name| item.at(name).int().expect("a number");
            let text = item.get("message").str();
            format!(
                "{}:{} {}",
                place("range.start.line"),
                place("range.start.character"),
                text.lines().next().unwrap_or_default()
            )
        });
        let now = Published {
            version: params.get("version").int(),
            items: items.collect(),
        };
        self.published
            .insert(params.get("uri").str().to_owned(), now);
        self.history.push(message.clone());
    }

    /// The end of stdout has come, or comes in time.
    #[track_caller]
    pub(super) fn wait_for_end(&mut self) {
        let deadline = Instant::now() + self.limit;
        loop {
            match self.next_or_end(deadline) {
                Ending::Message(_) => {}
                Ending::Closed => return,
                Ending::Late => panic!("stdout is still open"),
            }
        }
    }

    pub(super) fn open(&mut self, uri: &str, version: i64, text: &str) {
        self.notify(
            "textDocument/didOpen",
            &format!(
                r#"{{"textDocument":{{"uri":{},"languageId":"typhoon","version":{version},"text":{}}}}}"#,
                quote(uri),
                quote(text)
            ),
        );
    }

    pub(super) fn change(&mut self, uri: &str, version: i64, text: &str) {
        self.notify("textDocument/didChange", &change(uri, version, text));
    }

    pub(super) fn close(&mut self, uri: &str) {
        self.notify(
            "textDocument/didClose",
            &format!(r#"{{"textDocument":{{"uri":{}}}}}"#, quote(uri)),
        );
    }

    /// Sends the frame `body` again and again, without a pause, until there is a
    /// message with diagnostics, within `limit`. It is written so many times at
    /// once that the server always has something to read, if its stdin is wide.
    #[track_caller]
    pub(super) fn flood_until_published(&mut self, body: &str, limit: Duration) {
        let before = self.history.len();
        self.flood_until(body, limit, |client, _| client.history.len() > before);
    }

    /// The same until there is an answer to a request.
    #[track_caller]
    pub(super) fn flood_until_answered(&mut self, body: &str, limit: Duration) {
        self.flood_until(body, limit, |_, last| last.find("method").is_none());
    }

    #[track_caller]
    fn flood_until(&mut self, body: &str, limit: Duration, is_it: impl Fn(&Client, &Json) -> bool) {
        let done = Arc::new(AtomicBool::new(false));
        let input = self.stdin.as_ref().expect("stdin is open");
        let one = frame(body.as_bytes());
        let job = Job::Until(one.repeat((4 << 20) / one.len()), Arc::clone(&done));
        input.todo.send(job).expect("the writing thread");
        let deadline = Instant::now() + limit;
        let mut found = false;
        while !found && let Some(last) = self.next(deadline) {
            found = is_it(self, &last);
        }
        done.store(true, Ordering::Relaxed);
        self.written().expect("write to the server");
        assert!(found, "no result, but more input");
    }

    /// Waits until the documents have been told exactly `expected`, each as
    /// `name@version: first | second`, where the name is what follows `base`.
    /// Those without any diagnostic are not named. After that, nothing else
    /// comes for a while.
    #[track_caller]
    pub(super) fn expect(&mut self, base: &str, expected: &[&str]) {
        let deadline = Instant::now() + self.limit;
        while self.told(base) != expected {
            assert!(
                self.next(deadline).is_some(),
                "expected {expected:#?}, got {:#?}; the log is {}",
                self.told(base),
                self.log()
            );
        }
        while self.next(Instant::now() + QUIET).is_some() {}
        assert_eq!(self.told(base), expected, "after a while");
    }

    /// Waits until the document `uri` has been told about `version` of it.
    #[track_caller]
    pub(super) fn wait_for_version(&mut self, uri: &str, version: i64) -> &Published {
        let deadline = Instant::now() + self.limit;
        let is_told = |last: &Published| last.version == Some(version);
        while !self.published.get(uri).is_some_and(is_told) {
            assert!(
                self.next(deadline).is_some(),
                "nothing about version {version} of {uri}; the log is {}",
                self.log()
            );
        }
        &self.published[uri]
    }

    /// Whether `line` is one of those that `expect` would want by now.
    pub(super) fn is_told(&self, base: &str, line: &str) -> bool {
        self.told(base).iter().any(|told| told == line)
    }

    fn told(&self, base: &str) -> Vec<String> {
        let shown = self.published.iter().map(|(uri, now)| {
            let name = uri.strip_prefix(base).unwrap_or(uri);
            let version = now.version.map_or(String::new(), |v| format!("@{v}"));
            (now, format!("{name}{version}: {}", now.items.join(" | ")))
        });
        shown
            .filter(|(now, _)| !now.items.is_empty())
            .map(|(_, line)| line)
            .collect()
    }

    /// What is in the log so far.
    pub(super) fn log(&self) -> String {
        String::from_utf8_lossy(&self.log.lock().expect("the log")).into_owned()
    }

    /// Waits for a line of the log with `part`.
    #[track_caller]
    pub(super) fn wait_for_log(&self, part: &str) {
        let deadline = Instant::now() + self.limit;
        while !self.log().contains(part) {
            assert!(
                Instant::now() < deadline,
                "no {part:?} in the log: {}",
                self.log()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(super) fn close_stdin(&mut self) {
        let Input { todo, done } = self.stdin.take().expect("stdin is open");
        drop(todo);
        // Nothing is being written, so this only waits for the thread to end.
        assert!(
            done.recv_timeout(self.limit).is_err(),
            "nothing was to be written"
        );
    }

    pub(super) fn close_stderr(&mut self) {
        self.stderr.take().expect("stderr is held");
    }

    /// Waits for the server to end by itself, which it does without another word:
    /// stdout ends as well, right after the last message that was read.
    #[track_caller]
    pub(super) fn wait(&mut self) -> ExitStatus {
        let status = self.child.wait_within(self.limit);
        let deadline = Instant::now() + self.limit;
        match self.next_or_end(deadline) {
            Ending::Closed => status,
            Ending::Message(message) => panic!("one more message: {message:?}"),
            Ending::Late => panic!("stdout is open, but the server has ended"),
        }
    }

    /// Sends `body` until the server has ended because nobody reads its answers.
    ///
    /// Once is not enough: a process that another test is just starting has the
    /// pipes of this one as well until it runs its program, and as long as it
    /// does, they are not closed.
    pub(super) fn wait_with(&mut self, body: &str) -> ExitStatus {
        let deadline = Instant::now() + self.limit;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            // The server may be gone by now.
            let _ = self.write_within(Job::Once(frame(body.as_bytes())));
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the server goes on although nobody reads its answers");
    }

    /// Ends the server as an editor does.
    pub(super) fn stop(mut self) {
        assert_eq!(outcome(&self.ask("shutdown", "null")), "Null");
        self.notify("exit", "null");
        assert_eq!(self.wait().code(), Some(0), "the log is {}", self.log());
    }
}

/// The parameters of a question about `mark` in `text`, which has a `|` where the
/// cursor is, with `rest` after them.
pub(super) fn at(uri: &str, text: &str, mark: &str, rest: &str) -> String {
    let start = text
        .find(&mark.replace('|', ""))
        .unwrap_or_else(|| panic!("there is no {mark}"));
    let before = &text[..start + mark.find('|').expect("a cursor")];
    let line = before.matches('\n').count();
    let column = before.rsplit('\n').next().unwrap_or_default();
    format!(
        r#"{{"textDocument":{{"uri":{}}},"position":{{"line":{line},"character":{}}}{rest}}}"#,
        quote(uri),
        column.encode_utf16().count()
    )
}

/// The parameters of `textDocument/didChange`.
pub(super) fn change(uri: &str, version: i64, text: &str) -> String {
    format!(
        r#"{{"textDocument":{{"uri":{},"version":{version}}},"contentChanges":[{{"text":{}}}]}}"#,
        quote(uri),
        quote(text)
    )
}

/// `result`, or the code of the error. An answer has either.
#[track_caller]
pub(super) fn outcome(answer: &Json) -> String {
    match (answer.find("result"), answer.find("error")) {
        (Some(result), None) => format!("{result:?}"),
        (None, Some(error)) => {
            assert!(!error.get("message").str().is_empty(), "{answer:?}");
            error.get("code").int().expect("a code").to_string()
        }
        _ => panic!("no answer: {answer:?}"),
    }
}

/// A directory for the files of one test, by its real path.
pub(super) struct Files {
    _scratch: Scratch,
    pub(super) root: PathBuf,
}

impl Files {
    pub(super) fn new(files: &[(&str, &str)]) -> Files {
        let scratch = Scratch::new("lsp");
        let root = std::fs::canonicalize(scratch.path()).expect("canonicalize");
        let files_root = Files {
            _scratch: scratch,
            root,
        };
        for (name, text) in files {
            files_root.write(name, text);
        }
        files_root
    }

    pub(super) fn write(&self, name: &str, text: &str) {
        let path = self.root.join(name);
        std::fs::create_dir_all(path.parent().expect("a directory")).expect("create it");
        std::fs::write(path, text).expect("write a file");
    }

    pub(super) fn uri(&self, name: &str) -> String {
        uri(&self.root.join(name))
    }

    /// What every URI of these files starts with.
    pub(super) fn base(&self) -> String {
        format!("{}/", uri(&self.root))
    }

    pub(super) fn start(&self, compiler: &Compiler, entries: &[&str]) -> Client {
        Client::start(compiler, &[&self.root], entries)
    }
}
