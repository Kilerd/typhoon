// Stopping and starting the language server. The one thing to keep: the next process is started only after the
// previous one that the extension started is known to be gone. Nothing here imports `vscode`, so that it can be tested
// in Node. All times are those of the monotonic `performance.now()`.
import type { ChildProcess } from "node:child_process";

// Waits for `done`, but not after `when`.
export async function until(done: Promise<unknown>, when: number): Promise<void> {
  let timer: NodeJS.Timeout | undefined;
  const late = new Promise((resolve) => {
    timer = setTimeout(resolve, Math.max(0, when - performance.now()));
  });
  await Promise.race([done, late]).finally(() => clearTimeout(timer));
}

// The one process that the extension started itself. Its `exit` is the proof that it is gone: until then nobody else
// can get its number, and after it no signal is sent any more.
export class Process {
  isGone = false;
  private readonly gone: Promise<void>;

  // `onGone` is called once, inside the event: the process has ended, or never came to be. The latter has only an
  // `error` and no `exit`, and comes with the reason.
  constructor(private readonly child: ChildProcess, onGone: (why?: Error) => void = () => undefined) {
    this.gone = new Promise((resolve) => {
      const done = (why?: Error) => {
        this.isGone = true;
        onGone(why);
        resolve();
      };
      child.once("exit", () => done());
      child.on("error", (error) => {
        if (child.pid === undefined) done(error);
      });
    });
  }

  // Waits for the end until `softly`, then kills the process, and waits until `atMost`. Whether it is gone.
  async end(softly: number, atMost: number): Promise<boolean> {
    await until(this.gone, softly);
    if (!this.isGone) this.child.kill("SIGKILL");
    await until(this.gone, atMost);
    return this.isGone;
  }
}

// One generation of the server.
export interface Run {
  // The capabilities are exchanged. Fails when the server does not start, loses its connection or is stopped.
  readonly ready: Promise<void>;
  // False once it failed to start, lost its connection, ended or began to stop, and never true again.
  readonly isUsable: boolean;
  // Only when there is a process.
  readonly pid: number | undefined;
  // Never throws, and ends within 4 seconds: true only when the process is known to be gone. May be called again.
  stop(): Promise<boolean>;
}

// A request to start the server, and what became of it. That is written once, and no later request changes it.
interface Ask {
  readonly settings: string; // read when the request was made
  done: Promise<void>; // its turn has come and is over
  failure?: { error: unknown }; // the previous process did not end, or `make` threw
  up?: { run: Run; gen: number }; // what was started, and which generation that is
}

export class Lifecycle {
  private run: Run | undefined; // the one that is not known to be gone
  private live: Run | undefined; // the one started last, until it begins to stop
  private last: Promise<void> = Promise.resolve(); // every stop and start waits in this one chain
  private ask: Ask = { settings: "", done: this.last }; // the last request
  private queued = false; // a restart in the chain has not begun yet
  private closing = false; // never false again
  private tries = 0; // calls of `make`, those that threw included
  private gen = 0; // what `make` returned, with a process or without
  private stopMs = 0; // how long the last stop took
  private tell: (ask: Ask) => void = () => undefined;
  // The next notification, command or close, with the request that was the last one then.
  private news = new Promise<Ask>((resolve) => {
    this.tell = resolve;
  });

  constructor(
    private readonly read: () => string, // the settings of this moment, as JSON
    private readonly make: (settings: string) => Run,
    private readonly report: (error: unknown) => unknown, // tells the user; what it returns does not matter
  ) {}

  // The settings may have changed. The notification can be late, and several can be about the same settings: what has
  // been asked for already is not started again.
  changed(): Promise<void> {
    if (this.read() !== this.ask.settings) return this.restart();
    this.announce();
    return this.last;
  }

  restart(): Promise<void> {
    if (this.closing) return this.last;
    const ask: Ask = (this.ask = { settings: this.read(), done: this.last });
    // Of several restarts in a row only one is done, with the last settings.
    if (!this.queued) {
      this.queued = true;
      void this.enqueue(() => this.replace());
    }
    ask.done = this.last;
    this.announce();
    return this.last;
  }

  close(): Promise<void> {
    this.closing = true;
    this.announce();
    return this.enqueue(() => this.end());
  }

  get state() {
    const { tries, gen, live, stopMs } = this;
    return { tries, gen, pid: live?.pid, isUsable: live?.isUsable ?? false, stopMs };
  }

  // The number of the generation that was asked for last, once it can be used, or the reason why it did not start.
  // Without `settings`, a request that comes in between is waited for instead. With them, one request is meant, the one
  // for these settings: it is followed until it has succeeded, failed or been replaced.
  async ready(settings?: string): Promise<number> {
    if (settings !== undefined) return this.follow(await this.claim(settings));
    for (;;) {
      const ask = this.ask;
      try {
        return await this.follow(ask);
      } catch (error) {
        if (ask === this.ask) throw error;
      }
    }
  }

  // The request for `settings`. When there is none yet, the next notification or command brings it, and only the next
  // one: if that read something else, these settings are out of date.
  private async claim(settings: string): Promise<Ask> {
    let ask = this.ask;
    if (ask.settings !== settings && !this.closing && this.read() === settings) ask = await this.news;
    if (ask.settings !== settings) throw new Error("these settings are not in force");
    return ask;
  }

  private async follow(ask: Ask): Promise<number> {
    try {
      await ask.done;
      if (ask.failure) throw ask.failure.error;
      if (!ask.up) throw new Error("no server was started");
      await ask.up.run.ready; // fails when it is stopped too, so a replaced one does not keep anybody waiting
      if (!ask.up.run.isUsable) throw new Error("the server has stopped");
    } catch (error) {
      if (ask === this.ask || ask.failure) throw error;
    }
    if (ask !== this.ask || !ask.up) throw new Error("a later request took the place of this one");
    return ask.up.gen;
  }

  private async replace(): Promise<void> {
    this.queued = false;
    const ask = this.ask;
    try {
      await this.end();
      if (this.closing || this.queued) return; // closed, or asked again while the previous one was stopping
      this.tries++;
      const run = (this.run = this.live = this.make(ask.settings));
      ask.up = { run, gen: ++this.gen };
      // The chain does not wait for it: a program that never answers could not be replaced then.
      run.ready.catch((error) => {
        if (this.live === run) this.show(error);
      });
    } catch (error) {
      ask.failure = { error };
      throw error;
    }
  }

  private async end(): Promise<void> {
    this.live = undefined;
    if (!this.run) return;
    const start = performance.now();
    const isGone = await this.run.stop();
    this.stopMs = performance.now() - start;
    if (!isGone) throw new Error("the previous server is still running");
    this.run = undefined;
  }

  private announce(): void {
    this.tell(this.ask);
    this.news = new Promise((resolve) => {
      this.tell = resolve;
    });
  }

  // Only a shout: a message may stay open for ever, throw or be refused, and none of that may hold up the chain.
  private show(error: unknown): void {
    try {
      Promise.resolve(this.report(error)).catch(() => undefined);
    } catch {
      // The message itself is broken.
    }
  }

  // One failure does not break the chain.
  private enqueue(job: () => Promise<void>): Promise<void> {
    return (this.last = this.last.then(job).catch((error) => {
      this.show(error);
    }));
  }
}
