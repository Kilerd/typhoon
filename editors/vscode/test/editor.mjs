// A stand-in for `vscode`, for the extension and for the client library. It keeps the books: whatever listens, is
// registered or is created stays in `live` until it is disposed of, and every message to the user is noted.
export class Uri {
  constructor(scheme, path) {
    Object.assign(this, { scheme, path, fsPath: path, authority: "", query: "", fragment: "" });
  }
  static file = (path) => new Uri("file", path);
  static parse = (text) => new Uri(...(/^(\w[\w+.-]*):(?:\/\/)?(.*)$/.exec(text) ?? ["", "file", text]).slice(1));
  toString() {
    return `${this.scheme}://${this.path}`;
  }
}

class EventEmitter {
  listeners = new Set();
  event = (listener, that, list) => {
    // Nobody waits for a listener, and nobody but the log of VS Code hears of its failure.
    const call = (value) => void Promise.resolve(listener.call(that, value)).catch(() => undefined);
    this.listeners.add(call);
    const subscription = { dispose: () => this.listeners.delete(call) };
    list?.push(subscription);
    return subscription;
  };
  fire(value) {
    for (const listener of [...this.listeners]) listener(value);
  }
  dispose() {
    this.listeners.clear();
  }
}

class CancellationTokenSource {
  token = { isCancellationRequested: false, onCancellationRequested: () => ({ dispose: () => undefined }) };
  cancel = () => (this.token.isCancellationRequested = true);
  dispose = () => undefined;
}

class Disposable {
  constructor(run) {
    this.dispose = run;
  }
  static from = (...items) => new Disposable(() => items.forEach((item) => item.dispose()));
}

const KNOWN = {
  __esModule: true, // so that `import * as vscode` does not make a copy
  version: "1.91.0",
  env: { appName: "a stand-in", language: "en" },
  LogLevel: { Off: 0, Trace: 1, Debug: 2, Info: 3, Warning: 4, Error: 5 },
  Uri, EventEmitter, CancellationTokenSource, Disposable,
  CancellationError: class extends Error {},
};

export class Editor {
  live = new Map();
  events = new Map();
  commands = new Map();
  executed = [];
  messages = []; // the text of each, with its buttons
  choice = undefined; // the button that the user takes
  log = []; // the lines of the output channel, as [level, text]
  shown = []; // how the output channel was brought up, each time
  made = new Map(); // what each call of a `register…` or `create…` was given, by its name
  version = KNOWN.version;
  broken = undefined; // the event that nobody can listen to

  constructor(settings, documents = []) {
    this.settings = settings;
    this.documents = documents;
    this.channel = this.space("log", { ...this.makeChannel(), logLevel: KNOWN.LogLevel.Info });
    const names = new Map(Object.entries({ ...KNOWN, ...this.spaces() }));
    // Whatever else the library asks for is a class: it derives some of its own from these.
    const get = (target, name) => {
      if (name === "version") return this.version;
      if (!names.has(name) && typeof name === "string") names.set(name, class {});
      return names.get(name);
    };
    this.vscode = new Proxy({}, { get });
  }

  // Counts one thing until it is disposed of.
  note(name, end = () => undefined) {
    this.live.set(name, (this.live.get(name) ?? 0) + 1);
    let isOver = false;
    return () => {
      if (isOver) return;
      isOver = true;
      this.live.set(name, this.live.get(name) - 1);
      if (this.live.get(name) === 0) this.live.delete(name);
      end();
    };
  }

  event(name) {
    const emitter = new EventEmitter();
    this.events.set(name, emitter);
    return (...args) => {
      if (this.broken === name) throw new Error(`nobody can listen to ${name}`);
      const subscription = emitter.event(...args);
      subscription.dispose = this.note(name, subscription.dispose);
      return subscription;
    };
  }

  // A part of the interface: `own`, every event `on…`, and every `register…` and `create…`.
  space(prefix, own) {
    const make = (name) => {
      if (/^on[A-Z]/.test(name)) return this.event(`${prefix}.${name}`);
      if (!/^(register|create)[A-Z]/.test(name)) return undefined;
      return (...args) => {
        this.calls(`${prefix}.${name}`).push(args);
        return { set: () => undefined, dispose: this.note(`${prefix}.${name}`) };
      };
    };
    const get = (target, name) => {
      if (!(name in target) && typeof name === "string") target[name] = make(name);
      return target[name];
    };
    return new Proxy(own, { get });
  }

  calls(name) {
    if (!this.made.has(name)) this.made.set(name, []);
    return this.made.get(name);
  }

  makeChannel() {
    const write = (level) => (...text) => void this.log.push([level, text.join(" ")]);
    const levels = ["trace", "debug", "info", "warn", "error", "append", "appendLine"];
    const writers = Object.fromEntries(levels.map((level) => [level, write(level)]));
    return { ...writers, show: (keepsFocus) => this.shown.push(keepsFocus) };
  }

  spaces() {
    const { settings, documents } = this;
    const show = async (message, ...buttons) => {
      this.messages.push([message, ...buttons]);
      return this.choice;
    };
    const watcher = () => this.space("watcher", { dispose: this.note("workspace.createFileSystemWatcher") });
    return {
      workspace: this.space("workspace", {
        workspaceFolders: undefined,
        textDocuments: documents,
        notebookDocuments: [],
        getConfiguration: (section) => ({ get: (key, other) => (section === "typhoon" ? settings[key] : undefined) ?? other }),
        createFileSystemWatcher: watcher,
      }),
      window: this.space("window", {
        visibleTextEditors: [],
        tabGroups: this.space("tabGroups", { all: [] }),
        createOutputChannel: () => Object.assign(this.channel, { dispose: this.note("window.createOutputChannel") }),
        showErrorMessage: show,
        showWarningMessage: show,
        showInformationMessage: show,
      }),
      languages: this.space("languages", { match: (selector, document) => (document.languageId === "typhoon" ? 10 : 0) }),
      commands: this.space("commands", {
        registerCommand: (name, run) => {
          this.commands.set(name, run);
          return { dispose: this.note("commands.registerCommand", () => this.commands.delete(name)) };
        },
        executeCommand: async (...command) => void this.executed.push(command),
      }),
    };
  }

  // Changes settings, and says so.
  change(values) {
    Object.assign(this.settings, values);
    const affectsConfiguration = (name) => Object.keys(values).some((key) => `typhoon.${key}` === name);
    this.fire("workspace.onDidChangeConfiguration", { affectsConfiguration });
  }

  fire(name, value) {
    this.events.get(name).fire(value);
  }

  // What is live, as one text that can be compared.
  books() {
    return [...this.live].map(([name, count]) => `${name} ${count}`).toSorted();
  }
}
