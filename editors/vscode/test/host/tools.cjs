// What the suites in this directory share. They run in the extension host of VS Code.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const { createRequire } = require("node:module");
const path = require("node:path");
const vscode = require("vscode");

const directory = process.env.HOST_DIR;
const LIMIT = 10_000;

const file = (name) => path.join(directory, name);
const read = (name) => (fs.existsSync(file(name)) ? fs.readFileSync(file(name), "utf8") : "");
const lines = (name) => read(name).split("\n").slice(0, -1);

const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

async function eventually(what, check, limit = LIMIT) {
  for (const start = performance.now(); performance.now() - start < limit; await sleep(20)) {
    const value = await check();
    if (value) return value;
  }
  assert.fail(`waited too long for ${what}`);
}

async function within(what, promise, limit = LIMIT) {
  let timer;
  const late = new Promise((_, reject) => {
    timer = setTimeout(() => reject(new Error(`waited too long for ${what}`)), limit);
  });
  return Promise.race([promise, late]).finally(() => clearTimeout(timer));
}

// What the extension has registered and not disposed of, by name, and the messages that it has shown, with their
// buttons. VS Code makes a `vscode` for each extension, which the module loader gives to whoever loads it from there.
class Books {
  live = new Map();
  messages = [];
  constructor(home) {
    const own = createRequire(path.join(home, "out", "extension.js"))("vscode");
    assert.notEqual(own, vscode, "this is the one of the extension");
    // The extension replaces these for a moment, which does nothing in a VS Code that has made them read-only.
    for (const name of ["onDidOpenTextDocument", "onDidChangeTextDocument", "onDidCloseTextDocument"]) {
      assert.ok(Object.getOwnPropertyDescriptor(own.workspace, name)?.writable, `workspace.${name} can be replaced`);
    }
    for (const part of ["workspace", "window", "languages", "commands"]) this.watch(part, own[part]);
    // Its methods cannot be replaced, so the whole of it is.
    const tabGroups = Object.create(own.window.tabGroups);
    this.watch("tabGroups", tabGroups, own.window.tabGroups);
    Object.defineProperty(own.window, "tabGroups", { configurable: true, get: () => tabGroups });
  }
  watch(part, target, from = target) {
    for (const name of Object.keys(from)) {
      let value;
      if (/^(on|register|create)[A-Z]/.test(name)) value = this.counted(`${part}.${name}`, from[name]);
      else if (/^show\w+Message$/.test(name)) value = this.noted(from[name]);
      // What was read-only stays so, for the extension to see.
      const { writable = false } = Object.getOwnPropertyDescriptor(target, name) ?? {};
      if (value) Object.defineProperty(target, name, { configurable: true, enumerable: true, writable, value });
    }
  }
  counted(name, make) {
    return (...args) => {
      const made = make(...args);
      const { dispose } = made;
      let isOver = false;
      this.live.set(name, (this.live.get(name) ?? 0) + 1);
      const end = () => {
        if (!isOver) this.live.set(name, this.live.get(name) - 1);
        isOver = true;
        return dispose.call(made);
      };
      return Object.defineProperty(made, "dispose", { value: end });
    };
  }
  noted(show) {
    return (...args) => {
      this.messages.push(args);
      return show(...args);
    };
  }
  get text() {
    return [...this.live].filter(([, count]) => count !== 0).map(([name, count]) => `${name} ${count}`).toSorted();
  }
}

// The extension, and the settings that were written last. `ready` is the barrier: every change and command has come
// back, and the generation for exactly these settings can be used. A notification that is late after that finds
// nothing new, so the number of the generation stays.
class Extension {
  static async activate(document) {
    const extension = vscode.extensions.getExtension("kilerd.typhoon");
    assert.ok(extension, "the extension is installed");
    const books = new Books(extension.extensionPath);
    await vscode.window.showTextDocument(document);
    await eventually("the extension to be activated by the document", () => extension.isActive);
    const config = vscode.workspace.getConfiguration("typhoon");
    return new Extension(extension.exports, [config.get("server.path"), config.get("entries")], books);
  }
  constructor(api, settings, books) {
    this.api = api;
    this.settings = settings;
    this.books = books;
  }
  get state() {
    return this.api.state;
  }
  // The log of the real server that runs now.
  get log() {
    return lines(`log-${this.state.pid}`);
  }
  // How often it was asked for `method`.
  requests(method) {
    return this.log.filter((line) => line.startsWith(`typhoon lsp: request ${method},`)).length;
  }
  // The entries that it has checked. The question comes back when every check that was to be done is done, and the
  // server writes the log before it answers.
  async entries(document) {
    const { gen } = this.state;
    const before = this.requests("textDocument/references");
    const question = [document.uri, position(document, "fn main", 3)];
    await vscode.commands.executeCommand("vscode.executeReferenceProvider", ...question);
    const found = this.log.map((line) => / checked Entry:(.*?) from /.exec(line)?.[1]).filter(Boolean);
    assert.equal(this.requests("textDocument/references"), before + 1, "it was this server that was asked");
    assert.equal(this.state.gen, gen);
    return [...new Set(found)].toSorted();
  }
  // Starts with the setting; what it returns is done when it has been written.
  set(name, value) {
    this.settings[name === "server.path" ? 0 : 1] = value;
    return vscode.workspace.getConfiguration("typhoon").update(name, value, vscode.ConfigurationTarget.Global);
  }
  restart() {
    return vscode.commands.executeCommand("typhoon.restartServer");
  }
  ready(limit = LIMIT) {
    return within("the server", this.api.ready(JSON.stringify(this.settings)), limit);
  }
  // The texts of the messages since the last call.
  messages() {
    return this.books.messages.splice(0).map(([text]) => text);
  }
}

// Runs `steps` in their order, each with `world`. The first one that fails is the last one.
async function run(steps, world) {
  for (const [name, step] of Object.entries(steps)) {
    const start = performance.now();
    try {
      await step(world);
    } catch (error) {
      fs.appendFileSync(file("result"), `FAILED ${name}\n${error?.stack ?? error}\n`);
      throw error;
    }
    fs.appendFileSync(file("result"), `ok ${name} (${Math.round(performance.now() - start)} ms)\n`);
  }
  fs.appendFileSync(file("result"), `done ${process.pid}\n`);
}

function position(document, needle, skip = 0) {
  const offset = document.getText().indexOf(needle);
  assert.notEqual(offset, -1, `${needle} is in ${document.uri}`);
  return document.positionAt(offset + skip);
}

module.exports = { Extension, directory, eventually, file, lines, position, read, run, sleep, within };
