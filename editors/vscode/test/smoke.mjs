// The language server without an editor: TYPHOON=/path/to/typhoon node test/smoke.mjs
//
// The capabilities of the client are written down here, so this says nothing about the extension; test/host does.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import { createRequire } from "node:module";
import os from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const require = createRequire(import.meta.url);
const { createProtocolConnection, StreamMessageReader, StreamMessageWriter } = require("vscode-languageserver-protocol/node");

const { TYPHOON } = process.env;
assert.ok(TYPHOON && path.isAbsolute(TYPHOON), "TYPHOON has to be the absolute path of the compiler");
const JSON_SOURCE = fileURLToPath(new URL("../../../crates/std-sources/std/json.ty", import.meta.url));

const GEO = `# A place on the map.
pub struct Quagga {
    east: int
    north: int
}

impl Quagga {
    pub fn distance(self) -> int {
        self.east * self.east + self.north * self.north
    }
}

pub fn okapi_area(place: Quagga) -> int {
    place.east * place.north
}
`;

const MAIN = `import geo;
import geo.Quagga;
import std.json;

fn main() {
    let place = Quagga(east=3, north=4);
    let writer = json.JsonWriter.new();
    writer.str("a hartebeest");
    print(geo.okapi_area(place), place.distance(), writer.to_str());
}
`;

// Words of the documents, which must not be in the log.
const SECRETS = ["Quagga", "okapi", "hartebeest", "distance", "east"];

const CAPABILITIES = {
  workspace: {
    workspaceEdit: { documentChanges: true },
    textDocumentContent: { dynamicRegistration: true },
    didChangeWatchedFiles: { dynamicRegistration: true },
  },
  textDocument: {
    publishDiagnostics: { relatedInformation: true, versionSupport: true },
    documentSymbol: { hierarchicalDocumentSymbolSupport: true },
    rename: { prepareSupport: true },
    completion: { completionItem: { insertReplaceSupport: false } },
  },
};

const root = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "typhoon-smoke-")));
const uriOf = (name) => pathToFileURL(path.join(root, name)).href;

// The client, and what the server has published for each document.
class Client {
  published = new Map();
  versions = new Map();
  count = 0;
  log = "";

  constructor() {
    fs.writeFileSync(path.join(root, "geo.ty"), GEO);
    fs.writeFileSync(path.join(root, "main.ty"), MAIN);
    this.child = spawn(TYPHOON, ["lsp"], { cwd: root, env: { ...process.env, TYPHOON_LSP_LOG: "debug" } });
    this.child.stderr.on("data", (data) => (this.log += data));
    // `close` and not `exit`: only then has the last of its log been read.
    this.end = new Promise((resolve) => this.child.once("close", (code, signal) => resolve(code ?? signal)));
    const { stdout, stdin } = this.child;
    this.connection = createProtocolConnection(new StreamMessageReader(stdout), new StreamMessageWriter(stdin));
    this.connection.onNotification("textDocument/publishDiagnostics", (params) => {
      this.count++;
      this.published.set(params.uri, params);
      this.wake?.();
    });
    this.connection.listen();
  }

  ask(method, ...params) {
    return this.connection.sendRequest(method, ...params);
  }

  async write(name, text) {
    const uri = uriOf(name);
    const version = (this.versions.get(uri) ?? 0) + 1;
    this.versions.set(uri, version);
    const [method, params] = version === 1
      ? ["textDocument/didOpen", { textDocument: { uri, languageId: "typhoon", version, text } }]
      : ["textDocument/didChange", { textDocument: { uri, version }, contentChanges: [{ text }] }];
    await this.connection.sendNotification(method, params);
  }

  // The messages about the text that the document has now, once `check` accepts them.
  async diagnostics(name, check) {
    const uri = uriOf(name);
    for (;;) {
      const last = this.published.get(uri);
      if (last?.version === this.versions.get(uri) && check(last.diagnostics)) return last.diagnostics;
      await new Promise((resolve) => (this.wake = resolve));
    }
  }

