// The extension in a real VS Code: TYPHOON=/path/to/typhoon node test/host/run.mjs typhoon.vsix
//
// Downloads the VS Code of test/vscode.json, or takes it from $VSCODE_CACHE, installs the package in it as a user
// would, and runs the suites of this directory there, with a screen of their own (xvfb-run). Linux on x86-64 only.
import assert from "node:assert/strict";
import { execFileSync, spawn } from "node:child_process";
import { createHash } from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));
const editor = JSON.parse(fs.readFileSync(new URL("../vscode.json", import.meta.url), "utf8"));
const LIMIT = 60_000; // for one suite, which takes about 15 seconds
const CRASH = 128 + os.constants.signals.SIGSEGV;
const SUITES = { suite: "one", folders: "folders.code-workspace" };

const { TYPHOON, VSCODE_CACHE = path.join(os.homedir(), ".cache", "typhoon-vscode") } = process.env;
const [vsix] = process.argv.slice(2);
assert.ok(vsix && fs.existsSync(vsix), "usage: node test/host/run.mjs FILE.vsix");
assert.ok(TYPHOON && path.isAbsolute(TYPHOON), "TYPHOON has to be the absolute path of the compiler");
assert.equal(`${process.platform}-${process.arch}`, editor.platform);

const GEO = `pub struct Quagga {
    east: int
    north: int
}

impl Quagga {
    pub fn distance(self) -> int {
        self.east * self.east + self.north * self.north
    }
}

pub fn okapi_area(place: Quagga) -> int {
    place.east * place.north
}
`;

const MAIN = `import geo;
import geo.Quagga;
import std.json;

fn main() {
    let place = Quagga(east=3, north=4);
    let writer = json.JsonWriter.new();
    writer.int(geo.okapi_area(place));
    print(place.east, place.distance(), writer.to_str());
}
`;

const digest = (data) => createHash("sha256").update(data).digest("hex");

// The archive is checked every time, wherever it comes from.
async function download() {
  const archive = path.join(VSCODE_CACHE, `${editor.version}-${editor.platform}.tar.gz`);
  if (fs.existsSync(archive) && digest(fs.readFileSync(archive)) === editor.sha256) return archive;
  console.log(`downloading VS Code ${editor.version}`);
  const response = await fetch(editor.url);
  assert.ok(response.ok, `${editor.url}: ${response.status}`);
  const data = Buffer.from(await response.arrayBuffer());
  assert.equal(digest(data), editor.sha256, `the SHA-256 of ${editor.url}`);
  fs.mkdirSync(VSCODE_CACHE, { recursive: true });
  fs.writeFileSync(`${archive}.new`, data);
  fs.renameSync(`${archive}.new`, archive);
  return archive;
}

function writeWorkspace(root) {
  for (const name of ["one", "two"]) {
    fs.mkdirSync(path.join(root, name));
    fs.writeFileSync(path.join(root, name, "geo.ty"), GEO);
    fs.writeFileSync(path.join(root, name, "main.ty"), MAIN);
    fs.writeFileSync(path.join(root, name, "other.ty"), "fn main() {}\n");
  }
  fs.mkdirSync(path.join(root, "plain"));
  const folders = ["plain", "one", "two"].map((name) => ({ path: name }));
  fs.writeFileSync(path.join(root, "folders.code-workspace"), JSON.stringify({ folders }));
}

const FLAGS = [
  "--no-sandbox", // the system may not let an ordinary user have the namespaces for it
  "--disable-gpu",
  "--disable-telemetry",
  "--disable-updates",
  "--disable-workspace-trust",
  "--skip-release-notes",
  "--skip-welcome",
];

// Runs one suite in a window of its own, and says whether it got to its end.
async function run(suite, code, extensions, root) {
  const directory = path.join(root, `run-${suite}`);
  const user = path.join(directory, "user");
  fs.mkdirSync(path.join(user, "User"), { recursive: true });
  const settings = { "typhoon.server.path": path.join(here, "server.sh"), "typhoon.entries": ["main.ty"] };
  fs.writeFileSync(path.join(user, "User", "settings.json"), JSON.stringify(settings));
  const args = [
    ...["-a", "-s", "-screen 0 1280x1024x24", path.join(code, "code"), path.join(root, SUITES[suite]), ...FLAGS],
    ...[`--user-data-dir=${user}`, `--extensions-dir=${extensions}`],
    `--extensionDevelopmentPath=${path.join(here, "carrier")}`,
    `--extensionTestsPath=${path.join(here, `${suite}.cjs`)}`,
  ];
  const HOST_SOURCES = path.join(here, "../../../../crates/std-sources/std");
  const env = { ...process.env, TYPHOON, HOST_DIR: directory, HOST_NODE: process.execPath, HOST_SOURCES };
  const log = fs.openSync(path.join(directory, "output"), "w");
  const child = spawn("xvfb-run", args, { env, detached: true, stdio: ["ignore", log, log] });
  const timer = setTimeout(() => process.kill(-child.pid, "SIGKILL"), LIMIT);
  const ended = await new Promise((resolve, reject) => {
    child.once("error", reject);
    child.once("exit", (code, signal) => resolve(code ?? signal));
  });
  clearTimeout(timer);
  const text = (name) => {
    const file = path.join(directory, name);
    return fs.existsSync(file) ? fs.readFileSync(file, "utf8") : "";
  };
  console.log(`${suite}:\n${text("result")}`);
  // On a busy machine VS Code now and then crashes while it quits. That is not for this test to judge, once the last
  // step is done and the extensions have ended well.
  const isQuit = ended === CRASH && /Extension host with pid \d+ exited with code: 0,/.test(text("output"));
  if (isQuit) console.log("VS Code crashed when it quit");
  const isDone = (ended === 0 || isQuit) && text("result").endsWith("done\n");
  if (!isDone) {
    for (const name of ["output", "fake", "servers", "overlaps"]) console.error(`--- ${name}\n${text(name)}`);
    const last = `log-${text("servers").trim().split("\n").at(-1)}`;
    console.error(`--- ${last}\n${text(last).split("\n").slice(-60).join("\n")}\n${suite} ended with ${ended}`);
  }
  return isDone;
}

const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "typhoon-host-")));
try {
  execFileSync("tar", ["-xzf", await download(), "-C", root]);
  const code = path.join(root, "VSCode-linux-x64");
  const extensions = path.join(root, "extensions");
  const flags = [`--extensions-dir=${extensions}`, `--user-data-dir=${path.join(root, "install")}`, "--no-sandbox"];
  execFileSync(path.join(code, "bin", "code"), ["--install-extension", path.resolve(vsix), ...flags], { stdio: "inherit" });
  writeWorkspace(root);
  for (const suite of Object.keys(SUITES)) if (!(await run(suite, code, extensions, root))) process.exitCode = 1;
} finally {
  fs.rmSync(root, { recursive: true, force: true });
}
