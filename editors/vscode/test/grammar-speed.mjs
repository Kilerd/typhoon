// Long lines take time in proportion to their length. VS Code leaves lines above 20,000 characters alone.
import assert from "node:assert/strict";
import { loadGrammar } from "./textmate.mjs";

const SIZES = [10_000, 20_000];
const ROUNDS = 7;
const isSlow = ([short, long]) => long > 500 || long / short > 2.5;

const fill = (before, unit, after = "") => (length) => {
  const text = before + unit.repeat(Math.ceil((length - before.length - after.length) / unit.length));
  return text.slice(0, length - after.length) + after;
};

const SHAPES = {
  "an open string of backslashes": fill('"', "\\"),
  "an open string of `\\u{`": fill('"', "\\u{"),
  "one endless `\\u{`": fill('"\\u{', "0"),
  "one endless `\\u{` in bytes": fill('b"\\u{', "0"),
  "bytes that are not ASCII": fill('b"', "é"),
  "opening braces": fill("", "{"),
  "opening braces in an f-string": fill('f"', "{"),
  "opening braces in a hole": fill('f"{ ', "{"),
  "closing braces in an f-string": fill('f"', "}"),
  "brackets in a hole": fill("f'{", "([{", "'"),
  "`{:` in an f-string": fill('f"', "{:"),
  "`{ :` in an f-string": fill('f"', "{ :"),
  "`{:` outside of strings": fill("", "{:"),
  "f-strings in f-strings": fill("", "f\"{f'{"),
  "quotes of both kinds in a hole": fill('f"{', "' \" f"),
  "digits and a letter": fill("", "1", "x"),
  "digits, a dot and a letter": fill("", "1", ".5x"),
  "digits after a dot, and a letter": fill("1.", "1", "x"),
  "an exponent and a letter": fill("1e", "1", "x"),
  "hexadecimal digits and a letter": fill("0x", "f", "g"),
  "underscores in place of digits": fill("0x", "_", "g"),
  "a name": fill("", "a"),
  "a name that starts like keywords": fill("", "const"),
  "a name in capitals": fill("", "A"),
  "calls of nothing": fill("", "print "),
  "members": fill("", "x.str"),
  "`const`": fill("", "const "),
  "`const` and blanks": fill("const", " "),
  "`const build` and blanks": fill("const build", " ", "x"),
  "`fn` and blanks": fill("fn", " ", "("),
  "`@`": fill("", "@field"),
  "blanks": fill("", " "),
};

const grammar = await loadGrammar();

// The time that this process has had, in milliseconds. It does not go on while another one has the core.
function spent() {
  const { user, system } = process.cpuUsage();
  return (user + system) / 1000;
}

// The least of several rounds for each line: whatever else runs on the machine only adds time. The lines take turns, and
// while it looks slow there are more rounds, for three seconds: the machine may have been busy with one of them only.
function measure(lines) {
  const least = lines.map(() => Infinity);
  const end = spent() + 3000;
  for (let round = 0; round < ROUNDS || (isSlow(least) && spent() < end); round++) {
    for (const [index, line] of lines.entries()) {
      const start = spent();
      const { stoppedEarly } = grammar.tokenizeLine2(line, null);
      least[index] = Math.min(least[index], spent() - start);
      assert.equal(stoppedEarly, false);
    }
  }
  return least;
}

for (const shape of Object.values(SHAPES)) measure([shape(1000)]);
const failures = [];
for (const [name, shape] of Object.entries(SHAPES)) {
  const lines = SIZES.map(shape);
  assert.deepEqual(lines.map((line) => line.length), SIZES, name);
  const [short, long] = measure(lines);
  const ratio = long / short;
  console.log(`${long.toFixed(2).padStart(8)} ms  ${ratio.toFixed(2).padStart(5)}x  ${name}`);
  if (isSlow([short, long])) failures.push(name);
}
assert.deepEqual(failures, [], "too slow, or slower than the length of the line explains");
