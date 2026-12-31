// `Server` in src/extension.ts, from `activate` to `deactivate`: real processes, and stand-ins for the editor.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, afterEach, it } from "node:test";
import { fileURLToPath } from "node:url";
import { Editor } from "./editor.mjs";
import { LanguageClient, loadWithStandIn, writeScript } from "./stub.mjs";

// All paths have a quote in them, as the directory of a checkout may have.
const root = fs.mkdtempSync(path.join(os.tmpdir(), "typhoon-server's-"));
const FAKE = path.join(root, "it's fake.mjs");
fs.copyFileSync(fileURLToPath(new URL("fake.mjs", import.meta.url)), FAKE);
after(() => fs.rmSync(root, { recursive: true }));

async function eventually(what, check, limit = 10_000) {
  for (const start = performance.now(); performance.now() - start < limit; ) {
    if (await check()) return;
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  assert.fail(`waited too long for ${what}`);
}

const extensions = new Set(); // those that are not closed
afterEach(async () => {
  for (const extension of extensions) await extension.deactivate(); // a test has failed: nothing may keep running
  extensions.clear();
});

// An activated extension whose server is `modes[0]`, with a path for each mode of test/fake.mjs.
function open(...modes) {
  const place = fs.mkdtempSync(path.join(root, "case-"));
  const log = path.join(place, "log");
  fs.writeFileSync(log, "");
  fs.writeFileSync(path.join(place, "release"), "");
  const paths = modes.map((mode) =>
    writeScript(path.join(place, mode || "good"), process.execPath, FAKE, log, path.join(place, "release"), mode));
  const editor = new Editor({ "server.path": paths[0], entries: ["main.ty"] });
  const extension = loadWithStandIn(editor);
  extensions.add(extension);
  const context = { subscriptions: [] };
  const server = extension.activate(context);
  const read = () => fs.readFileSync(log, "utf8").split("\n").slice(0, -1);
  const settings = () => JSON.stringify([editor.settings["server.path"], editor.settings.entries]);
  return {
    editor, paths, place, server, read,
    ready: () => server.ready(settings()),
    use: (file) => editor.change({ "server.path": file }),
    restart: () => editor.commands.get("typhoon.restartServer")(),
    async close() {
      extensions.delete(extension);
      await extension.deactivate();
      for (const item of context.subscriptions) item.dispose();
      assert.deepEqual(editor.books(), []);
    },
  };
}

// The processes in the order of their starts, each of them gone before the next one came.
function headToTail(lines) {
  const starts = lines.filter((line) => line.startsWith("start"));
  const pids = starts.map((line) => Number(line.split(" ")[1]));
  const order = lines.filter((line) => /^(start|exit)/.test(line));
  assert.deepEqual(order, pids.flatMap((pid) => [`start ${pid}`, `exit ${pid}`]));
  return pids;
}

it("one that works, one that does not exist, and one that works again", async () => {
  const world = open("");
  assert.equal(await world.ready(), 1);
  const first = world.server.state.pid;
  world.editor.choice = "Open Settings";
  world.use(path.join(world.place, "nothing"));
  for (let i = 0; i < 2; i++) await assert.rejects(world.ready(), { code: "ENOENT" });
  assert.deepEqual([world.server.state.pid, world.server.state.isUsable], [undefined, false]);
  assert.equal(LanguageClient.all.at(-1).state, "failed", "the client knows as well");
  await eventually("the settings", () => world.editor.executed.length === 1);
  assert.deepEqual(world.editor.executed, [["workbench.action.openSettings", "typhoon.server.path"]]);
  assert.equal(world.editor.messages.length, 1);
  assert.match(world.editor.messages[0][0], /ENOENT/);
  world.use(world.paths[0]);
  assert.equal(await world.ready(), 3);
  const third = world.server.state.pid;
  await world.close();
  assert.deepEqual(headToTail(world.read()), [first, third]);
  // The input stays open until the client has said goodbye.
  for (const pid of [first, third]) assert.ok(world.read().includes(`told ${pid}`));
  const { options } = LanguageClient.all.at(-1);
  assert.deepEqual(options.initializationOptions, { entries: ["main.ty"] });
});

it("a client that asks for its process when another one has taken its place", async () => {
  let release;
  LanguageClient.hold = new Promise((resolve) => (release = resolve));
  const world = open("");
  await eventually("the first one", () => world.server.state.gen === 1);
  const late = LanguageClient.all.at(-1);
  await world.restart();
  assert.equal(await world.ready(), 2);
  release();
  await assert.rejects(late.serverOptions(), /this server was started before/);
  await new Promise((resolve) => setTimeout(resolve, 200));
  assert.equal(world.read().filter((line) => line.startsWith("start")).length, 1, "nobody would end a second one");
  const { pid } = world.server.state;
  await world.close();
  assert.deepEqual(headToTail(world.read()), [pid]);
});

it("one that refuses to work and stays", async () => {
  const world = open("refuse", "");
  await assert.rejects(world.ready(), /the server said no/);
  assert.equal(world.server.state.isUsable, false);
  assert.deepEqual(world.read(), [`start ${world.server.state.pid}`]);
  world.use(world.paths[1]);
  assert.equal(await world.ready(), 2);
  assert.equal(world.editor.messages.length, 1, "none about the end: it is the extension that ended it");
  await world.close();
  assert.equal(headToTail(world.read()).length, 2);
});

it("one that closes its output and stays", async () => {
  const world = open("hang");
  await world.ready();
  const { pid } = world.server.state;
  process.kill(pid, "SIGUSR2");
  await eventually("the end of the connection", () => !world.server.state.isUsable);
  await assert.rejects(world.ready(), /the server has stopped/);
  assert.deepEqual(world.read(), [`start ${pid}`]);
  assert.equal(world.server.state.gen, 1, "it does not start again by itself");
  assert.equal(world.editor.messages.length, 1);
  assert.match(world.editor.messages[0][0], /Typhoon: Restart Language Server/);
  await world.restart();
  assert.equal(await world.ready(), 2);
  await world.close();
  assert.equal(headToTail(world.read()).length, 2);
});

it("one that ends while a child of it keeps its output open", async () => {
  const world = open("heir");
  await world.ready();
  const { pid } = world.server.state;
  process.kill(pid, "SIGUSR2");
  // The child keeps it open for two seconds.
  await eventually("the end of the process", () => !world.server.state.isUsable, 1000);
  await eventually("the client to know of it", () => LanguageClient.all.at(-1).state === "stopped", 1000);
  assert.match(world.editor.messages[0][0], /Typhoon: Restart Language Server/);
  await assert.rejects(world.ready(), /the server has stopped/);
  await world.restart();
  assert.equal(await world.ready(), 2);
  await world.close();
  assert.equal(headToTail(world.read()).length, 2);
});

it("a path with which no process can even be asked for", async () => {
  const world = open("");
  await world.ready();
  world.use("nothing\0");
  await assert.rejects(world.ready(), { code: "ERR_INVALID_ARG_VALUE" });
  assert.deepEqual([world.server.state.gen, world.server.state.pid], [2, undefined]);
  world.use(world.paths[0]);
  assert.equal(await world.ready(), 3);
  await world.close();
  assert.equal(headToTail(world.read()).length, 2);
});

it("one that is told to go is not at work any more, before it has gone", async () => {
  const world = open("");
  await world.ready();
  const client = LanguageClient.all.at(-1);
  assert.equal(client.isAtWork(), true);
  const next = world.restart();
  await eventually("the goodbye", () => client.state === "stopping");
  assert.equal(client.isAtWork(), false);
  await next;
  await world.close();
});

it("one that is cut off is not heard any more, not even with what it has said before", async () => {
  const world = open("");
  await world.ready();
  const { messageStrategy } = LanguageClient.all.at(-1).options.connectionOptions;
  const heard = [];
  messageStrategy.handleMessage("before", (message) => heard.push(message));
  await world.close();
  messageStrategy.handleMessage("after", (message) => heard.push(message));
  assert.deepEqual(heard, ["before"]);
});
