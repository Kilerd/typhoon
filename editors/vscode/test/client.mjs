// The extension with the real `vscode-languageclient`, in an editor that keeps the books: what a server leaves behind,
// what the user is told, and what the log gets. The servers are those of test/host/fake-server.mjs.
import assert from "node:assert/strict";
import { ChildProcess } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, afterEach, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { Editor, Uri } from "./editor.mjs";
import { loadExtension, writeScript } from "./stub.mjs";

const SERVER = fileURLToPath(new URL("host/fake-server.mjs", import.meta.url));
const SECRET = "axolotl"; // stands in the document only
const root = fs.mkdtempSync(path.join(os.tmpdir(), "typhoon-client-"));
after(() => fs.rmSync(root, { recursive: true }));

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function eventually(what, check, limit = 10_000) {
  for (const start = performance.now(); performance.now() - start < limit; await sleep(5)) if (await check()) return;
  assert.fail(`waited too long for ${what}`);
}

const worlds = new Set(); // those that are not closed
afterEach(async () => {
  for (const world of worlds) await world.extension.deactivate(); // a test has failed: nothing may keep running
  worlds.clear();
});

class World {
  constructor(mode) {
    worlds.add(this);
    this.place = fs.mkdtempSync(path.join(root, "case-"));
    this.write("release");
    this.write("mode", mode);
    this.path = writeScript(path.join(this.place, "server"), process.execPath, SERVER, this.place);
    const text = `fn ${SECRET}() {}\n`;
    this.document = { uri: Uri.file("/main.ty"), languageId: "typhoon", version: 1, isDirty: false, getText: () => text };
    this.editor = new Editor({ "server.path": this.path, entries: ["main.ty"] }, [this.document]);
    this.replaced = this.replaceable();
    [this.extension, this.library] = loadExtension(this.editor);
    this.context = { subscriptions: [] };
    this.server = this.extension.activate(this.context);
  }
  // The functions that the extension replaces for a moment.
  replaceable() {
    const { onDidOpenTextDocument, onDidChangeTextDocument, onDidCloseTextDocument } = this.editor.vscode.workspace;
    return [onDidOpenTextDocument, onDidChangeTextDocument, onDidCloseTextDocument];
  }
  write(name, text = "") {
    fs.writeFileSync(path.join(this.place, name), text);
  }
  // The lines of the servers, as [what, pid, more].
  events() {
    const file = path.join(this.place, "fake");
    const lines = fs.existsSync(file) ? fs.readFileSync(file, "utf8").split("\n").slice(0, -1) : [];
    return lines.map((line) => line.split(" "));
  }
  // What happened to one of them, in order.
  story(pid) {
    const own = this.events().filter(([, number]) => Number(number) === pid);
    return own.map(([what, , more]) => (more === "unheard" ? `${what} ${more}` : what));
  }
  // Waits for the next server, after the first `known` lines, to be asked what it can do.
  asked(known = 0) {
    return eventually("the first question", () => this.events().slice(known).some(([what]) => what === "entries"));
  }
  // The first server, once it has been asked.
  async started() {
    await this.asked();
    return { pid: Number(this.events()[0][1]) };
  }
  ready() {
    const { settings } = this.editor;
    return this.server.ready(JSON.stringify([settings["server.path"], settings.entries]));
  }
  // Another server of this kind in place of the one before.
  async use(mode, file = this.path) {
    this.write("mode", mode);
    if (file === this.editor.settings["server.path"]) void this.editor.commands.get("typhoon.restartServer")();
    else this.editor.change({ "server.path": file });
    return this.ready();
  }
  // The user types something.
  type() {
    this.document.version++;
    const at = { line: 0, character: 0 };
    const contentChanges = [{ range: { start: at, end: at }, rangeOffset: 0, rangeLength: 0, text: "#" }];
    this.editor.fire("workspace.onDidChangeTextDocument", { document: this.document, contentChanges });
  }
  // The user points at something.
  hover() {
    const [, provider] = this.editor.calls("languages.registerHoverProvider").at(-1);
    const { token } = new this.editor.vscode.CancellationTokenSource();
    return provider.provideHover(this.document, { line: 0, character: 0 }, token);
  }
  // Calls `see` with every state that a client of the library gets into from now on.
  watchStates(see) {
    const { prototype } = Object.getPrototypeOf(this.library.LanguageClient);
    const { get, set } = Object.getOwnPropertyDescriptor(prototype, "$state");
    const noting = function (value) {
      set.call(this, value);
      see(value);
    };
    Object.defineProperty(prototype, "$state", { configurable: true, get, set: noting });
  }
  async close() {
    assert.deepEqual(this.replaceable(), this.replaced);
    worlds.delete(this);
    await this.extension.deactivate();
    for (const item of this.context.subscriptions) item.dispose();
    await eventually("the end of everything", () => this.editor.books().length === 0, 1000).catch(() => undefined);
    assert.deepEqual(this.editor.books(), []);
  }
}

