// Whether a suite got to its end, from how VS Code ended, what the suite wrote down, and the output of VS Code.
import os from "node:os";

const CRASH = 128 + os.constants.signals.SIGSEGV;

export function judge(ended, result, output) {
  // The extension host that runs the suite writes `ok STEP (TIME)` after each step, `FAILED STEP` when one fails, and
  // `done PID` at the end. Were it started again on the way, there would be a step twice.
  const pid = /(?:^|\n)done (\d+)\n$/.exec(result)?.[1];
  const steps = [...result.matchAll(/^ok (.*) \(\d+ ms\)$/gm)].map(([, step]) => step);
  const isWhole = result.match(/^(done|FAILED)\b/gm)?.length === 1 && new Set(steps).size === steps.length;
  if (pid === undefined || !isWhole) return { isDone: false, hasCrashed: false };
  // On a busy machine VS Code now and then crashes while it quits. That is not for the suite to judge when this
  // extension host was the only one, and has ended well before that.
  if (ended !== CRASH) return { isDone: ended === 0, hasCrashed: false };
  const hosts = output.split("\n").filter((line) => /extension ?host/i.test(line));
  const expected = [
    `Started local extension host with pid ${pid}.`,
    `Extension host with pid ${pid} exited with code: 0, signal: unknown.`,
  ];
  const isWell = hosts.length === expected.length && hosts.every((line, i) => line.endsWith(expected[i]));
  return { isDone: isWell, hasCrashed: isWell };
}