  // Every check that was to be done is done, and has been published.
  async quiet() {
    await this.ask("textDocument/references", at("main.ty", MAIN, "fn main", 0, { context: { includeDeclaration: true } }));
  }
}

// The parameters for a question about `needle` in `text`, `skip` characters into it.
function at(name, text, needle, skip = 0, more = {}) {
  const offset = text.indexOf(needle) + skip;
  assert.ok(offset >= skip, `${needle} is in ${name}`);
  const before = text.slice(0, offset).split("\n");
  return { textDocument: { uri: uriOf(name) }, position: { line: before.length - 1, character: before.at(-1).length }, ...more };
}

const isEmpty = (diagnostics) => diagnostics.length === 0;
const textAt = (text, { start, end }) => {
  const lines = text.split("\n");
  assert.equal(start.line, end.line);
  return lines[start.line].slice(start.character, end.character);
};

function applyEdits(text, edits) {
  const starts = [0];
  for (const line of text.split("\n")) starts.push(starts.at(-1) + line.length + 1);
  const offset = ({ line, character }) => starts[line] + character;
  const last = edits.toSorted((a, b) => offset(b.range.start) - offset(a.range.start));
  return last.reduce((all, { range, newText }) => all.slice(0, offset(range.start)) + newText + all.slice(offset(range.end)), text);
}

async function checkCapabilities(client) {
  const { capabilities, serverInfo } = await client.ask("initialize", {
    processId: process.pid,
    rootUri: pathToFileURL(root).href,
    workspaceFolders: [{ uri: pathToFileURL(root).href, name: "smoke" }],
    capabilities: CAPABILITIES,
    initializationOptions: { entries: ["main.ty"] },
  });
  await client.connection.sendNotification("initialized", {});
  assert.equal(serverInfo.name, "typhoon");
  assert.equal(capabilities.documentSymbolProvider, true);
  assert.equal(capabilities.referencesProvider, true);
  assert.deepEqual(capabilities.renameProvider, { prepareProvider: true });
  assert.deepEqual(capabilities.completionProvider.triggerCharacters, ["."]);
  assert.deepEqual(capabilities.workspace.textDocumentContent.schemes, ["typhoon-std"]);
  for (const name of ["hoverProvider", "definitionProvider", "documentFormattingProvider"]) assert.equal(capabilities[name], true, name);
}

async function checkDiagnostics(client) {
  await client.write("main.ty", MAIN.replace("north=4", 'north="4"'));
  const [first] = await client.diagnostics("main.ty", (diagnostics) => diagnostics.length > 0);
  assert.equal(first.severity, 1);
  assert.equal(first.source, "typhoon");
  assert.equal(first.range.start.line, 5);
  await client.write("main.ty", MAIN);
  await client.diagnostics("main.ty", isEmpty);
}

async function checkOutline(client) {
  const ask = () => client.ask("textDocument/documentSymbol", { textDocument: { uri: uriOf("geo.ty") } });
  await assert.rejects(ask(), "a document that is not open has no outline");
  await client.write("geo.ty", GEO);
  const outline = await ask();
  const names = (symbols) => (symbols ?? []).map(({ name }) => name);
  assert.deepEqual(names(outline), ["Quagga", "impl Quagga", "okapi_area"]);
  assert.deepEqual(outline.map(({ children }) => names(children)), [["east", "north"], ["distance"], []]);
  const isBefore = (p, q) => p.line < q.line || (p.line === q.line && p.character <= q.character);
  const isInside = (a, b) => isBefore(b.start, a.start) && isBefore(a.start, a.end) && isBefore(a.end, b.end);
  const visit = (symbol, around) => {
    assert.ok(isInside(symbol.selectionRange, symbol.range), symbol.name);
    assert.ok(!around || isInside(symbol.range, around), symbol.name);
    for (const child of symbol.children ?? []) visit(child, symbol.range);
  };
  for (const symbol of outline) visit(symbol);
}

async function checkStandardLibrary(client) {
  const place = await client.ask("textDocument/definition", at("main.ty", MAIN, "JsonWriter.new", 2));
  assert.equal(place.uri, "typhoon-std:///std/json.ty");
  const { text } = await client.ask("workspace/textDocumentContent", { uri: place.uri });
  assert.equal(text, fs.readFileSync(JSON_SOURCE, "utf8"));
  assert.equal(textAt(text, place.range), "JsonWriter");
}

