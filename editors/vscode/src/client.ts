// The client of `vscode-languageclient` 12.0.0, apart from three things that the extension does itself: it takes back
// the listeners that the library forgets, it tells the user about the start and the end of the server, and its trace
// is off when the setting says so.
import * as vscode from "vscode";
import { LanguageClient, Trace, type LanguageClientOptions, type ServerOptions } from "vscode-languageclient/node";

// The constructor listens to these because of notebooks, and drops the subscriptions: VS Code would keep every client
// that there ever was.
const FORGOTTEN = ["onDidOpenTextDocument", "onDidChangeTextDocument", "onDidCloseTextDocument"];

type Subscribe = (...args: unknown[]) => vscode.Disposable;

// What `make` returns, and its subscriptions to these events. VS Code gives each extension a `workspace` of its own,
// and nothing else of this one runs while `make` does, as it does not wait for anything. Should a later VS Code not
// let the events be replaced, `Reflect.set` does nothing, and only the taking back is lost.
function withSubscriptions<T>(make: () => T): [T, vscode.Disposable[]] {
  const workspace = vscode.workspace as unknown as Record<string, Subscribe>;
  const made: vscode.Disposable[] = [];
  const events = FORGOTTEN.map((name) => [name, workspace[name]] as const);
  for (const [name, subscribe] of events) {
    const noting: Subscribe = (...args) => {
      const subscription = subscribe(...args);
      made.push(subscription);
      return subscription;
    };
    Reflect.set(workspace, name, noting);
  }
  try {
    return [make(), made];
  } catch (error) {
    for (const subscription of made) subscription.dispose();
    throw error;
  } finally {
    for (const [name, subscribe] of events) Reflect.set(workspace, name, subscribe);
  }
}

// What the user wants to have logged of the messages to and from the server.
const traceSetting = () => vscode.workspace.getConfiguration("typhoon").get<string>("trace.server");

export class Client extends LanguageClient {
  // Set by the extension: whether the server works, as far as the user knows. What fails before or after that is not
  // for the library to tell.
  isAtWork = () => false;
  private readonly owned = new Set<vscode.Disposable>();

  static create(id: string, name: string, server: ServerOptions, options: LanguageClientOptions): Client {
    const [client, subscriptions] = withSubscriptions(() => new Client(id, name, server, options));
    for (const subscription of subscriptions) client.owned.add(subscription);
    return client;
  }

  // The library makes this when a document is opened. It listens to the editors and tabs, can be disposed of although
  // its type does not say so, and never is.
  override get visibleDocuments() {
    const documents = super.visibleDocuments;
    this.owned.add(documents as unknown as vscode.Disposable);
    return documents;
  }

  // Ends the listeners that `dispose` leaves behind. For the time after it: a client that is stopped makes no more.
  release(): void {
    for (const subscription of this.owned) subscription.dispose();
  }

  // "force" is how the library tells about a server that does not start, or whose connection has an error or ends. The
  // extension tells about all of these, once. The other messages are about one request, and of no use when the server
  // is gone. The log gets everything.
  override error(message: string, data?: unknown, showNotification: boolean | "force" = true): void {
    super.error(message, data, showNotification === true && this.isAtWork());
  }

  // With the log level "Trace" the library writes down the messages even when the setting is "off". And it may still
  // have the last setting in mind, so `data`, which has the text of files in it, comes with "verbose" only.
  override trace(message: string, data?: unknown): void {
    const setting = traceSetting();
    if (setting === "verbose") super.trace(message, data);
    else if (setting === "messages") super.trace(message);
  }

  // The library reads the setting and the log level before the server has answered, and listens to changes only after
  // that. What has changed in between is made up for here. It goes by the log level that it has kept when a setting
  // changes later.
  async catchUpWithTrace(): Promise<void> {
    const { logLevel } = this.outputChannel;
    Reflect.set(this, "_traceLogLevel", logLevel);
    await this.setTrace(logLevel === vscode.LogLevel.Trace ? Trace.fromString(traceSetting() ?? "off") : Trace.Off);
  }
}
