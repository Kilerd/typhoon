// Stopping and starting (src/lifecycle.ts), first with servers that are only objects, then with processes.
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { after, describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { Lifecycle, Process } from "../out/lifecycle.js";

// Everything that is waiting for nothing but promises is done after this.
const settle = () => new Promise((resolve) => setImmediate(resolve));

async function isPending(promise) {
  let pending = true;
  const done = () => (pending = false);
  promise.then(done, done);
  await settle();
  return pending;
}

const DEADLINE = 10_000;

async function eventually(what, check) {
  for (const start = performance.now(); performance.now() - start < DEADLINE; ) {
    const value = await check();
    if (value) return value;
    await new Promise((resolve) => setTimeout(resolve, 5));
  }
  assert.fail(`waited too long for ${what}`);
}

// A server of which the test says when it answers, breaks and is gone.
class FakeRun {
  isUsable = true;
  stops = 0;
  pid = undefined;
  holds = false;
  constructor(settings) {
    this.settings = settings;
    this.ready = new Promise((resolve, reject) => Object.assign(this, { answer: resolve, reject }));
  }
  fail(why) {
    this.isUsable = false;
    this.reject(why);
  }
  stop() {
    this.stops++;
    this.fail(new Error("stopped"));
    if (!this.holds) return Promise.resolve(true);
    return new Promise((resolve) => (this.gone = resolve));
  }
}

// `world.settings` are those of the editor. The next start calls `world.beforeMake` and throws `world.broken`, if there
// are any. When a run `holds`, its stop takes until the test calls `gone`.
function setup(report = () => undefined) {
  const world = { settings: "A", runs: [], shown: [] };
  const make = (settings) => {
    const { broken: why, beforeMake } = world;
    Object.assign(world, { broken: undefined, beforeMake: undefined });
    beforeMake?.();
    if (why) throw why;
    world.runs.push(new FakeRun(settings));
    return world.runs.at(-1);
  };
  world.lifecycle = new Lifecycle(() => world.settings, make, (error) => {
    world.shown.push(error);
    return report(error);
  });
  world.change = (settings) => {
    world.settings = settings;
    return world.lifecycle.changed();
  };
  return world;
}

// A first generation with the settings A, ready.
async function started(report) {
  const world = setup(report);
  void world.lifecycle.restart();
  await settle();
  world.runs[0].answer();
  assert.equal(await world.lifecycle.ready("A"), 1);
  return world;
}

const REPLACED = /a later request took the place of this one/;
const STALE = /these settings are not in force/;

describe("one after the other", () => {
  it("does several restarts in a row once, with the last settings", async () => {
    const world = setup();
    for (const settings of ["B", "C", "D"]) {
      world.settings = settings;
      void world.lifecycle.restart();
    }
    await settle();
    assert.deepEqual(world.runs.map((run) => run.settings), ["D"]);
    assert.equal(world.lifecycle.state.tries, 1);
  });

  it("starts one more, and only one, when it is asked again while the previous one stops", async () => {
    const world = await started();
    world.runs[0].holds = true;
    void world.lifecycle.restart();
    await settle();
    void world.lifecycle.restart();
    void world.lifecycle.restart();
    await settle();
    assert.equal(world.lifecycle.state.tries, 1, "nothing starts before the previous one is gone");
    assert.equal(world.lifecycle.state.isUsable, false);
    world.runs[0].gone(true);
    await settle();
    assert.equal(world.runs.length, 2);
    assert.equal(world.runs[0].stops, 1);
  });

  it("starts nothing after a close that comes while the previous one stops", async () => {
    const world = await started();
    world.runs[0].holds = true;
    void world.lifecycle.restart();
    await settle();
    const closed = world.lifecycle.close();
    assert.ok(await isPending(closed));
    world.runs[0].gone(true);
    await closed;
    await world.lifecycle.restart();
    assert.equal(world.runs.length, 1);
    assert.equal(world.lifecycle.state.tries, 1);
  });

  it("starts nothing while the previous one is not known to be gone, and tries again when asked", async () => {
    const world = await started();
    world.runs[0].holds = true;
    void world.lifecycle.restart();
    await settle();
    world.runs[0].gone(false);
    await assert.rejects(world.lifecycle.ready(), /the previous server is still running/);
    assert.match(world.shown[0].message, /the previous server is still running/);
    assert.equal(world.lifecycle.state.tries, 1);
    void world.lifecycle.restart();
    await settle();
    assert.equal(world.runs[0].stops, 2);
    world.runs[0].gone(true);
    await settle();
    world.runs[1].answer();
    assert.equal(await world.lifecycle.ready(), 2);
  });

  it("goes on after a start that throws", async () => {
    const world = await started();
    world.broken = new Error("no such luck");
    await world.lifecycle.restart();
    await assert.rejects(world.lifecycle.ready(), /no such luck/);
    assert.deepEqual([world.lifecycle.state.tries, world.lifecycle.state.gen], [2, 1]);
    void world.lifecycle.restart();
    await settle();
    world.runs[1].answer();
    assert.equal(await world.lifecycle.ready(), 2);
    assert.equal(world.runs[0].stops, 1, "the first one was gone already");
  });
});

describe("whether the last generation can be used", () => {
  it("replaces one that never answers, and `ready()` waits for the next one", async () => {
    const world = setup();
    void world.lifecycle.restart();
    await settle();
    const ready = world.lifecycle.ready();
    assert.ok(await isPending(ready));
    void world.lifecycle.restart();
    await settle();
    assert.ok(await isPending(ready));
    world.runs[1].answer();
    assert.equal(await ready, 2);
    assert.equal(world.runs[0].stops, 1);
    assert.deepEqual(world.shown, [], "that the first one was stopped is no mistake");
  });

  it("gives the reason of a failed start, even when that is `undefined`", async () => {
    for (const why of [new Error("ENOENT"), undefined]) {
      const world = setup();
      void world.lifecycle.restart();
      await settle();
      world.runs[0].fail(why);
      for (const ready of [world.lifecycle.ready(), world.lifecycle.ready("A")]) {
        const got = await ready.then(() => assert.fail("it is not ready"), (error) => error);
        assert.equal(got, why);
      }
      assert.deepEqual(world.shown, [why]);
    }
  });

  it("knows that a generation which was ready has broken off, and still stops it", async () => {
    const world = await started();
    world.runs[0].isUsable = false;
    assert.equal(world.lifecycle.state.isUsable, false);
    await assert.rejects(world.lifecycle.ready(), /the server has stopped/);
    void world.lifecycle.restart();
    await settle();
    assert.equal(world.runs[0].stops, 1);
    world.runs[1].answer();
    assert.equal(await world.lifecycle.ready(), 2);
  });

  it("does not take one for ready that breaks off in the moment of its answer", async () => {
    const world = setup();
    void world.lifecycle.restart();
    await settle();
    const ready = world.lifecycle.ready();
    assert.ok(await isPending(ready));
    world.runs[0].answer();
    world.runs[0].isUsable = false;
    await assert.rejects(ready, /the server has stopped/);
  });
});

describe("new settings", () => {
  it("waits for a notification that is late, and for none after the close", async () => {
    const early = setup();
    const first = early.lifecycle.ready("A");
    assert.ok(await isPending(first));
    void early.lifecycle.restart();
    await settle();
    early.runs[0].answer();
    assert.equal(await first, 1);

    const world = await started();
    world.settings = "B";
    const ready = world.lifecycle.ready("B");
    assert.ok(await isPending(ready));
    assert.equal(await world.lifecycle.ready(), 1, "nobody asked for a second one yet");
    void world.lifecycle.changed();
    await settle();
    assert.ok(await isPending(ready));
    world.runs[1].answer();
    assert.equal(await ready, 2);
    world.settings = "C";
    const late = world.lifecycle.ready("C");
    assert.ok(await isPending(late));
    await world.lifecycle.close();
    await world.lifecycle.restart();
    for (const ask of [late, world.lifecycle.ready("C"), world.lifecycle.ready("A")]) await assert.rejects(ask, STALE);
    for (const ask of [world.lifecycle.ready("B"), world.lifecycle.ready()]) await assert.rejects(ask, /has stopped/);
  });

  it("starts with the settings that changed again while the previous one stopped", async () => {
    const world = await started();
    world.runs[0].holds = true;
    void world.change("B");
    await settle();
    void world.change("C");
    world.runs[0].gone(true);
    await settle();
    assert.deepEqual(world.runs.map((run) => run.settings), ["A", "C"]);
    world.runs[1].answer();
    assert.equal(await world.lifecycle.ready("C"), 2);
  });

  it("starts nothing for further notifications of the same settings, but does for the command", async () => {
    const world = await started();
    void world.change("B");
    await settle();
    world.runs[1].answer();
    assert.equal(await world.lifecycle.ready("B"), 2);
    await world.lifecycle.changed();
    await world.lifecycle.changed();
    await settle();
    assert.deepEqual([world.lifecycle.state.gen, world.runs[1].stops], [2, 0]);
    void world.lifecycle.restart();
    await settle();
    assert.equal(world.lifecycle.state.gen, 3);
  });

  it("starts exactly one for a change without any command", async () => {
    const world = await started();
    void world.change("B");
    await settle();
    assert.deepEqual(world.runs.map((run) => run.settings), ["A", "B"]);
    world.runs[1].answer();
    assert.equal(await world.lifecycle.ready("B"), 2);
  });
});

describe("settings that did not get their server", () => {
  it("keeps the reason of a request that failed, however often it is asked for", async () => {
    const stuck = async (world) => {
      world.runs[0].holds = true;
      void world.change("B");
      await settle();
      world.runs[0].gone(false);
      return /the previous server is still running/;
    };
    const thrown = async (world) => {
      world.broken = new Error("no such luck");
      void world.change("B");
      return /no such luck/;
    };
    for (const breakIt of [stuck, thrown]) {
      const world = await started();
      const why = await breakIt(world);
      await settle();
      await assert.rejects(world.lifecycle.ready("B"), why);
      await assert.rejects(world.lifecycle.ready("B"), why);
      assert.equal(world.lifecycle.state.gen, 1);
    }
  });

  it("fails at once for settings that nobody asked for and that are out of date", async () => {
    for (const next of ["C", "A"]) {
      const world = await started();
      world.settings = "B";
      const ready = world.lifecycle.ready("B");
      assert.ok(await isPending(ready));
      void world.change(next);
      await assert.rejects(ready, STALE);
      await assert.rejects(world.lifecycle.ready("B"), STALE);
      assert.equal(world.lifecycle.state.gen, next === "A" ? 1 : 2);
    }
  });
});

describe("a request whose place another one takes, with nothing happening after that", () => {
  // Whoever waits for C gets it, and B is out of date from then on.
  const finish = async (world, gen) => {
    await settle();
    world.runs.at(-1).answer();
    assert.equal(await world.lifecycle.ready("C"), gen);
    await assert.rejects(world.lifecycle.ready("B"), STALE);
  };

  it("one that is up but does not answer", async () => {
    const world = await started();
    void world.change("B");
    const ready = world.lifecycle.ready("B");
    await settle();
    assert.equal(world.runs[1].settings, "B");
    void world.change("C");
    await assert.rejects(ready, REPLACED);
    await finish(world, 3);
  });

  it("one that is still in the queue", async () => {
    for (const isStopping of [false, true]) {
      const world = await started();
      world.runs[0].holds = isStopping;
      if (isStopping) {
        void world.lifecycle.restart();
        await settle();
      }
      void world.change("B");
      const ready = world.lifecycle.ready("B");
      void world.change("C");
      if (isStopping) {
        await settle();
        world.runs[0].gone(true);
      }
      await assert.rejects(ready, REPLACED);
      await finish(world, 2);
    }
  });

  it("one that fails in the same moment, which still gives its own reason", async () => {
    const world = await started();
    world.broken = new Error("no such luck");
    world.beforeMake = () => void world.change("C");
    void world.change("B");
    await assert.rejects(world.lifecycle.ready("B"), /no such luck/);
    await finish(world, 2);

    const stuck = await started();
    stuck.runs[0].holds = true;
    void stuck.change("B");
    const ready = stuck.lifecycle.ready("B");
    await settle();
    stuck.runs[0].gone(false);
    void stuck.change("C");
    await assert.rejects(ready, /the previous server is still running/);
    await settle();
    stuck.runs[0].gone(true);
    await finish(stuck, 2);
  });
});

describe("the message to the user does not hold anything up", () => {
  const throwing = () => {
    throw new Error("the message is broken");
  };
  const reports = {
    "stays open for ever": () => new Promise(() => undefined),
    "throws": throwing,
    "is refused": () => Promise.reject(new Error("the message is refused")),
  };
  for (const [name, report] of Object.entries(reports)) {
    it(`when it ${name}`, async () => {
      const unhandled = [];
      const listen = (error) => unhandled.push(error);
      process.on("unhandledRejection", listen);
      const world = await started(report);
      world.broken = new Error("no such luck");
      void world.change("B");
      await assert.rejects(world.lifecycle.ready("B"), /no such luck/);
      void world.change("C");
      await settle();
      world.runs[1].fail(new Error("ENOENT"));
      await assert.rejects(world.lifecycle.ready("C"), /ENOENT/);
      void world.change("D");
      await settle();
      world.runs[2].answer();
      assert.equal(await world.lifecycle.ready("D"), 3);
      await world.lifecycle.close();
      assert.deepEqual(world.shown.map((error) => error.message), ["no such luck", "ENOENT"]);
      await settle();
      process.off("unhandledRejection", listen);
      assert.deepEqual(unhandled, []);
    });
  }
});

it("measures the stop alone, without the start after it", async () => {
  const world = await started();
  world.runs[0].holds = true;
  void world.lifecycle.restart();
  await settle();
  await new Promise((resolve) => setTimeout(resolve, 60));
  world.runs[0].gone(true);
  await settle();
  const { stopMs } = world.lifecycle.state;
  assert.ok(stopMs >= 50 && stopMs < 2000, `${stopMs}`);
  await new Promise((resolve) => setTimeout(resolve, 60));
  world.runs[1].answer();
  await world.lifecycle.ready();
  assert.equal(world.lifecycle.state.stopMs, stopMs);
});

// ---------------------------------------------------------------------------------------------------------------------

const FAKE = fileURLToPath(new URL("fake.mjs", import.meta.url));
const directory = fs.mkdtempSync(path.join(os.tmpdir(), "typhoon-lifecycle-"));
after(() => fs.rmSync(directory, { recursive: true }));

function files() {
  const place = fs.mkdtempSync(path.join(directory, "case-"));
  const [log, release] = ["log", "release"].map((name) => path.join(place, name));
  fs.writeFileSync(log, "");
  return { log, release, read: () => fs.readFileSync(log, "utf8").split("\n").slice(0, -1) };
}

const fake = ({ log, release }, mode = "") =>
  spawn(process.execPath, [FAKE, log, release, mode], { stdio: ["pipe", "pipe", "inherit"] });

// The least that can be done with a process, as `Server` in src/extension.ts does it.
class RealRun {
  isUsable = true;
  constructor(child) {
    this.child = child;
    this.ready = new Promise((resolve, reject) => {
      this.giveUp = reject;
      child.stdout?.once("data", resolve);
    });
    this.process = new Process(child, (why) => this.retire(why));
  }
  get pid() {
    return this.child.pid;
  }
  retire(why = new Error("stopped")) {
    this.isUsable = false;
    this.giveUp(why);
  }
  stop() {
    this.retire();
    this.child.stdin?.end();
    const start = performance.now();
    return this.process.end(start + 5000, start + 6000);
  }
}

describe("with processes", () => {
  const real = (make) => {
    const world = { settings: "A", shown: [] };
    world.lifecycle = new Lifecycle(() => world.settings, make, (error) => world.shown.push(error));
    return world;
  };

  // Each generation of `log`: its lines by the number of the process, in the order of the starts.
  const generations = (lines) => {
    const pids = [...new Set(lines.map((line) => line.split(" ")[1]))];
    assert.deepEqual(lines, pids.flatMap((pid) => ["start", "bye", "exit"].map((what) => `${what} ${pid}`)));
    return pids.map(Number);
  };

  it("starts the next one only after the exit of the previous one", async () => {
    const place = files();
    const { lifecycle } = real(() => new RealRun(fake(place)));
    void lifecycle.restart();
    await lifecycle.ready();
    void lifecycle.restart();
    await eventually("the first one to be told", () => place.read().some((line) => line.startsWith("bye")));
    await settle();
    assert.equal(lifecycle.state.tries, 1, "it is still there");
    fs.writeFileSync(place.release, "");
    assert.equal(await lifecycle.ready(), 2);
    const second = lifecycle.state.pid;
    void lifecycle.restart();
    assert.equal(await lifecycle.ready(), 3);
    const third = lifecycle.state.pid;
    await lifecycle.close();
    assert.deepEqual(generations(place.read()).slice(1), [second, third]);
  });

  it("closes only when the process is gone, and starts none after that", async () => {
    const place = files();
    const { lifecycle } = real(() => new RealRun(fake(place)));
    void lifecycle.restart();
    await lifecycle.ready();
    const closed = lifecycle.close();
    await eventually("the process to be told", () => place.read().some((line) => line.startsWith("bye")));
    void lifecycle.restart();
    assert.ok(await isPending(closed));
    fs.writeFileSync(place.release, "");
    await closed;
    assert.equal(generations(place.read()).length, 1);
    assert.equal(lifecycle.state.tries, 1);
  });

  it("says that there is no such program, and recovers with other settings", async () => {
    const place = files();
    fs.writeFileSync(place.release, "");
    const world = real((settings) => new RealRun(settings === "A" ? fake(place) : spawn(settings, [])));
    const { lifecycle } = world;
    void lifecycle.restart();
    await lifecycle.ready();
    world.settings = path.join(directory, "nothing");
    void lifecycle.changed();
    for (let i = 0; i < 2; i++) await assert.rejects(lifecycle.ready(world.settings), { code: "ENOENT" });
    const { tries, gen, pid, isUsable } = lifecycle.state;
    assert.deepEqual({ tries, gen, pid, isUsable }, { tries: 2, gen: 2, pid: undefined, isUsable: false });
    assert.deepEqual(world.shown.map((error) => error.code), ["ENOENT"]);
    world.settings = "A";
    void lifecycle.changed();
    assert.equal(await lifecycle.ready("A"), 3);
    await lifecycle.close();
    assert.equal(generations(place.read()).length, 2);
  });
});

describe("Process", () => {
  // The process, and the signals that were sent to it.
  const watch = (child) => {
    const signals = [];
    const { kill } = child;
    child.kill = (signal) => {
      signals.push(signal);
      return kill.call(child, signal);
    };
    const gone = [];
    return { signals, gone, process: new Process(child, (why) => gone.push(why)) };
  };
  const soon = (softly, atMost) => [performance.now() + softly, performance.now() + atMost];

  it("sends no signal to one that ends by itself", async () => {
    const place = files();
    fs.writeFileSync(place.release, "");
    const child = fake(place);
    const { process: it, signals, gone } = watch(child);
    child.stdin.end();
    assert.equal(await it.end(...soon(DEADLINE, DEADLINE)), true);
    assert.deepEqual([signals, gone], [[], [undefined]]);
  });

  it("sends no signal to one that ended long ago", async () => {
    const child = spawn(process.execPath, ["-e", ""]);
    const { process: it, signals, gone } = watch(child);
    await eventually("the exit", () => it.isGone);
    assert.equal(await it.end(...soon(0, 0)), true);
    assert.deepEqual([signals, gone], [[], [undefined]]);
  });

  it("kills one that minds neither the end of its input nor SIGTERM", async () => {
    const place = files();
    const child = fake(place, "deaf");
    const { process: it, signals } = watch(child);
    await eventually("the start", () => place.read().length === 1);
    child.stdin.end();
    child.kill("SIGTERM");
    await eventually("the SIGTERM", () => place.read().length === 2);
    assert.equal(await it.end(...soon(100, DEADLINE)), true);
    assert.deepEqual(signals, ["SIGTERM", "SIGKILL"]);
    assert.equal(child.signalCode, "SIGKILL");
  });

  it("is gone at once when there is no such program", async () => {
    const { process: it, gone } = watch(spawn(path.join(directory, "nothing"), []));
    assert.equal(await it.end(...soon(DEADLINE, DEADLINE)), true);
    assert.deepEqual(gone.map((why) => why.code), ["ENOENT"]);
  });

  it("gives up when its time is over, and can be tried again", async () => {
    const place = files();
    const child = fake(place);
    await eventually("the start", () => place.read().length === 1);
    const { kill } = child;
    child.kill = () => true; // as if the system took its time
    const it = new Process(child);
    assert.equal(await it.end(...soon(10, 20)), false);
    child.kill = kill;
    assert.equal(await it.end(...soon(0, DEADLINE)), true);
  });
});
