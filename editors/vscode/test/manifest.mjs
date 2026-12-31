// What is in the package: node test/manifest.mjs typhoon.vsix
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { LanguageClient, loadExtension, makeEditor } from "./stub.mjs";

const LIMIT = 2 * 1024 * 1024;
const here = fileURLToPath(new URL("..", import.meta.url));
const [vsix] = process.argv.slice(2);
assert.ok(vsix, "usage: node test/manifest.mjs FILE.vsix");

const read = (...names) => fs.readFileSync(path.join(...names), "utf8");
const list = (directory) =>
  fs.readdirSync(directory, { recursive: true, withFileTypes: true })
    .filter((entry) => entry.isFile())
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

function checkFiles(root, manifest) {
  const files = list(root);
  const { languages, grammars } = manifest.contributes;
  const named = [manifest.main, languages[0].configuration, grammars[0].path].map((name) => path.normalize(name));
  const expected = ["package.json", "readme.md", "LICENSE.txt", "out/lifecycle.js", ...named];
  assert.deepEqual(files.filter((name) => !name.startsWith("node_modules/")), expected.toSorted());
  assert.equal(read(root, "LICENSE.txt"), read(here, "../../LICENSE"), "the licence of the repository");

  const size = files.reduce((sum, name) => sum + fs.statSync(path.join(root, name)).size, 0);
  assert.ok(size <= LIMIT, `${size} bytes when unpacked`);

  // Exactly the packages that the lock file has for running the extension, and no others.
  const locked = Object.entries(JSON.parse(read(here, "package-lock.json")).packages);
  const wanted = locked.filter(([name, { dev }]) => name !== "" && !dev).map(([name, { version }]) => `${name} ${version}`);
  const packed = files.filter((name) => /^(node_modules\/(@[^/]+\/)?[^/]+\/)+package\.json$/.test(name));
  assert.deepEqual(
    packed.map((name) => `${path.dirname(name)} ${JSON.parse(read(root, name)).version}`).toSorted(),
    wanted.toSorted(),
  );
  return { size, count: files.length };
}

function checkCode(root) {
  const compiled = list(path.join(here, "out"));
  assert.deepEqual(list(path.join(root, "out")), compiled);
  for (const name of compiled) {
    const [packed, last] = [root, here].map((directory) => fs.readFileSync(path.join(directory, "out", name)));
    assert.ok(packed.equals(last), `out/${name} is the one that was compiled last`);
  }
  // The client library has a provider for the documents of the server. A second one would answer in its place.
  for (const [directory, names] of [["src", list(path.join(here, "src"))], ["out", compiled]]) {
    for (const name of names) {
      assert.ok(!read(here, directory, name).includes("registerTextDocumentContentProvider"), `${directory}/${name}`);
    }
  }
}

async function checkSelector() {
  const extension = loadExtension(makeEditor({ "server.path": path.join(here, "nothing") }));
  await extension.activate({ subscriptions: [] }).ready().catch(() => undefined);
  await extension.deactivate();
  const [{ options }] = LanguageClient.all;
  const wanted = ["file", "untitled", "typhoon-std"].map((scheme) => ({ scheme, language: "typhoon" }));
  assert.deepEqual(options.documentSelector, wanted);
}

const directory = fs.mkdtempSync(path.join(os.tmpdir(), "typhoon-vsix-"));
try {
  execFileSync("unzip", ["-q", path.resolve(vsix), "-d", directory]);
  const root = path.join(directory, "extension");
  const manifest = JSON.parse(read(root, "package.json"));
  checkManifest(manifest);
  const { size, count } = checkFiles(root, manifest);
  checkCode(root);
  await checkSelector();
  console.log(`${path.basename(vsix)}: ${count} files, ${size} bytes when unpacked`);
} finally {
  fs.rmSync(directory, { recursive: true });
}
