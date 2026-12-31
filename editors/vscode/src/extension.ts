// Connects `typhoon lsp` to VS Code. The client library offers whatever the server says it can do (diagnostics,
// formatting, hover, navigation, outline, rename, completion, and the sources of the standard library under
// `typhoon-std:`), so there is no code for any of these here.
import { spawn, type ChildProcess } from "node:child_process";
import * as vscode from "vscode";
import { CloseAction, ErrorAction, State, type LanguageClientOptions } from "vscode-languageclient/node";
import { Client } from "./client";
import { Lifecycle, Process, until, type Run } from "./lifecycle";

const STOPPED = 'The Typhoon language server has stopped. The command "Typhoon: Restart Language Server" starts it again.';

// Documents of other schemes, such as the `git:` side of a comparison, are not for the server.
const SCHEMES = ["file", "untitled", "typhoon-std"];

let lifecycle: Lifecycle | undefined;

function readSettings(): string {
  const config = vscode.workspace.getConfiguration("typhoon");
  return JSON.stringify([config.get<string>("server.path") || "typhoon", config.get<string[]>("entries") ?? []]);
}

// There is one message for each generation at most: this one when it does not start, or the next one when it ends by
// itself later. A server that the extension stops is not worth any.
async function report(error: unknown): Promise<void> {
  const why = error instanceof Error ? error.message : String(error);
  const choice = await vscode.window.showErrorMessage(`No Typhoon language server: ${why}`, "Open Settings");
  if (choice) await vscode.commands.executeCommand("workbench.action.openSettings", "typhoon.server.path");
}

async function reportEnd(log: vscode.LogOutputChannel): Promise<void> {
  if (await vscode.window.showErrorMessage(STOPPED, "Go to Output")) log.show(true);
}

// One server process with its client. The client library would restart the server by itself, and its `stop` neither
// waits for the process nor works while the server is starting. So the process is started and ended here.
class Server implements Run {
  readonly ready: Promise<void>;
  isUsable = true;
  private isUp = false; // it has been ready once
  private stopping = false;
  private isCut = false; // nothing is sent to it or heard from it any more
  private giveUp!: (reason: Error) => void;
  private started!: Promise<void>; // the client is done with starting, one way or the other
  private child: ChildProcess | undefined; // the client gets one process, once
  private process: Process | undefined;
  private readonly watcher = vscode.workspace.createFileSystemWatcher("**/*.ty");
  private readonly client: Client;

  get pid() {
    return this.child?.pid;
  }

  constructor(settings: string, private readonly log: vscode.LogOutputChannel) {
    const [command, entries] = JSON.parse(settings) as [string, string[]];
    const options: LanguageClientOptions = {
      documentSelector: SCHEMES.map((scheme) => ({ scheme, language: "typhoon" })),
      synchronize: { fileEvents: this.watcher },
      initializationOptions: { entries },
      outputChannel: log,
      initializationFailedHandler: () => false, // the library would show its own message, and offer to try again
      // What the client has received may still be waiting for its turn when the connection is cut.
      connectionOptions: {
        messageStrategy: { handleMessage: (message, next) => (this.isCut ? undefined : next(message)) },
      },
      errorHandler: {
        // A pipe that failed once does not recover, and what comes after a broken message cannot be told apart.
        error: (error) => {
          this.cut(error);
          return { action: ErrorAction.Shutdown };
        },
        closed: () => {
          this.retire();
          return { action: CloseAction.DoNotRestart };
        },
      },
    };
    try {
      this.client = Client.create("typhoon", "Typhoon", () => this.launch(command), options);
    } catch (error) {
      this.watcher.dispose();
      throw error;
    }
    this.client.isAtWork = () => this.isUp && this.isUsable;
    this.ready = new Promise((resolve, reject) => {
      this.giveUp = reject;
      const done = () => {
        this.isUp = this.isUsable;
        this.client.catchUpWithTrace().catch(() => undefined);
        resolve();
      };
      this.started = this.client.start().then(done, (error) => this.retire(error));
    });
  }

  // This generation cannot be used any more. One that was ready stays so; `isUsable` tells.
  private retire(why = new Error("the server has stopped")): void {
    if (!this.isUsable) return;
    this.isUsable = false;
    this.giveUp(why);
    if (this.isUp && !this.stopping) reportEnd(this.log).catch(() => undefined);
  }

  // The process has ended, cannot be understood any more, or has been told to go. The client may not know, or be unable
  // to stop as it is still starting: with a late answer it would go on, and hand over the open documents. Without the
  // connection whatever it does fails, and it takes back what it has registered.
  private cut(why?: Error): void {
    this.retire(why);
    this.isCut = true;
    this.child?.stdout?.destroy(); // first: once the server sees the end of its input, it cannot answer any more
    this.child?.stdin?.destroy(); // the server ends when it reads the end of its input
  }

  // The client may ask late, when this generation has been given up already.
  private async launch(command: string): Promise<ChildProcess> {
    if (!this.isUsable || this.child) throw new Error("this server was started before");
    const cwd = vscode.workspace.workspaceFolders?.[0]?.uri.fsPath;
    const child = (this.child = spawn(command, ["lsp"], { cwd, stdio: "pipe" }));
    this.process = new Process(child, (why) => this.cut(why));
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
    // The client has its answer, but is still registering what the server can do. Stopped now, it would go on with that
    // and never take it back.
    if (this.client.state === State.Running) await until(this.started, start + 2000);
    const goodbye = (async () => this.client.dispose())().catch(() => undefined);
    await until(goodbye, start + 2000);
    this.cut();
    const isGone = (await this.process?.end(start + 2000, start + 4000)) ?? true;
    if (isGone) this.client.release();
    return isGone;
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
    // The server is told about the folders once, when it starts. A change of the first one starts the extension again.
    vscode.workspace.onDidChangeWorkspaceFolders(() => void servers.restart()),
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
