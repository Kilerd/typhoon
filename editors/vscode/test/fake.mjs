// A small process that writes down what happens to it: node fake.mjs LOG RELEASE [MODE]
//
// LOG gets a line `start PID` when it runs, `told PID` when it reads something, `bye PID` when its input ends and
// `exit PID` when it leaves. For that it waits until the file RELEASE exists, so the test decides how long a process
// that was told to go is still there.
//
//   (none)   says `ready` on its output
//   refuse   says `no`
//   mute     says nothing
//   hang     says `ready`, and closes its output when it gets SIGUSR2
//   heir     says `ready`; at SIGUSR2 it leaves, and a child of it keeps the output open
//   deaf     says `ready` and minds neither the end of its input nor SIGTERM
import { spawn } from "node:child_process";
import fs from "node:fs";

const [log, release, mode = ""] = process.argv.slice(2);
const note = (what) => fs.appendFileSync(log, `${what} ${process.pid}\n`);

const leave = () => {
  note("exit");
  process.exit(0);
};

process.stdin.on("data", () => note("told"));
if (mode === "deaf") {
  process.on("SIGTERM", () => note("term"));
  setInterval(() => undefined, 1000);
} else {
  process.stdin.on("end", () => {
    note("bye");
    const look = () => (fs.existsSync(release) ? leave() : setTimeout(look, 5));
    look();
  });
}
process.on("SIGUSR2", () => {
  if (mode === "hang") fs.closeSync(1);
  if (mode === "heir") {
    // It outlives this process for as long as the test looks.
    const heir = spawn("sleep", ["2"], { stdio: ["ignore", "inherit", "ignore"], detached: true });
    heir.once("spawn", leave);
  }
});

note("start");
if (mode !== "mute") fs.writeSync(1, mode === "refuse" ? "no\n" : "ready\n");
