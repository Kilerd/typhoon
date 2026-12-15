// Checks the playground's memory limit (DESIGN 6.4) on what web/build.sh
// built: a program that would take far more memory than its size explains
// comes back from both entry points as the limit's error, the compiler keeps
// working afterwards, and the process never grew far past the limit.
//
// It loads the same files the page does — web/pkg/typhoon_playground.js and
// web/compiler.js — so the trap, the reset and the error are the page's own.
//
//     bash web/build.sh && node .github/scripts/check_playground_memory_limit.mjs web

import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

const MIB = 1024 * 1024;

const webDir = path.resolve(process.argv[2] ?? "web");
const glue = await import(pathToFileURL(path.join(webDir, "pkg", "typhoon_playground.js")));
glue.initSync({
  module: await readFile(path.join(webDir, "pkg", "typhoon_playground_bg.wasm")),
});
const { guardCompiler } = await import(pathToFileURL(path.join(webDir, "compiler.js")));
const compiler = guardCompiler(glue);

// Generic functions `f0` to `f{levels}`, each calling the one below with a
// tuple of two copies of its argument: some fifty bytes a level, while the
// type `f0` is instantiated at doubles with every level.
function doubling(levels) {
  let src = "fn f0<T>(x: T) -> int {\n    return 0\n}\n";
  for (let level = 1; level <= levels; level += 1) {
    src += `\nfn f${level}<T>(x: T) -> int {\n    return f${level - 1}((x, x))\n}\n`;
  }
  return `${src}\nfn main() {\n    print(f${levels}(1))\n}\n`;
}

const HELLO = 'fn main() {\n    print("hello")\n}\n';
const ERROR = /^error: compiling this program would take more than (\d+) MiB of memory\nhelp: /;

/** Asserts that `out` is the limit's error and nothing else; returns the limit in MiB. */
function assertOverLimit(out, entry) {
  assert.equal(out.ok, false, `${entry} should not compile`);
  assert.equal(out.diagnostics.length, 1, `${entry}: ${out.diagnostics.join("\n")}`);
  const match = ERROR.exec(out.diagnostics[0]);
  assert.ok(match, `${entry}: unexpected diagnostic:\n${out.diagnostics[0]}`);
  return Number(match[1]);
}

function assertCompiles(entry, run) {
  const started = performance.now();
  const out = run(HELLO);
  assert.equal(out.ok, true, `${entry} after the limit: ${out.diagnostics.join("\n")}`);
  return performance.now() - started;
}

// Twenty-two levels need gigabytes, far past the limit for 1.2 KB of source.
const big = doubling(22);
const results = [];
for (const [entry, run] of [
  ["compile", compiler.compile],
  ["compileWasm", compiler.compileWasm],
]) {
  assertCompiles(entry, run);
  const started = performance.now();
  const limitMib = assertOverLimit(run(big), entry);
  const overMs = performance.now() - started;
  // The instance was replaced, so the compiler works as before.
  const afterMs = assertCompiles(entry, run);
  results.push({ entry, limitMib, overMs, afterMs });
}

// The limit is the playground's base plus 1 KiB per byte of source, and the
// two entry points report the same one.
assert.equal(results[0].limitMib, results[1].limitMib);
assert.ok(results[0].limitMib >= 64, `limit ${results[0].limitMib} MiB`);

// Node's own heap and code come on top of the wasm memory, which grew to the
// limit and no further before each trap.
const maxRssMib = process.resourceUsage().maxRSS / 1024;
const allowedMib = results[0].limitMib * 1.25 + 256;
assert.ok(
  maxRssMib <= allowedMib,
  `peak resident memory ${maxRssMib.toFixed(0)} MiB, over ${allowedMib} MiB`,
);

for (const { entry, limitMib, overMs, afterMs } of results) {
  console.log(
    `${entry}: stopped at the ${limitMib} MiB limit in ${overMs.toFixed(0)} ms; ` +
      `hello world afterwards in ${afterMs.toFixed(1)} ms`,
  );
}
console.log(`peak resident memory ${maxRssMib.toFixed(0)} MiB`);
