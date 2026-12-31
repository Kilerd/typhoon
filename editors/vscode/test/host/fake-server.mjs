// A language server that can do nothing, and writes down what happens to it: node fake-server.mjs DIRECTORY
//
// It has no answer to a question about a place. In DIRECTORY, `fake` gets a line `start PID`, `entries PID JSON`, `shutdown PID`, `eof PID` and `exit PID` for each
// of these. It does not mind the notification `exit`: it leaves after the end of its input, and not before the file
// `release` exists, so the test decides how long it is still there. The file `mode` can say
//
//   mute    it never answers
//   deaf    it answers `initialize` only, and minds neither the end of its input nor SIGTERM
//   refuse  it answers `initialize` with an error, and stays
//   late    it answers `initialize` when its input ends
//   noise   it writes something else than the protocol first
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

const CAPABILITIES = { textDocumentSync: { openClose: true, change: 2 }, hoverProvider: true };

function answer(id, more) {
  const body = JSON.stringify({ jsonrpc: "2.0", id, ...more });
  fs.writeSync(1, `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`);
}

function receive({ id, method, params }) {
  if (method === "initialize") note("entries", ` ${JSON.stringify(params.initializationOptions.entries)}`);
  if (method === "shutdown") note("shutdown");
  if (id === undefined || method === undefined || mode === "mute" || (mode === "deaf" && method !== "initialize")) return;
  if (method === "textDocument/hover") return answer(id, { error: { code: -32603, message: "no idea" } });
  if (method !== "initialize") return answer(id, { result: null });
  if (mode === "refuse") return answer(id, { error: { code: -32603, message: "not today" } });
  const works = () => answer(id, { result: { capabilities: CAPABILITIES } });
  if (mode === "late") return process.stdin.once("end", works);
  works();
}

const crash = () => process.exit(3);
const babble = () => fs.writeSync(1, "hello\r\n\r\n");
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
  if (mode === "deaf") return;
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