// What there is without any server.
const BASE = ["commands.registerCommand 1", "window.createOutputChannel 1"];
BASE.push("workspace.onDidChangeConfiguration 1", "workspace.onDidChangeWorkspaceFolders 1");

describe("what a server leaves behind", () => {
  it("nothing, whether it worked, was refused, or did not exist", async () => {
    const world = new World("");
    await world.ready();
    const books = world.editor.books();
    // The library listens because of the open document, and for notebooks.
    const expected = ["languages.registerHoverProvider 1", "tabGroups.onDidChangeTabs 1"];
    expected.push("window.onDidChangeVisibleTextEditors 1", "workspace.onDidOpenTextDocument 2");
    for (const name of expected) assert.ok(books.includes(name), `${name} in ${books.join(", ")}`);
    for (let i = 0; i < 4; i++) {
      await world.use("");
      assert.deepEqual(world.editor.books(), books, `after ${i + 1} restarts`);
    }
    const nothing = path.join(world.place, "nothing");
    let failed;
    for (let i = 0; i < 4; i++) {
      await assert.rejects(world.use("", nothing), { code: "ENOENT" });
      assert.deepEqual(world.editor.books(), (failed ??= world.editor.books()), `after ${i + 1} failures`);
    }
    for (const mode of ["refuse", "noise", "refuse", "noise"]) await assert.rejects(world.use(mode, world.path));
    await world.use("");
    assert.deepEqual(world.editor.books(), books);
    await world.close();
  });

  it("everything while it may still be there", async (test) => {
    const world = new World("deaf");
    await world.ready();
    const books = world.editor.books();
    const kill = test.mock.method(ChildProcess.prototype, "kill", () => true); // as if the system took its time
    await assert.rejects(world.use(""), /the previous server is still running/);
    assert.ok(kill.mock.callCount() > 0);
    const left = world.editor.books();
    for (const name of ["window.onDidChangeVisibleTextEditors 1", "workspace.onDidCloseTextDocument 1"]) {
      assert.ok(left.includes(name), `${name} in ${left.join(", ")}`);
    }
    kill.mock.restore();
    await world.use("");
    assert.deepEqual(world.editor.books(), books);
    assert.equal(world.editor.messages.length, 1);
    await world.close();
  });
});

describe("what a server leaves behind that has not started", () => {
  it("nothing when its answer comes after it was told to go", async () => {
    const world = new World("late");
    fs.rmSync(path.join(world.place, "release")); // it stays after its answer
    const { pid } = await world.started();
    const states = [];
    world.watchStates((state) => states.push(state));
    const next = world.use("");
    await eventually("its answer", () => world.story(pid).includes("replied unheard"));
    await sleep(200); // whatever comes of it
    assert.ok(!states.includes("running"), states.join());
    world.write("release");
    await next;
    assert.deepEqual(world.story(pid), ["start", "entries", "eof", "replied unheard", "exit"]);
    assert.equal(world.editor.calls("languages.registerHoverProvider").length, 1, "for the next one only");
    const books = world.editor.books();
    await world.use("");
    assert.deepEqual(world.editor.books(), books);
    assert.deepEqual(world.editor.messages, []);
    await world.close();
  });

  it("nothing when it is told to go while the client registers what it can do", async () => {
    const world = new World("");
    await world.ready();
    const books = world.editor.books();
    // The client says that it runs, and has not registered anything yet.
    let count = 0;
    world.watchStates((state) => {
      if (state === "running" && count++ < 3) void world.editor.commands.get("typhoon.restartServer")();
    });
    void world.use("").catch(() => undefined);
    await eventually("three of them", () => count > 3);
    await world.ready();
    assert.deepEqual(world.editor.books(), books);
    assert.deepEqual(world.editor.messages, []);
    await world.close();
  });

  it("no listener when there is no process to be asked for", async () => {
    const world = new World("");
    await world.ready();
    for (let i = 0; i < 2; i++) await assert.rejects(world.use("", `nothing${i}\0`), { code: "ERR_INVALID_ARG_VALUE" });
    await world.close();
  });

  it("nothing when there is no client for it", async () => {
    const world = new World("");
    await world.ready();
    const books = world.editor.books();
    const broken = { broken: "workspace.onDidCloseTextDocument" }; // the last one that the library subscribes to
    for (const change of [broken, { version: "1.0.0" }, broken, { version: "1.0.0" }]) {
      const { version } = world.editor;
      Object.assign(world.editor, change);
      await assert.rejects(world.use(""), /nobody can listen|requires VS Code version/);
      assert.deepEqual(world.editor.books(), BASE);
      Object.assign(world.editor, { broken: undefined, version });
    }
    assert.equal(world.editor.messages.length, 4);
    await world.use("");
    assert.deepEqual(world.editor.books(), books);
    await world.close();
  });
});

