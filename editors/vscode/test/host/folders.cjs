// Two folders in one window, and a `main.ty` in both: the program of the first one is the entry.
const assert = require("node:assert/strict");
const vscode = require("vscode");
const { Extension, eventually, lines, run } = require("./tools.cjs");

const steps = {
  async "takes the entry of the first folder"(extension) {
    const [one, two] = vscode.workspace.workspaceFolders.map(({ uri }) => vscode.Uri.joinPath(uri, "main.ty").fsPath);
    const isChecked = (from, name) => lines("log").slice(from).some((line) => line.includes(` checked Entry:${name} `));
    await eventually("the first program to be checked", () => isChecked(0, one));
    const from = lines("log").length;
    await extension.set("entries", ["main.ty", "other.ty"]);
    assert.equal(await extension.ready(), 2);
    await eventually("the first program to be checked again", () => isChecked(from, one));
    assert.equal(isChecked(0, two), false);
  },
};

exports.run = async () => {
  const uri = vscode.Uri.joinPath(vscode.workspace.workspaceFolders[1].uri, "main.ty");
  const extension = await Extension.activate(await vscode.workspace.openTextDocument(uri));
  assert.equal(await extension.ready(), 1);
  await run(steps, extension);
};
