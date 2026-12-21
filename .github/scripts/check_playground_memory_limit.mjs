// Checks the playground's memory limit (DESIGN 6.4) on what web/build.sh
// built:
//
// - a program that would take far more memory than its size explains comes
//   back from both entry points as the limit's error, at exactly the limit
//   its size in UTF-8 bytes gives; the trapped instance is replaced once,
//   the new one has no limit recorded, and the compiler keeps working;
// - any other trap is rethrown rather than taken for the limit;
// - past 960 KiB of source the limit stops at 1 GiB, where on wasm32 the
//   sum without a cap would wrap to "no limit" from 4032 KiB;
// - a `match` too complex to check gets the checker's own error, not the
//   limit's: its step limit comes first (RFC-0008 4.4 #3).
//
// It loads the same files the page does — web/pkg/typhoon_playground.js and
// web/compiler.js — so the trap, the reset and the error are the page's own.
// The expected limits are worked out here, not read from the compiler.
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

// The glue, with the resets counted.
let resets = 0;
const compiler = guardCompiler({
  ...glue,
  __wbg_reset_state: () => {
    resets += 1;
    glue.__wbg_reset_state();
  },
});

// Generic functions `f0` to `f{levels}`, each calling the one below with a
// tuple of two copies of its argument: some fifty bytes a level, while the
// type `f0` is instantiated at doubles with every level.
function doubling(levels) {
  let src = "fn f0<T>(x: T) -> int {\n    return 0;\n}\n";
  for (let level = 1; level <= levels; level += 1) {
    src += `\nfn f${level}<T>(x: T) -> int {\n    return f${level - 1}((x, x));\n}\n`;
  }
  return `${src}\nfn main() {\n    print(f${levels}(1));\n}\n`;
}

// At least `bytes` bytes of comments, mostly outside ASCII, so that a length
// in UTF-16 units would come out short.
function padding(bytes) {
  const line = "# 注释按 UTF-8 字节计入上限\n";
  return line.repeat(Math.ceil(bytes / Buffer.byteLength(line, "utf8")));
}

// The limit for `source`: 64 MiB plus 1 KiB per byte of it in UTF-8, at
// most 1 GiB, in whole MiB.
function limitMib(source) {
  const bytes = Buffer.byteLength(source, "utf8");
  return Math.floor(Math.min(64 * MIB + 1024 * bytes, 1024 * MIB) / MIB);
}

const HELLO = 'fn main() {\n    print("hello");\n}\n';

function assertCompiles(entry, run) {
  const started = performance.now();
  const out = run(HELLO);
  assert.equal(out.ok, true, `${entry}: ${out.diagnostics.join("\n")}`);
  return performance.now() - started;
}

// Runs `source`, which must cross the limit, and checks what comes back.
function assertOverLimit(entry, run, source) {
  const before = resets;
  const started = performance.now();
  const out = run(source);
  const ms = performance.now() - started;
  const mib = limitMib(source);
  assert.equal(out.ok, false, `${entry} should not compile`);
  assert.deepEqual(out.diagnostics, [
    `error: compiling this program would take more than ${mib} MiB of memory\n` +
      "help: the command-line compiler takes a higher limit from TYPHOON_MEMORY_LIMIT",
  ]);
  assert.equal(resets, before + 1, `${entry}: the trapped instance is replaced once`);
  assert.equal(glue.memory_limit_hit(), 0, `${entry}: the new instance has recorded no limit`);
  return { mib, ms };
}

const repeatedArm = await readFile(
  new URL("../../tests/fail/match_too_complex_repeated_arm.ty", import.meta.url),
  "utf8",
);
const TOO_COMPLEX =
  "error: this `match` is too complex to check\n" +
  "  --> playground.ty:50:5\n" +
  "   |\n" +
  "50 |     match r {\n" +
  "   |     ^^^^^ checking it would exceed the limit of 10000000 steps\n" +
  "   |\n" +
  "   = help: split it into smaller matches, or match on fewer fields at once";

// Twenty-two levels need gigabytes, far past the limit for a few KB.
const results = [];
const limits = [];
for (const [entry, run] of [
  ["compile", compiler.compile],
  ["compileWasm", compiler.compileWasm],
]) {
  assertCompiles(entry, run);
  const resetsBefore = resets;
  const tooComplex = run(repeatedArm);
  assert.equal(tooComplex.ok, false, `${entry}: match_too_complex_repeated_arm.ty`);
  assert.deepEqual(tooComplex.diagnostics, [TOO_COMPLEX], entry);
  assert.equal(resets, resetsBefore, `${entry}: the too-complex match did not trap`);
  for (const bytes of [0, 3000, 20000]) {
    const { mib, ms } = assertOverLimit(entry, run, padding(bytes) + doubling(22));
    limits.push(mib);
    const afterMs = assertCompiles(entry, run);
    results.push(`${entry}: stopped at the ${mib} MiB limit in ${ms.toFixed(0)} ms; ` +
      `hello world afterwards in ${afterMs.toFixed(1)} ms`);
  }
}
assert.equal(resets, 6);

// Node's own heap and code come on top of the wasm memory, which grew to the
// limit and no further before each trap.
const maxRssMib = process.resourceUsage().maxRSS / 1024;
const allowedMib = Math.max(...limits) * 1.25 + 256;
assert.ok(
  maxRssMib <= allowedMib,
  `peak resident memory ${maxRssMib.toFixed(0)} MiB, over ${allowedMib} MiB`,
);

// A trap that is not the limit is a compiler bug: rethrown, after a reset.
{
  let fakeResets = 0;
  const bug = new Error("a compiler bug");
  const notOverTheLimit = () => {
    throw new Error("asked for the limit's error");
  };
  const fake = guardCompiler({
    compile: () => {
      throw bug;
    },
    compile_wasm: () => {
      throw bug;
    },
    memory_limit_hit: () => 0,
    memory_limit_output: notOverTheLimit,
    memory_limit_wasm_output: notOverTheLimit,
    __wbg_reset_state: () => {
      fakeResets += 1;
    },
  });
  assert.throws(() => fake.compile(HELLO), (err) => err === bug);
  assert.throws(() => fake.compileWasm(HELLO), (err) => err === bug);
  assert.equal(fakeResets, 2);
}

// Past 4032 KiB the sum would not fit in a wasm32 `usize`: the cap holds.
const huge = padding(4_200_000) + doubling(24);
assert.ok(Buffer.byteLength(huge, "utf8") > 4_128_768);
const capped = assertOverLimit("compile", compiler.compile, huge);
assert.equal(capped.mib, 1024);
const afterCapMs = assertCompiles("compile", compiler.compile);
results.push(`compile: ${(Buffer.byteLength(huge, "utf8") / MIB).toFixed(1)} MiB of source ` +
  `stopped at the ${capped.mib} MiB cap in ${capped.ms.toFixed(0)} ms; ` +
  `hello world afterwards in ${afterCapMs.toFixed(1)} ms`);

for (const line of results) {
  console.log(line);
}
console.log(`peak resident memory ${maxRssMib.toFixed(0)} MiB before the cap, ` +
  `${(process.resourceUsage().maxRSS / 1024).toFixed(0)} MiB after`);
