// The extension from its package, in a real VS Code: first with the real server, then with one that misbehaves, and
// then with the real one again.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vscode = require("vscode");
const { Extension, eventually, file, lines, position, read, run, sleep, within } = require("./tools.cjs");

const { HOST_SOURCES } = process.env; // the standard library of the repository
const FAKE = path.join(__dirname, "fake.sh");
const REAL = path.join(__dirname, "server.sh");
const standard = (name) => vscode.Uri.parse(`typhoon-std:///std/${name}`);
const main = () => vscode.workspace.openTextDocument(vscode.Uri.joinPath(vscode.workspace.workspaceFolders[0].uri, "main.ty"));

async function askText(extension, name) {
  const before = extension.requests("workspace/textDocumentContent");
  const document = await vscode.workspace.openTextDocument(standard(name));
  assert.equal(document.getText(), fs.readFileSync(path.join(HOST_SOURCES, name), "utf8"));
  assert.equal(extension.requests("workspace/textDocumentContent"), before + 1, "it came from the server");
  return document;
}

async function typeInto(document) {
  const before = document.getText();
  await vscode.window.showTextDocument(document);
  assert.equal(vscode.window.activeTextEditor.document.uri.toString(), document.uri.toString());
  await vscode.commands.executeCommand("type", { text: "x" });
  return document.getText() !== before;
}

const complete = async () => {
  const document = await main();
  const place = position(document, "place.east", "place.".length);
  const { items } = await vscode.commands.executeCommand("vscode.executeCompletionItemProvider", document.uri, place, ".");
  const names = items.map(({ label }) => label.label ?? label);
  for (const name of ["distance", "east", "north"]) assert.ok(names.includes(name), `${name} in ${names}`);
};

const realServer = {
  async "goes to the standard library"() {
    const document = await main();
    const at = position(document, "JsonWriter", 2);
    const places = await vscode.commands.executeCommand("vscode.executeDefinitionProvider", document.uri, at);
    assert.deepEqual(places.map((place) => (place.uri ?? place.targetUri).toString()), [standard("json.ty").toString()]);
  },
  async "shows its text"(extension) {
    await askText(extension, "json.ty");
  },
  async "knows its language, and does not let it be edited"() {
    const document = await vscode.workspace.openTextDocument(standard("json.ty"));
    assert.equal(document.languageId, "typhoon");
    assert.equal(await typeInto(document), false);
    assert.equal(await typeInto(await main()), true, "typing does something in a file");
    await vscode.commands.executeCommand("workbench.action.files.revert");
    assert.equal((await main()).isDirty, false);
  },
  async "hands the standard library to the server"(extension) {
    const document = await vscode.workspace.openTextDocument(standard("json.ty"));
    const before = extension.requests("textDocument/hover");
    const at = position(document, "fn hex_lower", 4);
    const hovers = await vscode.commands.executeCommand("vscode.executeHoverProvider", document.uri, at);
    assert.ok(hovers.length > 0);
    assert.equal(extension.requests("textDocument/hover"), before + 1);
  },
  async "completes and renames"() {
    await complete();
    const document = await main();
    const question = [document.uri, position(document, "okapi_area", 2), "quokka_area"];
    const edit = await vscode.commands.executeCommand("vscode.executeDocumentRenameProvider", ...question);
    assert.deepEqual(edit.entries().map(([uri]) => path.basename(uri.path)).toSorted(), ["geo.ty", "main.ty"]);
  },
  async "closes the quote and the brace of an f-string"() {
    const document = await vscode.workspace.openTextDocument({ language: "typhoon", content: "" });
    await vscode.window.showTextDocument(document);
    for (const text of 'let a = f"{x') await vscode.commands.executeCommand("type", { text });
    assert.equal(document.getText(), 'let a = f"{x}"');
    await vscode.commands.executeCommand("workbench.action.revertAndCloseActiveEditor");
  },
};

// ---------------------------------------------------------------------------------------------------------------------

const release = () => fs.writeFileSync(file("release"), "");
const hold = () => fs.rmSync(file("release"), { force: true });

// The lines of the fake servers, as [what, pid, more].
const events = () => lines("fake").map((line) => /^(\w+) (\d+) ?(.*)$/.exec(line).slice(1));
const starts = () => events().filter(([what]) => what === "start").length;
const has = (what, pid) => events().some((event) => event[0] === what && Number(event[1]) === pid);
const entriesOf = (pid) => JSON.parse(events().find((event) => event[0] === "entries" && Number(event[1]) === pid)[2]);

// Another fake server, of this kind, in place of the one before.
async function use(extension, mode) {
  fs.writeFileSync(file("mode"), mode);
  release();
  const before = extension.state.gen;
  if (extension.settings[0] === FAKE) await extension.restart();
  else await extension.set("server.path", FAKE);
  assert.equal(await extension.ready(), before + 1);
  return extension.state.pid;
}

