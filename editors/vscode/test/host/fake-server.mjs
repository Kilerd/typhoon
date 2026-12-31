// A language server that can do nothing, and writes down what happens to it: node fake-server.mjs DIRECTORY
//
// In DIRECTORY, `fake` gets a line `start PID`, `entries PID JSON`, `shutdown PID`, `eof PID` and `exit PID` for each
// of these. It does not mind the notification `exit`: it leaves after the end of its input, and not before the file
// `release` exists, so the test decides how long it is still there. The file `mode` can say
//
//   mute    it never answers
//   deaf    it answers `initialize` only, and minds neither the end of its input nor SIGTERM
//   hang    it closes its output when the file `hang` exists, and stays
import fs from "node:fs";
import path from "node:path";

const [directory] = process.argv.slice(2);
const file = (name) => path.join(directory, name);
const mode = fs.existsSync(file("mode")) ? fs.readFileSync(file("mode"), "utf8") : "";
const note = (what, more = "") => fs.appendFileSync(file("fake"), `${what} ${process.pid}${more}\n`);

const when = (name, run) => (fs.existsSync(file(name)) ? run() : setTimeout(when, 10, name, run));

function answer(id, result) {
  const body = JSON.stringify({ jsonrpc: "2.0", id, result });
  fs.writeSync(1, `Content-Length: ${Buffer.byteLength(body)}\r\n\r\n${body}`);
}

function receive({ id, method, params }) {
  if (method === "initialize") note("entries", ` ${JSON.stringify(params.initializationOptions.entries)}`);
  if (method === "shutdown") note("shutdown");
  if (id === undefined || method === undefined || mode === "mute" || (mode === "deaf" && method !== "initialize")) return;
  answer(id, method === "initialize" ? { capabilities: {} } : null);
}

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
if (mode === "hang") when("hang", () => fs.closeSync(1));
note("start");
