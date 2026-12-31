// Runs the compiled extension in Node: stand-ins for the parts of `vscode` and of the client library that it uses.
import Module, { createRequire } from "node:module";
import { fileURLToPath } from "node:url";

const EXTENSION = fileURLToPath(new URL("../out/extension.js", import.meta.url));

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

export function makeEditor(settings) {
  const listeners = new Set();
  const editor = { settings, commands: new Map(), messages: [], executed: [], choice: undefined, watchers: 0 };
  editor.change = (values) => {
    Object.assign(settings, values);
    const affectsConfiguration = (name) => Object.keys(values).some((key) => `typhoon.${key}` === name);
    for (const listener of listeners) listener({ affectsConfiguration });
  };
  editor.vscode = {
    workspace: {
      workspaceFolders: undefined,
      getConfiguration: (section) => ({ get: (key) => (section === "typhoon" ? settings[key] : undefined) }),
      onDidChangeConfiguration: (listener) => {
        listeners.add(listener);
        return { dispose: () => listeners.delete(listener) };
      },
      createFileSystemWatcher: () => {
        editor.watchers++;
        return { dispose: () => editor.watchers-- };
      },
    },
    commands: {
      registerCommand: (name, run) => {
        editor.commands.set(name, run);
        return { dispose: () => editor.commands.delete(name) };
      },
      executeCommand: async (...command) => void editor.executed.push(command),
    },
    window: {
      createOutputChannel: () => ({ dispose: () => undefined }),
      showErrorMessage: async (message) => {
        editor.messages.push(message);
        return editor.choice;
      },
    },
  };
  return editor;
}

// A fresh copy of the extension in this editor, not activated yet.
export function loadExtension({ vscode }) {
  const load = Module._load;
  const client = { LanguageClient, ErrorAction: { Continue: 1, Shutdown: 2 }, CloseAction: { DoNotRestart: 1, Restart: 2 } };
  Module._load = (name, ...rest) => {
    if (name === "vscode") return vscode;
    return name === "vscode-languageclient/node" ? client : load(name, ...rest);
  };
  try {
    const require = createRequire(import.meta.url);
    delete require.cache[EXTENSION];
    return require(EXTENSION);
  } finally {
    Module._load = load;
  }
}
