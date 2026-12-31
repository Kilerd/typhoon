// A language server that can do nothing, and writes down what happens to it: node fake-server.mjs DIRECTORY
//
// In DIRECTORY, `fake` gets a line `start PID`, `entries PID JSON`, `open PID`, `shutdown PID`, `eof PID` and `exit PID`
// for each of these, and `replied PID` when it has written its answer to `initialize`, or `replied PID unheard` when
// nobody could read that any more. It has no answer to a question about a place. It does not mind the notification
// `exit`: it leaves after the end of its input, and not before the file `release` exists, so the test decides how long
// it is still there. The file `mode` can say
//
//   mute    it never answers
//   deaf    it answers `initialize` only, minds neither the end of its input nor SIGTERM, and has a message then
//   refuse  it answers `initialize` with an error, and stays
//   held    it answers `initialize` when the file `held` exists
//   late    it answers `initialize` when its input ends
//   noise   it writes something else than the protocol first
//   bad     it answers `initialize` with a message that is no JSON, and with a good one when the file `bad` exists
//   bad+good, good+bad  it writes both at once, in this order
//   hang    it closes its output when the file `hang` exists, and stays
//   crash   it ends when the file `crash` exists
//   heir    the same with the file `heir`, and a child of it keeps the output open
//   broken  it writes something else than the protocol when the file `broken` exists, and goes on
//   sated   it stops reading when the file `sated` exists, and ends half a second later
import { spawn } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const [directory] = process.argv.slice(2);
const file = (name) => path.join(directory, name);
const mode = fs.existsSync(file("mode")) ? fs.readFileSync(file("mode"), "utf8") : "";
const note = (what, more = "") => fs.appendFileSync(file("fake"), `${what} ${process.pid}${more}\n`);

const when = (name, run) => (fs.existsSync(file(name)) ? run() : setTimeout(when, 10, name, run));

const frame = (body) => `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`;
const BAD = frame("}{");

const CAPABILITIES = { textDocumentSync: { openClose: true, change: 2 }, hoverProvider: true };

// Whether somebody still reads.
function write(text) {
  try {
    fs.writeSync(1, text);
    return true;
  } catch (error) {
    if (error.code !== "EPIPE") throw error;
    return false;
  }
}
const say = (message) => write(frame(JSON.stringify({ jsonrpc: "2.0", ...message })));
const answer = (id, more) => say({ id, ...more });

// How `initialize` is answered with `good`.
let atEnd = () => undefined;
function welcome(good) {
  const works = () => note("replied", write(good) ? "" : " unheard");
  if (mode === "late") atEnd = works;
  else if (mode === "held") when("held", works);
  else if (mode === "bad") {
    write(BAD);
    when("bad", works);
  } else if (mode === "bad+good") write(BAD + good);
  else if (mode === "good+bad") write(good + BAD);
  else works();
}

function receive({ id, method, params }) {
  if (method === "initialize") note("entries", ` ${JSON.stringify(params.initializationOptions.entries)}`);
  if (method === "shutdown") note("shutdown");
  if (method === "textDocument/didOpen") note("open");
  if (id === undefined || method === undefined || mode === "mute" || (mode === "deaf" && method !== "initialize")) return;
  if (method === "textDocument/hover") return answer(id, { error: { code: -32603, message: "no idea" } });
  if (method !== "initialize") return answer(id, { result: null });
  if (mode === "refuse") return answer(id, { error: { code: -32603, message: "not today" } });
  welcome(frame(JSON.stringify({ jsonrpc: "2.0", id, result: { capabilities: CAPABILITIES } })));
}

const crash = () => process.exit(3);
const babble = () => write("hello\r\n\r\n");
const HAPPENS = {
  hang: () => fs.closeSync(1),
  crash,
  heir: () => spawn("sleep", ["2"], { stdio: ["ignore", "inherit", "ignore"], detached: true }).once("spawn", crash),
  broken: babble,
  sated() {
    process.stdin.once("close", () => fs.closeSync(0)).destroy(); // Node leaves the input itself open
    setTimeout(crash, 500);
  },
};

let input = Buffer.alloc(0);
process.stdin.on("data", (data) => {
  input = Buffer.concat([input, data]);
  for (;;) {
    const head = /^Content-Length: (\d+)\r\n(?:.*\r\n)*?\r\n/.exec(input.toString("latin1"));
    if (!head) return;
    const end = head[0].length + Number(head[1]);
    if (input.length < end) return;
    const message = JSON.parse(input.subarray(head[0].length, end).toString("utf8"));
    input = input.subarray(end);
    receive(message);
  }
});
process.stdin.on("end", () => {
  note("eof");
  if (mode === "deaf") return say({ method: "window/showMessage", params: { type: 1, message: "still here" } });
  atEnd();
  when("release", () => {
    note("exit");
    process.exit(0);
  });
});
if (mode === "deaf") {
  process.on("SIGTERM", () => undefined);
  setInterval(() => undefined, 1000);
}
if (HAPPENS[mode]) when(mode, HAPPENS[mode]);
note("start");
if (mode === "noise") babble();