async function checkReferences(client) {
  const context = { includeDeclaration: true };
  const places = await client.ask("textDocument/references", at("geo.ty", GEO, "okapi_area", 3, { context }));
  assert.deepEqual(places.map(({ uri }) => uri), [uriOf("geo.ty"), uriOf("main.ty")]);
  const texts = { [uriOf("geo.ty")]: GEO, [uriOf("main.ty")]: MAIN };
  for (const { uri, range } of places) assert.equal(textAt(texts[uri], range), "okapi_area");
}

async function checkRename(client) {
  const place = at("main.ty", MAIN, "okapi_area", 3);
  const range = await client.ask("textDocument/prepareRename", place);
  assert.equal(textAt(MAIN, range.range ?? range), "okapi_area");
  const { documentChanges } = await client.ask("textDocument/rename", { ...place, newName: "quokka_area" });
  const texts = { [uriOf("geo.ty")]: GEO, [uriOf("main.ty")]: MAIN };
  assert.deepEqual(documentChanges.map(({ textDocument }) => textDocument.uri).toSorted(), Object.keys(texts).toSorted());
  for (const { textDocument, edits } of documentChanges) {
    assert.equal(textDocument.version, client.versions.get(textDocument.uri));
    texts[textDocument.uri] = applyEdits(texts[textDocument.uri], edits);
    assert.ok(!texts[textDocument.uri].includes("okapi_area") && texts[textDocument.uri].includes("quokka_area"));
  }
  await client.write("geo.ty", texts[uriOf("geo.ty")]);
  await client.write("main.ty", texts[uriOf("main.ty")]);
  await client.quiet();
  await client.diagnostics("main.ty", isEmpty);
  await client.diagnostics("geo.ty", isEmpty);
  const refused = client.ask("textDocument/rename", { ...at("main.ty", MAIN, "print(", 2), newName: "show" });
  await assert.rejects(refused, { code: -32803 });
}

async function checkCompletion(client) {
  await client.write("geo.ty", GEO);
  const text = MAIN.replace(/}\n$/, "    place.\n}\n");
  await client.write("main.ty", text);
  await client.diagnostics("main.ty", (diagnostics) => diagnostics.length > 0);
  await client.quiet();
  const { count } = client;
  const answer = await client.ask("textDocument/completion", at("main.ty", text, "place.\n", "place.".length));
  const names = (answer.items ?? answer).map(({ label }) => label);
  assert.deepEqual(names.toSorted(), ["distance", "east", "north"]);
  await client.quiet();
  assert.equal(client.count, count, "a completion publishes nothing");
  await client.write("main.ty", MAIN);
  await client.diagnostics("main.ty", isEmpty);
}

async function checkEnd(client) {
  assert.equal(await client.ask("shutdown"), null);
  await client.connection.sendNotification("exit");
  assert.equal(await client.end, 0);
  assert.match(client.log, /request textDocument\/rename/, "the log has everything");
  for (const word of SECRETS) assert.ok(!client.log.includes(word), `${word} is in the log`);
}

const STEPS = [checkCapabilities, checkDiagnostics, checkOutline, checkStandardLibrary, checkReferences, checkRename, checkCompletion, checkEnd];
const client = new Client();
let step = "";
const timer = setTimeout(() => {
  client.child.kill("SIGKILL");
  console.error(`${step} did not end\n${client.log}`, JSON.stringify([...client.published.values()], null, 1));
  process.exit(1);
}, 60_000);
try {
  for (const run of STEPS) {
    step = run.name;
    await run(client);
    console.log(`ok ${step}`);
  }
} catch (error) {
  console.error(`${step} failed\n${client.log}`, JSON.stringify([...client.published.values()], null, 1));
  throw error;
} finally {
  clearTimeout(timer);
  client.child.kill("SIGKILL");
  fs.rmSync(root, { recursive: true });
}
