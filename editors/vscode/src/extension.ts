// Connects `typhoon lsp` to VS Code. The client library offers whatever the server says it can do (diagnostics,
// formatting, hover, navigation, outline, rename, completion, and the sources of the standard library under
// `typhoon-std:`), so there is no code for any of these here.
import { spawn, type ChildProcess } from "node:child_process";
import * as vscode from "vscode";
import { CloseAction, ErrorAction, LanguageClient, type LanguageClientOptions } from "vscode-languageclient/node";
import { Lifecycle, Process, until, type Run } from "./lifecycle";

const STOPPED = 'The Typhoon language server has stopped. The command "Typhoon: Restart Language Server" starts it again.';

// Documents of other schemes, such as the `git:` side of a comparison, are not for the server.
const SCHEMES = ["file", "untitled", "typhoon-std"];

let lifecycle: Lifecycle | undefined;

function readSettings(): string {
  const config = vscode.workspace.getConfiguration("typhoon");
  return JSON.stringify([config.get<string>("server.path") || "typhoon", config.get<string[]>("entries") ?? []]);
}

async function report(error: unknown): Promise<void> {
  const why = error instanceof Error ? error.message : String(error);
  const choice = await vscode.window.showErrorMessage(`No Typhoon language server: ${why}`, "Open Settings");
  if (choice) await vscode.commands.executeCommand("workbench.action.openSettings", "typhoon.server.path");
}

// One server process with its client. The client library would restart the server by itself, and its `stop` neither
// waits for the process nor works while the server is starting. So the process is started and ended here.
class Server implements Run {
  readonly ready: Promise<void>;
  isUsable = true;
  private stopping = false;
  private giveUp!: (reason: Error) => void;
  private child: ChildProcess | undefined; // the client gets one process, once
  private process: Process | undefined;
  private readonly watcher = vscode.workspace.createFileSystemWatcher("**/*.ty");
  private readonly client: LanguageClient;

  get pid() {
    return this.child?.pid;
  }

  constructor(settings: string, outputChannel: vscode.LogOutputChannel) {
    const [command, entries] = JSON.parse(settings) as [string, string[]];
    const options: LanguageClientOptions = {
      documentSelector: SCHEMES.map((scheme) => ({ scheme, language: "typhoon" })),
      synchronize: { fileEvents: this.watcher },
      initializationOptions: { entries },
      outputChannel,
      errorHandler: {
        error: () => ({ action: ErrorAction.Continue }),
        closed: () => {
          this.retire();
          return { action: CloseAction.DoNotRestart, message: STOPPED, handled: this.stopping };
        },
      },
    };
    this.client = new LanguageClient("typhoon", "Typhoon", () => this.launch(command), options);
    this.ready = new Promise((resolve, reject) => {
      this.giveUp = reject;
      this.client.start().then(resolve, (error) => this.retire(error));
    });
  }

  // This generation cannot be used any more. One that was ready stays so; `isUsable` tells.
  private retire(why = new Error("the server has stopped")): void {
    this.isUsable = false;
    this.giveUp(why);
  }

  // The client may ask late, when this generation has been given up already.
  private async launch(command: string): Promise<ChildProcess> {
    if (!this.isUsable || this.child) throw new Error("this server was started before");
    const cwd = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
    const child = (this.child = spawn(command, ["lsp"], { cwd, stdio: "pipe" }));
    this.process = new Process(child, (why) => this.retire(why));
    child.stdin?.on("error", () => undefined);
    await new Promise((resolve, reject) => {
      child.once("spawn", resolve);
      child.once("error", reject);
    });
    return child;
  }

  async stop(): Promise<boolean> {
    const start = performance.now();
    this.stopping = true;
    this.retire();
    this.watcher.dispose();
    const goodbye = (async () => this.client.dispose())().catch(() => undefined);
    await until(goodbye, start + 2000);
    this.child?.stdin?.end(); // a server that was never connected ends when it reads the end of its input
    return this.process?.end(start + 2000, start + 4000) ?? true;
  }
}

// What it returns is for the tests in `test/host` only.
export function activate(context: vscode.ExtensionContext) {
  // One for all generations: the messages of a server that crashed are still there after the next start.
  const log = vscode.window.createOutputChannel("Typhoon", { log: true });
  const servers = (lifecycle = new Lifecycle(readSettings, (settings) => new Server(settings, log), report));
  context.subscriptions.push(
    log,
    vscode.commands.registerCommand("typhoon.restartServer", () => servers.restart()),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration("typhoon.server.path") || event.affectsConfiguration("typhoon.entries")) {
        void servers.changed();
      }
    }),
  );
  void servers.restart();
  return {
    ready: (settings?: string) => servers.ready(settings),
    get state() {
      return servers.state;
    },
  };
}

export function deactivate(): Promise<void> | undefined {
  return lifecycle?.close();
}
