// What is in the package: node test/manifest.mjs typhoon.vsix
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { Editor } from "./editor.mjs";
import { LanguageClient, loadWithStandIn } from "./stub.mjs";

const LIMIT = 2 * 1024 * 1024; // for the whole archive when it is unpacked
const here = fileURLToPath(new URL("..", import.meta.url));
const [vsix] = process.argv.slice(2);
assert.ok(vsix, "usage: node test/manifest.mjs FILE.vsix");

const read = (...names) => fs.readFileSync(path.join(...names), "utf8");
// Everything in `directory` that is not a directory itself.
const list = (directory) =>
  fs.readdirSync(directory, { recursive: true, withFileTypes: true })
    .filter((entry) => !entry.isDirectory())
    .map((entry) => path.relative(directory, path.join(entry.parentPath, entry.name)))
    .toSorted();

function checkManifest(manifest) {
  assert.deepEqual(manifest.activationEvents, []);
  assert.equal(manifest.capabilities.untrustedWorkspaces.supported, false);
  assert.equal(manifest.capabilities.virtualWorkspaces, false);
  assert.equal(manifest.engines.vscode, "^1.91.0");
  assert.deepEqual(manifest.dependencies, { "vscode-languageclient": "12.0.0" });
  for (const [name, version] of Object.entries(manifest.devDependencies)) {
    assert.match(version, /^\d+\.\d+\.\d+$/, `${name} has one exact version`);
  }
  assert.equal(manifest.contributes.languages[0].id, "typhoon");
  assert.equal(manifest.contributes.grammars[0].scopeName, "source.typhoon");
}

// The files of the installed packages that the extension needs when it runs, as `.vscodeignore` picks them. `npm ci` has
// checked each package against the hash in the lock file.
const PICKED = /(^|\/)(package\.json|(LICENSE|License|license)[^/]*)$|\.js$/;
function dependencies() {
  const locked = Object.entries(JSON.parse(read(here, "package-lock.json")).packages);
  const wanted = locked.filter(([name, { dev }]) => name !== "" && !dev);
  assert.notEqual(wanted.length, 0);
  return wanted.flatMap(([name, { version }]) => {
    assert.equal(JSON.parse(read(here, name, "package.json")).version, version, `${name} is the one of the lock file`);
    const files = list(path.join(here, name)).filter((file) => !file.startsWith("node_modules/") && PICKED.test(file));
    return files.map((file) => path.join(name, file));
  });
}

// The archive has exactly these files, each once, and those of ours are the ones that are here.
function checkFiles(root, names, manifest) {
  const { languages, grammars } = manifest.contributes;
  const same = [languages[0].configuration, grammars[0].path].map((name) => path.normalize(name));
  same.push(...list(path.join(here, "out")).map((name) => `out/${name}`), ...dependencies());
  assert.ok(same.includes(path.normalize(manifest.main)));
  const renamed = { "package.json": "package.json", "readme.md": "README.md", "LICENSE.txt": "LICENSE" };
  const ours = [...Object.keys(renamed), ...same].map((name) => `extension/${name}`);
  assert.deepEqual(names.toSorted(), ["[Content_Types].xml", "extension.vsixmanifest", ...ours].toSorted());
  assert.deepEqual(list(root), names.toSorted(), "what was unpacked");

  for (const name of [...same, ...Object.keys(renamed)]) {
    const packed = fs.readFileSync(path.join(root, "extension", name));
    assert.ok(packed.equals(fs.readFileSync(path.join(here, renamed[name] ?? name))), `${name} is the one that is here`);
  }
  assert.equal(read(here, "LICENSE"), read(here, "../../LICENSE"), "the licence of the repository");
  const size = names.reduce((sum, name) => sum + fs.statSync(path.join(root, name)).size, 0);
  assert.ok(size <= LIMIT, `${size} bytes when unpacked`);
  return size;
}

// The client library has a provider for the documents of the server. A second one would answer in its place.
function checkCode() {
  for (const directory of ["src", "out"]) {
    for (const name of list(path.join(here, directory))) {
      assert.ok(!read(here, directory, name).includes("registerTextDocumentContentProvider"), `${directory}/${name}`);
    }
  }
}

async function checkSelector() {
  const extension = loadWithStandIn(new Editor({ "server.path": path.join(here, "nothing") }));
  await extension.activate({ subscriptions: [] }).ready().catch(() => undefined);
  await extension.deactivate();
  const [{ options }] = LanguageClient.all;
  const wanted = ["file", "untitled", "typhoon-std"].map((scheme) => ({ scheme, language: "typhoon" }));
  assert.deepEqual(options.documentSelector, wanted);
}

const directory = fs.mkdtempSync(path.join(os.tmpdir(), "typhoon-vsix-"));
try {
  const names = execFileSync("unzip", ["-Z1", path.resolve(vsix)], { encoding: "utf8" }).split("\n").slice(0, -1);
  execFileSync("unzip", ["-q", path.resolve(vsix), "-d", directory]);
  // A link would be read as the file that it leads to, wherever that is when the package is installed.
  for (const name of names) assert.ok(fs.lstatSync(path.join(directory, name)).isFile(), `${name} is a plain file`);
  const manifest = JSON.parse(read(directory, "extension/package.json"));
  checkManifest(manifest);
  const size = checkFiles(directory, names, manifest);
  checkCode();
  await checkSelector();
  console.log(`${path.basename(vsix)}: ${names.length} files, ${size} bytes when unpacked`);
} finally {
  fs.rmSync(directory, { recursive: true });
}
