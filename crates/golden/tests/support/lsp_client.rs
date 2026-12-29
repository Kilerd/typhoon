//! A client of `typhoon lsp`, as an editor is one: it sends messages, and keeps
//! what every document has been told last.
//!
//! A thread reads the stdout of the server and accepts nothing but frames, from
//! the first byte on, so each test also checks that nothing else gets there.
//! Every wait has a limit.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, ChildStdin, ChildStdout, ExitStatus, Stdio};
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
}

/// The diagnostics of one document, as they were sent last.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Published {
    pub(super) version: Option<i64>,
    /// `line:character message`, with the first line of the message alone, and
    /// both numbers as they were sent.
    pub(super) items: Vec<String>,
}

pub(super) struct Client {
    child: KillOnDrop,
    stdin: Option<ChildStdin>,
    stderr: Option<ChildStderr>,
    frames: mpsc::Receiver<Result<Json, String>>,
    log: Arc<Mutex<Vec<u8>>>,
    last_id: i64,
    /// By URI. A document that was told that it has none is there as well.
    pub(super) published: BTreeMap<String, Published>,
    /// Every message with diagnostics, in order.
    pub(super) history: Vec<Json>,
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

/// The parameters of `initialize` for a client that shows all there is.
pub(super) fn initialize_params(folders: &[&Path], entries: &[&str]) -> String {
    let folders: Vec<String> = folders
        .iter()
        .map(|folder| format!(r#"{{"uri":{},"name":"it"}}"#, quote(&uri(folder))))
        .collect();
    let entries: Vec<String> = entries.iter().map(|entry| quote(entry)).collect();
    format!(
        r#"{{"processId":null,"capabilities":{{"textDocument":{{"publishDiagnostics":{{"relatedInformation":true,"versionSupport":true}}}}}},"workspaceFolders":[{}],"initializationOptions":{{"entries":[{}]}}}}"#,
        folders.join(","),
        entries.join(",")
    )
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
fn spawn_frame_reader(stdout: ChildStdout, limit: usize) -> mpsc::Receiver<Result<Json, String>> {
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
    pub(super) fn spawn(compiler: &Compiler, options: &Options) -> Client {
        let mut cmd = compiler.command();
        cmd.arg("lsp")
            .env_remove("TYPHOON_LSP_LOG")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if options.debug {
            cmd.env("TYPHOON_LSP_LOG", "debug");
        }
        let mut child = spawn_with_default_signals(&mut cmd, None);
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("piped stdout");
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
            stdin,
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

    /// Writes `bytes` as they are.
    pub(super) fn write(&mut self, bytes: &[u8]) {
        let stdin = self.stdin.as_mut().expect("stdin is open");
        stdin.write_all(bytes).expect("write to the server");
        stdin.flush().expect("write to the server");
    }

    pub(super) fn send(&mut self, body: &str) {
        self.write(&frame(body.as_bytes()));
    }

    pub(super) fn notify(&mut self, method: &str, params: &str) {
        self.send(&notification(method, params));
    }

    /// Sends a request, and returns the whole answer.
    pub(super) fn ask(&mut self, method: &str, params: &str) -> Json {
        self.last_id += 1;
        let id = self.last_id;
        self.send(&request(id, method, params));
        let answer = self.answer();
        assert_eq!(answer.get("id").int(), Some(id), "{answer:?}");
        answer
    }

    /// The next message that is no notification.
    pub(super) fn answer(&mut self) -> Json {
        let deadline = Instant::now() + LIMIT;
        loop {
            let message = self.next(deadline).unwrap_or_else(|| {
                panic!("no answer; the log is {}", self.log());
            });
            if *message.get("method") == Json::Null {
                return message;
            }
        }
    }

    /// The next message, or `None` once `deadline` has passed. Diagnostics are
    /// kept as well.
    pub(super) fn next(&mut self, deadline: Instant) -> Option<Json> {
        let left = deadline.saturating_duration_since(Instant::now());
        let message = match self.frames.recv_timeout(left) {
            Ok(Ok(message)) => message,
            Ok(Err(why)) => panic!("{why}; the log is {}", self.log()),
            Err(RecvTimeoutError::Timeout) => return None,
            Err(RecvTimeoutError::Disconnected) => {
                panic!("the server has closed stdout; the log is {}", self.log())
            }
        };
        if *message.get("method") != Json::Null {
            assert_eq!(
                message.get("method").str(),
                "textDocument/publishDiagnostics"
            );
            self.keep(&message);
        }
        Some(message)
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
    pub(super) fn wait_for_end(&mut self) {
        let deadline = Instant::now() + LIMIT;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(left) {
                Ok(Ok(_)) => {}
                Ok(Err(why)) => panic!("{why}"),
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) => panic!("stdout is still open"),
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
    /// message with diagnostics, within `limit`. The server nearly always has
    /// something to read then: it has more to do for each frame than it takes
    /// to write one.
    #[track_caller]
    pub(super) fn flood_until_published(&mut self, body: &str, limit: Duration) {
        let mut stdin = self.stdin.take().expect("stdin is open");
        let bytes = frame(body.as_bytes());
        let done = Arc::new(AtomicBool::new(false));
        let stop = Arc::clone(&done);
        let writer = std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                stdin.write_all(&bytes).expect("write to the server");
            }
            stdin
        });
        let before = self.history.len();
        let deadline = Instant::now() + limit;
        while self.history.len() == before && self.next(deadline).is_some() {}
        done.store(true, Ordering::Relaxed);
        self.stdin = Some(writer.join().expect("the writer"));
        assert!(self.history.len() > before, "no result, but more input");
    }

    /// Waits until the documents have been told exactly `expected`, each as
    /// `name@version: first | second`, where the name is what follows `base`.
    /// Those without any diagnostic are not named. After that, nothing else
    /// comes for a while.
    #[track_caller]
    pub(super) fn expect(&mut self, base: &str, expected: &[&str]) {
        let deadline = Instant::now() + LIMIT;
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
        let deadline = Instant::now() + LIMIT;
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
        self.stdin = None;
    }

    pub(super) fn close_stderr(&mut self) {
        self.stderr.take().expect("stderr is held");
    }

    pub(super) fn wait(&mut self) -> ExitStatus {
        self.child.wait_within(LIMIT)
    }

    /// Sends `body` until the server has ended because nobody reads its answers.
    ///
    /// Once is not enough: a process that another test is just starting has the
    /// pipes of this one as well until it runs its program, and as long as it
    /// does, they are not closed.
    pub(super) fn wait_with(&mut self, body: &str) -> ExitStatus {
        let deadline = Instant::now() + LIMIT;
        while Instant::now() < deadline {
            if let Some(status) = self.child.try_wait().expect("try_wait") {
                return status;
            }
            let stdin = self.stdin.as_mut().expect("stdin is open");
            // The server may be gone by now.
            let _ = stdin.write_all(&frame(body.as_bytes()));
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the server goes on although nobody reads its answers");
    }

    /// Ends the server as an editor does.
    pub(super) fn stop(mut self) {
        let answer = self.ask("shutdown", "null");
        assert_eq!(answer.get("result"), &Json::Null);
        assert_eq!(answer.get("error"), &Json::Null);
        self.notify("exit", "null");
        assert_eq!(self.wait().code(), Some(0), "the log is {}", self.log());
    }
}

/// The parameters of `textDocument/didChange`.
pub(super) fn change(uri: &str, version: i64, text: &str) -> String {
    format!(
        r#"{{"textDocument":{{"uri":{},"version":{version}}},"contentChanges":[{{"text":{}}}]}}"#,
        quote(uri),
        quote(text)
    )
}

/// `result`, or the code of the error.
pub(super) fn outcome(answer: &Json) -> String {
    match answer.at("error.code").int() {
        Some(code) => code.to_string(),
        None => format!("{:?}", answer.get("result")),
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
