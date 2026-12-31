// Runs the compiled extension in Node, in the editor of test/editor.mjs, with the client library or a stand-in for it.
import fs from "node:fs";
import Module, { createRequire } from "node:module";
import path from "node:path";
import { fileURLToPath } from "node:url";

const OUT = fileURLToPath(new URL("../out/", import.meta.url));

// Like the client of `vscode-languageclient` 12.0.0 in what matters here: it asks for the process once, in `start`;
// it cannot be stopped before the server has answered; and when the connection breaks it asks `errorHandler`. Instead
// of the protocol, the server says `ready` or `no`.
export class LanguageClient {
  static all = [];
  static hold = undefined; // what the next client waits for before it asks for its process
  state = "initial";
  constructor(id, name, serverOptions, options) {
    Object.assign(this, { id, name, serverOptions, options });
    LanguageClient.all.push(this);
  }

  async start() {
    this.state = "starting";
    try {
      await this.connect();
      this.state = "running";
    } catch (error) {
      this.state = "failed";
      throw error;
    }
  }

  async connect() {
    const { hold } = LanguageClient;
    LanguageClient.hold = undefined;
    await hold;
    this.child = await this.serverOptions();
    this.child.stdout.once("close", () => this.closed());
    const answer = await new Promise((resolve, reject) => {
      this.child.stdout.once("data", (data) => resolve(String(data).trim()));
      this.child.stdout.once("close", () => reject(new Error("the connection got closed")));
    });
    if (answer !== "ready") throw new Error(`the server said ${answer}`);
  }

  closed() {
    if (this.state === "stopped") return;
    if (this.state !== "stopping") this.close = this.options.errorHandler.closed();
    this.state = "stopped";
  }

  async dispose() {
    if (this.state === "stopped") return;
    if (this.state !== "running") throw new Error(`the client is ${this.state} and cannot be stopped`);
    this.state = "stopping";
    await new Promise((resolve) => setTimeout(resolve, 20)); // it does not say goodbye at once
    this.child.stdin.end("shutdown\n");
  }
}

// A shell script that becomes the program with these arguments.
export function writeScript(file, ...words) {
  const quoted = words.map((word) => `'${word.replaceAll("'", `'\\''`)}'`);
  fs.writeFileSync(file, `#!/bin/sh\nexec ${quoted.join(" ")}\n`, { mode: 0o755 });
  return file;
}

const standIn = {
  LanguageClient,
  State: { Running: "running" },
  ErrorAction: { Continue: 1, Shutdown: 2 },
  CloseAction: { DoNotRestart: 1, Restart: 2 },
};
const require = createRequire(import.meta.url);

// A fresh copy of the extension in this editor, not activated yet, and the client library that it uses: `library`, or
// a fresh copy of the real one.
export function loadExtension({ vscode }, library) {
  const load = Module._load;
  Module._load = (name, ...rest) => {
    if (name === "vscode") return vscode;
    return library && name === "vscode-languageclient/node" ? library : load(name, ...rest);
  };
  try {
    for (const file of Object.keys(require.cache)) {
      if (file.startsWith(OUT) || file.includes("/node_modules/vscode-languageclient/")) delete require.cache[file];
    }
    return [require(path.join(OUT, "extension.js")), library ?? require("vscode-languageclient/node")];
  } finally {
    Module._load = load;
  }
}

export const loadWithStandIn = (editor) => loadExtension(editor, standIn)[0];
