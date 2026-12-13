/**
 * Runs the program and resolves to its exit code.
 *
 * @param {object} [options]
 * @param {(text: string) => void} [options.stdout]
 * @param {(text: string) => void} [options.stderr]
 * @param {string[]} [options.args]
 * @param {Uint8Array|string|((buffer: Uint8Array) => number)} [options.stdin]
 * @param {(path: string) => Uint8Array} [options.readFile]
 */
export async function run(options = {}) {
  const isNode =
    typeof process !== "undefined" && process.versions && process.versions.node;
  const nodeFs = isNode ? await import("node:fs") : null;
  const stdout = options.stdout ?? ((text) => writeStandard(nodeFs, 1, text));
  const stderr = options.stderr ?? ((text) => writeStandard(nodeFs, 2, text));
  const args = options.args ?? (isNode ? process.argv.slice(2) : []);
  const stdin =
    options.stdin !== undefined
      ? options.stdin
      : nodeFs
        ? (buf) => readStdinSync(nodeFs.readSync, buf)
        : new Uint8Array(0);
  const readFile =
    options.readFile !== undefined
      ? options.readFile
      : nodeFs
        ? (path) => nodeFs.readFileSync(path)
        : undefined;
  const [runtime, program] = await Promise.all([
    loadWasm(runtimeUrl),
    loadWasm(programUrl),
  ]);
  const result = await runTyphoon({
    runtime,
    program,
    stdout,
    stderr,
    args,
    stdin,
    readFile,
  });
  return result.exitCode;
}

// `Atomics.wait` is the one synchronous sleep available to Node.js code.
const EAGAIN_WAIT_BUF =
  typeof SharedArrayBuffer !== "undefined" ? new Int32Array(new SharedArrayBuffer(4)) : null;

function pauseForRetry() {
  if (EAGAIN_WAIT_BUF !== null) {
    Atomics.wait(EAGAIN_WAIT_BUF, 0, 0, 1);
  }
}

// Reads standard input synchronously. A descriptor in non-blocking mode
// reports `EAGAIN` until data arrives, so the read is retried after a
// short pause; a closed descriptor (`EBADF`) and Windows' `EOF` end the
// input, as they do for the native binary.
function readStdinSync(readSync, buf) {
  while (true) {
    try {
      return readSync(0, buf, 0, buf.length, null);
    } catch (err) {
      if (err && (err.code === "EAGAIN" || err.code === "EINTR")) {
        pauseForRetry();
        continue;
      }
      if (err && (err.code === "EOF" || err.code === "EBADF")) {
        return 0;
      }
      throw err;
    }
  }
}

function writeStandard(nodeFs, fd, text) {
  if (nodeFs) {
    const bytes = Buffer.from(text, "utf8");
    let offset = 0;
    while (offset < bytes.length) {
      try {
        offset += nodeFs.writeSync(fd, bytes, offset, bytes.length - offset);
      } catch (err) {
        if (err && (err.code === "EAGAIN" || err.code === "EINTR")) {
          pauseForRetry();
          continue;
        }
        throw err;
      }
    }
  } else {
    (fd === 2 ? console.error : console.log)(text.replace(/\n$/, ""));
  }
}

// Running this file with `node` runs the program and exits with its status.
if (typeof process !== "undefined" && process.versions && process.versions.node) {
  const { fileURLToPath } = await import("node:url");
  const { realpathSync } = await import("node:fs");
  // Compare real paths: Node resolves `import.meta.url` through symlinks
  // (macOS `/tmp` is `/private/tmp`) while `process.argv[1]` is as typed.
  const self = realpathSync(fileURLToPath(import.meta.url));
  const entry = process.argv[1] ? realpathSync(process.argv[1]) : "";
  if (entry === self) {
    process.exitCode = await run();
  }
}
