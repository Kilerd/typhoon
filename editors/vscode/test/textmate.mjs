// The grammar of this extension in the engine that VS Code uses.
import fs from "node:fs";
import { createRequire } from "node:module";

const require = createRequire(import.meta.url);
const oniguruma = require("vscode-oniguruma");
const textmate = require("vscode-textmate");

export const extension = new URL("../", import.meta.url);
export const repository = new URL("../../", extension);
export const source = JSON.parse(fs.readFileSync(new URL("syntaxes/typhoon.tmLanguage.json", extension), "utf8"));

export async function loadGrammar(grammar = source) {
  await oniguruma.loadWASM(fs.readFileSync(require.resolve("vscode-oniguruma/release/onig.wasm")).buffer);
  const registry = new textmate.Registry({
    onigLib: Promise.resolve({
      createOnigScanner: (patterns) => new oniguruma.OnigScanner(patterns),
      createOnigString: (text) => new oniguruma.OnigString(text),
    }),
    loadGrammar: async (name) => (name === grammar.scopeName ? grammar : null),
  });
  return registry.loadGrammar(grammar.scopeName);
}