describe("a server whose messages cannot be read", () => {
  for (const mode of ["bad", "bad+good", "good+bad"]) {
    it(`is not listened to any more, even when it answers after that: ${mode}`, async () => {
      const world = new World(mode);
      fs.rmSync(path.join(world.place, "release")); // it stays
      const states = [];
      world.watchStates((state) => states.push(state));
      await assert.rejects(world.ready(), /JSON/);
      const { pid } = await world.started();
      if (mode === "bad") {
        world.write("bad");
        await eventually("its answer", () => world.story(pid).includes("replied unheard"));
      }
      await sleep(200); // whatever comes of it
      assert.ok(!states.includes("running"), states.join());
      assert.deepEqual(world.editor.calls("languages.registerHoverProvider"), []);
      assert.ok(!world.story(pid).includes("open"), "it was not given the open document");
      assert.ok(!world.story(pid).includes("exit"), "nothing else has ended it");
      assert.equal(world.editor.messages.length, 1);
      assert.match(world.editor.messages[0][0], /^No Typhoon language server: .*JSON/);
      world.write("release");
      await world.use("");
      await world.close();
    });
  }
});

// How a server can fail, the message, and its button.
const FAILURES = {
  "does not exist": ["", /^No Typhoon language server: .*ENOENT/, "Open Settings"],
  "refuses to work": ["refuse", /^No Typhoon language server: not today/, "Open Settings"],
  "does not speak the protocol": ["noise", /^No Typhoon language server: /, "Open Settings"],
  "closes its output": ["hang", /"Typhoon: Restart Language Server"/, "Go to Output"],
  "crashes": ["crash", /"Typhoon: Restart Language Server"/, "Go to Output"],
  "crashes while a child of it lives on": ["heir", /"Typhoon: Restart Language Server"/, "Go to Output"],
  "sends something that is no message": ["broken", /"Typhoon: Restart Language Server"/, "Go to Output"],
  "stops reading": ["sated", /"Typhoon: Restart Language Server"/, "Go to Output"],
};
describe("what the user is told, once, when the server", () => {
  for (const [name, [mode, text, button]] of Object.entries(FAILURES)) {
    it(name, async () => {
      const world = new World("");
      await world.ready();
      const isUp = button === "Go to Output";
      const next = world.use(mode, mode === "" ? path.join(world.place, "nothing") : world.path);
      if (isUp) {
        await next;
        assert.deepEqual(world.editor.messages, []);
        world.write(mode);
        // The user types until it is noticed, and once more after that.
        for (let isOver = false; !isOver; await sleep(5)) {
          isOver = !world.server.state.isUsable;
          world.type();
        }
        const used = () => world.editor.books().includes("languages.registerHoverProvider 1");
        await eventually("the client to take back what it offers", () => !used());
      } else await assert.rejects(next);
      await sleep(100); // a second message would come by now
      assert.equal(world.editor.messages.length, 1, JSON.stringify(world.editor.messages));
      assert.match(world.editor.messages[0][0], text);
      assert.deepEqual(world.editor.messages[0].slice(1), [button]);
      await world.use("", world.path);
      await world.close();
      assert.equal(world.editor.messages.length, 1, "nothing about the end that the extension brought about");
    });
  }
});

