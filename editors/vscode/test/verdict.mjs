// When a run in VS Code counts, as VS Code itself may crash after it.
import assert from "node:assert/strict";
import { it } from "node:test";
import { judge } from "./host/verdict.mjs";

const RESULT = "ok goes there (12 ms)\nok comes back (3 ms)\ndone 42\n";
const started = (pid) => `Started local extension host with pid ${pid}.\n`;
const over = (pid, how = "code: 0, signal: unknown") =>
  `[main 2026-12-31T07:10:04.557Z] Extension host with pid ${pid} exited with ${how}.\n`;
const BAD = "code: 1, signal: unknown";
const LOST = "Extension host (LocalProcess pid: 42) terminated unexpectedly. Code: 1\n";
const OUTPUT = `${started(42)}Loading development extension at /carrier\n${over(42)}Segmentation fault (core dumped)\n`;

it("a suite that is done counts, and one that VS Code has ended or left early does not", () => {
  assert.deepEqual(judge(0, RESULT, OUTPUT), { isDone: true, hasCrashed: false });
  for (const ended of [1, 137, "SIGKILL", null]) assert.equal(judge(ended, RESULT, OUTPUT).isDone, false, `${ended}`);
});

it("a crash after the end is let pass", () => {
  assert.deepEqual(judge(139, RESULT, OUTPUT), { isDone: true, hasCrashed: true });
});

const outputs = {
  "nothing about an extension host": "",
  "no end of it": started(42),
  "an end with an error": started(42) + over(42, BAD),
  "an end by a signal": started(42) + over(42, "code: 0, signal: SIGSEGV"),
  "the good end of another one": started(41) + over(41),
  "the good end of another one, and a bad one of its own": OUTPUT.replaceAll("42", "41") + started(42) + over(42, BAD),
  "a good end and a bad one": OUTPUT + over(42, BAD),
  "two good ends": started(41) + started(42) + over(41) + over(42),
  "a host that was started twice": started(42) + started(42) + over(42),
  "a host that ended in another way as well": OUTPUT + LOST,
};
for (const [name, output] of Object.entries(outputs)) {
  it(`a crash is not let pass with ${name}`, () => assert.equal(judge(139, RESULT, output).isDone, false));
}

const results = {
  "nothing": "",
  "no last line": "ok goes there (12 ms)\n",
  "a last line without a number": "ok goes there (12 ms)\ndone\n",
  "something after the last line": `${RESULT}ok and on (1 ms)\n`,
  "a step that failed": "FAILED goes there\nError: no\ndone 42\n",
  "a step that was done twice": `ok goes there (11 ms)\n${RESULT}`,
  "two ends": `done 41\n${RESULT}`,
};
for (const [name, result] of Object.entries(results)) {
  it(`a run does not count with ${name}`, () => {
    for (const ended of [0, 139]) assert.equal(judge(ended, result, OUTPUT).isDone, false);
  });
}
