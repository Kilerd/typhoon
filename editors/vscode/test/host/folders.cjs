// Several folders in one window. The first has no `main.ty`, and the other two have one each: the program of the first
// folder that has it is the entry.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vscode = require("vscode");
const { Extension, eventually, run } = require("./tools.cjs");

const programs = (folder) => ["main.ty", "other.ty"].map((name) => vscode.Uri.joinPath(folder.uri, name).fsPath);
let one, two, document;

// Replaces folders, and waits for the server that knows of it. The settings stay the same.
async function change(extension, ...how) {
  const { gen } = extension.state;
  assert.ok(vscode.workspace.updateWorkspaceFolders(...how));
  await eventually("the next server", () => extension.state.gen > gen);
  assert.equal(await extension.ready(), gen + 1);
}

const steps = {
  async "takes the entry of the first folder that has it"(extension) {
    assert.deepEqual(await extension.entries(document), programs(one).slice(0, 1));
    await extension.set("entries", ["main.ty", "other.ty"]);
    assert.equal(await extension.ready(), 2);
    assert.deepEqual(await extension.entries(document), programs(one));
  },
  async "follows the folders of the window"(extension) {
    await change(extension, 2, 1);
    assert.deepEqual(await extension.entries(document), programs(one));
    await change(extension, 1, 1, { uri: two.uri });
    assert.equal(vscode.workspace.workspaceFolders.length, 2);
    assert.deepEqual(await extension.entries(document), programs(two));
    for (const program of programs(one)) assert.ok(fs.existsSync(program), "it is still there");
    assert.deepEqual(extension.messages(), []);
  },
};

exports.run = async () => {
  [, one, two] = vscode.workspace.workspaceFolders;
  document = await vscode.workspace.openTextDocument(vscode.Uri.joinPath(two.uri, "main.ty"));
  const extension = await Extension.activate(document);
  assert.equal(await extension.ready(), 1);
  await run(steps, extension);
};
