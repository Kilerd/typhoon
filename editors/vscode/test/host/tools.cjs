// What the suites in this directory share. They run in the extension host of VS Code.
const assert = require("node:assert/strict");
const fs = require("node:fs");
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

// How often the real server was asked for `method`.
const requests = (method) => lines("log").filter((line) => line.startsWith(`typhoon lsp: request ${method},`)).length;

// The extension, and the settings that were written last. `ready` is the barrier: every change and command has come
// back, and the generation for exactly these settings can be used. A notification that is late after that finds
// nothing new, so the number of the generation stays.
class Extension {
  static async activate(document) {
    const extension = vscode.extensions.getExtension("kilerd.typhoon");
    assert.ok(extension, "the extension is installed");
    await vscode.window.showTextDocument(document);
    await eventually("the extension to be activated by the document", () => extension.isActive);
    const config = vscode.workspace.getConfiguration("typhoon");
    return new Extension(extension.exports, [config.get("server.path"), config.get("entries")]);
  }
  constructor(api, settings) {
    this.api = api;
    this.settings = settings;
  }
  get state() {
    return this.api.state;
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
  fs.appendFileSync(file("result"), "done\n");
}

function position(document, needle, skip = 0) {
  const offset = document.getText().indexOf(needle);
  assert.notEqual(offset, -1, `${needle} is in ${document.uri}`);
  return document.positionAt(offset + skip);
}

module.exports = { Extension, directory, eventually, file, lines, position, read, requests, run, sleep, within };
