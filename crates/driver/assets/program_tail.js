/**
 * Runs the program and resolves to its exit code.
 *
 * @param {object} [options]
 * @param {(text: string) => void} [options.stdout]
 * @param {(text: string) => void} [options.stderr]
 * @param {(bytes: Uint8Array) => void} [options.stdoutBytes]
 * @param {(bytes: Uint8Array) => void} [options.stderrBytes]
 * @param {string[]} [options.args]
 * @param {Record<string, string>} [options.env]
 * @param {Uint8Array|string|((buffer: Uint8Array) => number)} [options.stdin]
 * @param {(path: string) => Uint8Array} [options.readFile]
 * @param {(path: string, bytes: Uint8Array) => void} [options.writeFile]
 * @param {(path: string) => Uint8Array[]} [options.listDir]
 * @param {(path: string) => ("file"|"dir"|"other")} [options.stat]
 */
export async function run(options = {}) {
  const isNode =
    typeof process !== "undefined" && process.versions && process.versions.node;
  const nodeFs = isNode ? await import("node:fs") : null;
  const args = options.args ?? (isNode ? process.argv.slice(2) : []);
  const env = options.env !== undefined ? options.env : isNode ? process.env : {};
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
  const writeFile =
    options.writeFile !== undefined
      ? options.writeFile
      : nodeFs
        ? (path, bytes) => writeFileSyncChecked(nodeFs, path, bytes)
        : undefined;
  const listDir =
    options.listDir !== undefined
      ? options.listDir
      : nodeFs
        ? (path) => nodeFs.readdirSync(path, { encoding: "buffer" })
        : undefined;
  const stat =
    options.stat !== undefined
      ? options.stat
      : nodeFs
        ? (path) => {
            const st = nodeFs.statSync(path);
            if (st.isFile()) {
              return "file";
            }
            if (st.isDirectory()) {
              return "dir";
            }
            return "other";
          }
        : undefined;
  const runOptions = {
    args,
    env,
    stdin,
    readFile,
    writeFile,
    listDir,
    stat,
  };
  if (options.stdoutBytes !== undefined) {
    runOptions.stdoutBytes = options.stdoutBytes;
  } else if (options.stdout !== undefined) {
    runOptions.stdout = options.stdout;
  } else if (nodeFs) {
    runOptions.stdoutBytes = (bytes) => writeStandardBytes(nodeFs, 1, bytes);
  } else {
    runOptions.stdout = (text) => console.log(text.replace(/\n$/, ""));
  }
  if (options.stderrBytes !== undefined) {
    runOptions.stderrBytes = options.stderrBytes;
  } else if (options.stderr !== undefined) {
    runOptions.stderr = options.stderr;
  } else if (nodeFs) {
    runOptions.stderrBytes = (bytes) => writeStandardBytes(nodeFs, 2, bytes);
  } else {
    runOptions.stderr = (text) => console.error(text.replace(/\n$/, ""));
  }

  const [runtime, program] = await Promise.all([
    loadWasm(runtimeUrl),
    loadWasm(programUrl),
  ]);
  const result = await runTyphoon({
    runtime,
    program,
    ...runOptions,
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

// Opens, writes every byte, and closes a file in RFC-0010 §4.8 #6 error order:
// open error ends immediately; write error closes and ignores close error;
// close error is reported when writing succeeded.
function writeFileSyncChecked(nodeFs, path, bytes) {
  const fd = nodeFs.openSync(path, "w");
  let writeErr = null;
  try {
    let offset = 0;
    while (offset < bytes.length) {
      try {
        const written = nodeFs.writeSync(fd, bytes, offset, bytes.length - offset);
        if (written <= 0) {
          throw new Error("short write");
        }
        offset += written;
      } catch (err) {
        if (err && err.code === "EINTR") {
          continue;
        }
        throw err;
      }
    }
  } catch (err) {
    writeErr = err;
  }
  try {
    nodeFs.closeSync(fd);
  } catch (closeErr) {
    if (writeErr === null) {
      throw closeErr;
    }
  }
  if (writeErr !== null) {
    throw writeErr;
  }
}

// Writes raw bytes to descriptor 1 or 2 under the policy of RFC-0010 §4.2 #9
// and §4.13 #6: loops on short writes, retries immediately on EINTR, waits on
// EAGAIN with Atomics.wait, rethrows EPIPE so the loader exits with 141, and
// discards the rest of the request on any other error or a 0-byte write.
function writeStandardBytes(nodeFs, fd, bytes) {
  let offset = 0;
  while (offset < bytes.length) {
    try {
      const written = nodeFs.writeSync(fd, bytes, offset, bytes.length - offset);
      if (written <= 0) {
        return;
      }
      offset += written;
    } catch (err) {
      if (err && err.code === "EINTR") {
        continue;
      }
      if (err && err.code === "EAGAIN") {
        pauseForRetry();
        continue;
      }
      if (err && err.code === "EPIPE") {
        throw err;
      }
      return;
    }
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