describe("what the user is told", () => {
  it("once, when the server crashes while the user types", async () => {
    const world = new World("");
    await world.ready();
    process.kill(world.server.state.pid, "SIGKILL");
    for (let i = 0; i < 20; i++) {
      world.type();
      await sleep(1);
    }
    await sleep(100);
    assert.equal(world.editor.messages.length, 1, JSON.stringify(world.editor.messages));
    assert.match(world.editor.messages[0][0], /"Typhoon: Restart Language Server"/);
    await world.close();
  });

  it("by the library, when a question cannot be answered", async () => {
    const world = new World("");
    await world.ready();
    await assert.rejects(world.hover(), /no idea/);
    assert.equal(world.editor.messages.length, 1, JSON.stringify(world.editor.messages));
    assert.match(world.editor.messages[0][0], /^Request textDocument\/hover failed/);
    assert.ok(world.editor.log.some(([level, text]) => level === "error" && text.includes("no idea")));
    assert.ok(world.server.state.isUsable);
    await world.close();
  });

  it("nothing about a server that the extension stops", async () => {
    const world = new World("");
    await world.ready();
    for (const mode of ["mute", "", "deaf", ""]) {
      const known = world.events().length;
      const next = world.use(mode);
      if (mode === "mute") {
        next.catch(() => undefined);
        await world.asked(known);
      } else await next;
    }
    await world.close();
    assert.deepEqual(world.editor.messages, []);
  });

  it("where to look, when the button is taken", async () => {
    const world = new World("crash");
    await world.ready();
    world.editor.choice = "Go to Output";
    world.write("crash");
    await eventually("the output", () => world.editor.shown.length > 0);
    assert.deepEqual(world.editor.shown, [true], "the cursor stays where it is");
    await world.close();
  });
});

describe("the trace", () => {
  // The lines of the log about messages, at the log level "Trace".
  async function lines(setting) {
    const world = new World("");
    world.editor.channel.logLevel = world.editor.vscode.LogLevel.Trace;
    world.editor.settings["trace.server"] = setting;
    await world.ready();
    world.type();
    await world.close();
    return world.editor.log.filter(([level]) => level === "trace").map(([, text]) => text);
  }

  it("is off when the setting is", async () => {
    for (const setting of ["off", undefined]) assert.deepEqual(await lines(setting), []);
  });

  it("has the names of the messages, and no source", async () => {
    const text = (await lines("messages")).join("\n");
    assert.match(text, /Sending notification 'textDocument\/didOpen'/);
    assert.ok(!text.includes(SECRET));
  });

  it("has everything, sources included, when the setting is `verbose`", async () => {
    assert.ok((await lines("verbose")).join("\n").includes(SECRET));
  });

  // The lines after a change that comes while the server has not answered yet, which the library does not listen to.
  async function changed([level, setting], [nextLevel, nextSetting]) {
    const world = new World("held");
    const { channel, vscode } = world.editor;
    channel.logLevel = vscode.LogLevel[level];
    world.editor.settings["trace.server"] = setting;
    await world.asked();
    const known = world.editor.log.length;
    channel.logLevel = vscode.LogLevel[nextLevel];
    world.editor.change({ "trace.server": nextSetting });
    world.write("held");
    await world.ready();
    world.type();
    await sleep(20); // it is sent a moment later
    world.editor.change({}); // of some other extension
    world.type();
    await world.close();
    const later = world.editor.log.slice(known).filter(([level]) => level === "trace");
    return later.map(([, text]) => text).join("\n");
  }

  it("follows the setting while the server starts", async () => {
    const names = await changed(["Trace", "verbose"], ["Trace", "messages"]);
    assert.match(names, /Sending notification 'textDocument\/didOpen'/);
    assert.doesNotMatch(names, new RegExp(`${SECRET}|Params`));
    const all = await changed(["Trace", "messages"], ["Trace", "verbose"]);
    assert.equal(all.match(/'textDocument\/didChange'\.\nParams/g)?.length, 2);
    assert.equal(await changed(["Trace", "verbose"], ["Trace", "off"]), "");
  });

  it("follows the log level while the server starts", async () => {
    const names = await changed(["Info", "messages"], ["Trace", "messages"]);
    assert.equal(names.match(/'textDocument\/didChange'/g)?.length, 2);
    assert.doesNotMatch(await changed(["Trace", "messages"], ["Info", "messages"]), /'textDocument\/didChange'/);
  });
});

it("starts again when the folders of the window change", async () => {
  const world = new World("");
  await world.ready();
  const { gen, pid } = world.server.state;
  world.editor.fire("workspace.onDidChangeWorkspaceFolders", { added: [], removed: [] });
  assert.equal(await world.ready(), gen + 1);
  assert.notEqual(world.server.state.pid, pid);
  await world.close();
});