const fakeServer = {
  async "starts again when only a setting changes"(extension) {
    const first = await use(extension, "");
    hold();
    const { gen } = extension.state;
    await extension.set("entries", ["main.ty", "other.ty"]);
    release();
    assert.equal(await extension.ready(), gen + 1);
    const { pid } = extension.state;
    assert.notEqual(pid, first);
    assert.deepEqual(entriesOf(pid), ["main.ty", "other.ty"]);
  },

  async "has one server alive at a time"(extension) {
    const first = await use(extension, "");
    hold();
    const { tries, gen } = extension.state;
    const count = starts();
    const pending = [
      extension.restart(),
      extension.set("entries", ["other.ty"]),
      extension.restart(),
      extension.set("entries", ["main.ty"]),
      extension.restart(),
    ];
    await eventually("the end of its input", () => has("eof", first));
    assert.equal(extension.state.tries, tries, "nothing was started while the server was still there");
    assert.equal(starts(), count);
    const held = performance.now();
    release();
    await Promise.all(pending);
    const last = await extension.ready();
    assert.ok(has("exit", first), `it was killed after ${performance.now() - held} ms: too slow a machine`);
    const { pid } = extension.state;
    const seen = events().filter(([what]) => what === "start" || what === "exit").map(([what, number]) => `${what} ${number}`);
    const since = seen.slice(seen.indexOf(`start ${first}`));
    const pids = since.filter((line) => line.startsWith("start")).map((line) => Number(line.split(" ")[1]));
    assert.deepEqual(since, pids.flatMap((number) => [`start ${number}`, `exit ${number}`]).slice(0, -1));
    assert.equal(pids.at(-1), pid);
    assert.deepEqual(entriesOf(pid), ["main.ty"]);
    assert.ok(starts() - count <= last - gen);
    assert.equal(extension.state.gen, last);
  },

  async "says why there is no server"(extension) {
    const count = starts();
    await extension.set("server.path", file("nothing"));
    for (let i = 0; i < 2; i++) await assert.rejects(extension.ready(), { code: "ENOENT" });
    assert.deepEqual([extension.state.isUsable, extension.state.pid, starts()], [false, undefined, count]);
    await use(extension, "");
    const said = extension.messages();
    assert.equal(said.length, 1, said.join());
    assert.match(said[0], /^No Typhoon language server: .*ENOENT/);
  },

  async "notices a server that closes its output, and leaves it to the user"(extension) {
    const pid = await use(extension, "hang");
    const { gen } = extension.state;
    assert.deepEqual(extension.messages(), []);
    const count = starts();
    fs.writeFileSync(file("hang"), "");
    await eventually("the end of the connection", () => !extension.state.isUsable);
    await assert.rejects(within("an answer", extension.api.ready()), /the server has stopped/);
    await sleep(5000);
    assert.deepEqual([extension.state.gen, starts(), has("exit", pid)], [gen, count, false]);
    await use(extension, "");
    const said = extension.messages();
    assert.equal(said.length, 1, said.join());
    assert.match(said[0], /"Typhoon: Restart Language Server"/);
    assert.ok(has("exit", pid));
  },

  async "kills a server that does not stop"(extension) {
    const pid = await use(extension, "deaf");
    fs.writeFileSync(file("mode"), "");
    await within("the restart", extension.restart(), 30_000);
    await extension.ready(30_000);
    const { stopMs } = extension.state;
    assert.ok(stopMs >= 2000 && stopMs <= 4500, `${stopMs} ms`);
    assert.deepEqual([has("start", pid), has("exit", pid)], [true, false]);
    assert.throws(() => process.kill(pid, 0), { code: "ESRCH" });
  },

  async "replaces a server that never answers"(extension) {
    fs.writeFileSync(file("mode"), "mute");
    const known = new Set(events().map(([, pid]) => pid));
    await extension.restart();
    const [, pid] = await eventually("its start", () => events().find(([what, pid]) => what === "start" && !known.has(pid)));
    await extension.set("server.path", REAL);
    await extension.ready();
    assert.ok(has("exit", Number(pid)));
    await complete();
    assert.deepEqual(extension.messages(), [], "the user has asked for all of this");
  },
};

const realAgain = {
  async "works again with the real server"(extension) {
    await extension.set("server.path", REAL);
    await extension.ready();
    assert.equal(read("overlaps"), "", "no two servers at a time");
    assert.equal(Number(lines("servers").at(-1)), extension.state.pid);
    const document = await main();
    assert.deepEqual(await extension.entries(document), [document.uri.fsPath]);
    await askText(extension, "http.ty");
  },
  async "keeps nothing of the servers before"(extension) {
    await vscode.window.showTextDocument(await main());
    await extension.restart();
    await extension.ready();
    const { text } = extension.books;
    const expected = ["tabGroups.onDidChangeTabs 1", "workspace.onDidOpenTextDocument 2"];
    for (const name of expected) assert.ok(text.includes(name), `${name} in ${text.join(", ")}`);
    for (let i = 0; i < 3; i++) {
      await extension.restart();
      await extension.ready();
      assert.deepEqual(extension.books.text, text, `after ${i + 1} restarts`);
    }
    let failed;
    for (let i = 0; i < 3; i++) {
      await extension.set("server.path", file(`nothing-${i}`));
      await assert.rejects(extension.ready(), { code: "ENOENT" });
      assert.deepEqual(extension.books.text, (failed ??= extension.books.text), `after ${i + 1} failures`);
    }
    await extension.set("server.path", REAL);
    await extension.ready();
    assert.deepEqual(extension.books.text, text);
    const said = extension.messages();
    assert.equal(said.length, 3, said.join());
    for (const message of said) assert.match(message, /^No Typhoon language server: .*ENOENT/);
  },
};

exports.run = async () => {
  const extension = await Extension.activate(await main());
  assert.equal(await extension.ready(), 1);
  await run({ ...realServer, ...fakeServer, ...realAgain }, extension);
};
