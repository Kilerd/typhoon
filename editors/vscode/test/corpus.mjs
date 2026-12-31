// Real sources, which compile, have nothing in them that the grammar calls invalid.
import assert from "node:assert/strict";
import fs from "node:fs";
import { loadGrammar, repository } from "./textmate.mjs";

const grammar = await loadGrammar();
let files = 0;
let lines = 0;
for (const directory of ["examples/", "compiler/parser/"]) {
  const names = fs.readdirSync(new URL(directory, repository)).filter((name) => name.endsWith(".ty"));
  assert.notEqual(names.length, 0, directory);
  for (const name of names) {
    let state = null;
    const text = fs.readFileSync(new URL(directory + name, repository), "utf8").split("\n");
    for (const [at, line] of text.entries()) {
      const { tokens, ruleStack } = grammar.tokenizeLine(line, state);
      const wrong = tokens.find(({ scopes }) => scopes.some((scope) => scope.startsWith("invalid")));
      assert.equal(wrong, undefined, `${directory}${name}:${at + 1}: ${line}`);
      // No string, hole or bracket goes on in the next line.
      assert.equal(ruleStack.depth, 1, `${directory}${name}:${at + 1} leaves something open: ${line}`);
      state = ruleStack;
      lines++;
    }
    files++;
  }
}
console.log(`${lines} lines of ${files} files have nothing invalid`);
