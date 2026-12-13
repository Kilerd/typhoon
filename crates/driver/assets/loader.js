// The Typhoon wasm loader — the single source of truth for running a compiled
// Typhoon program, shared by `typhoon build --target wasm` (which embeds this
// file in the `<name>.js` it writes) and by the browser playground (where
// `web/build.sh` copies it to `web/pkg/loader.js`).
//
// A Typhoon wasm program is two modules (DESIGN section 6.2.1):
//
//   * `typhoon_rt.wasm`, the Typhoon runtime, which owns the linear memory and
//     exports the `ty_*` C ABI. It imports eight host functions from `env`
//     (`host_write`, `host_exit`, `host_read`, `host_open`, `host_close`,
//     `host_args_count`, `host_arg_len`, `host_arg_copy`).
//   * the program itself, which imports the runtime's `memory` and the `ty_*`
//     functions it calls, and exports `_start`.
//
// So: instantiate the runtime with the host functions, then instantiate the
// program with the runtime's exports, then call `_start`.
//
// This module is plain ES: no bundler, no dependencies, and nothing that only
// works in one of Node and the browser.

/** Exit code the runtime reports for a Typhoon panic (`ty_panic`). */
export const PANIC_EXIT_CODE = 101;

/** Exit code of a `main` that returned an `Err` (`ty_main_error`). */
export const MAIN_ERROR_EXIT_CODE = 1;

/** Exit code reported when the module traps instead of exiting. */
export const TRAP_EXIT_CODE = 134;

/** Error codes shared with `crates/runtime/src/io.rs` (RFC-0006 §4.9 #1). */
const HOST_ERR_NOT_FOUND = -1;
const HOST_ERR_PERMISSION_DENIED = -2;
const HOST_ERR_IS_A_DIRECTORY = -3;
const HOST_ERR_NOT_SUPPORTED = -4;
const HOST_ERR_OTHER = -5;

/** Maps a Node.js-style `error.code` to Typhoon's fixed host error code. */
function mapHostError(error) {
  const code = error && typeof error.code === "string" ? error.code : "";
  switch (code) {
    case "ENOENT":
    case "ENOTDIR":
      return HOST_ERR_NOT_FOUND;
    case "EACCES":
    case "EPERM":
      return HOST_ERR_PERMISSION_DENIED;
    case "EISDIR":
      return HOST_ERR_IS_A_DIRECTORY;
    default:
      return HOST_ERR_OTHER;
  }
}

/**
 * Thrown by `host_exit` to unwind out of wasm. `_start` never returns
 * normally: the runtime always finishes through `ty_rt_exit`.
 */
class ExitSignal extends Error {
  constructor(code) {
    super(`typhoon: exit ${code}`);
    this.name = "ExitSignal";
    this.code = code;
  }
}

/**
 * Buffers bytes written by the program and hands complete text to a callback.
 *
 * The runtime flushes on a fixed byte budget, so a multi-byte UTF-8 sequence
 * can be split across two writes; a streaming decoder stitches them back
 * together. `ignoreBOM: true` preserves a leading U+FEFF (RFC-0006 §4.9 #3).
 */
class OutputStream {
  constructor(sink) {
    this.sink = sink;
    this.decoder = new TextDecoder("utf-8", { ignoreBOM: true });
  }

  write(bytes) {
    if (!this.sink) {
      return;
    }
    const text = this.decoder.decode(bytes, { stream: true });
    if (text.length > 0) {
      this.sink(text);
    }
  }

  finish() {
    if (!this.sink) {
      return;
    }
    const text = this.decoder.decode();
    if (text.length > 0) {
      this.sink(text);
    }
  }
}

/** Compiles `source`, which may be bytes, a module or a promise for either. */
async function toModule(source) {
  const resolved = await source;
  if (resolved instanceof WebAssembly.Module) {
    return resolved;
  }
  if (typeof Response !== "undefined" && resolved instanceof Response) {
    return await WebAssembly.compileStreaming(resolved);
  }
  return await WebAssembly.compile(resolved);
}

/**
 * Runs one compiled Typhoon program.
 *
 * @param {object} options
 * @param {BufferSource|WebAssembly.Module|Promise} options.runtime
 *        `typhoon_rt.wasm`.
 * @param {BufferSource|WebAssembly.Module|Promise} options.program
 *        the compiled `.ty` file.
 * @param {(text: string) => void} [options.stdout] receives standard output.
 * @param {(text: string) => void} [options.stderr] receives standard error,
 *        which is where a panic message and the `error:` line of a `main`
 *        that returned an `Err` go.
 * @param {string[]} [options.args] command-line arguments after the program name.
 * @param {Uint8Array|string|((buffer: Uint8Array) => number)} [options.stdin]
 *        standard input bytes, text, or a synchronous reader returning bytes read.
 * @param {(path: string) => Uint8Array} [options.readFile] reads a whole file
 *        by path, throwing an error with a Node.js-style `code` on failure;
 *        when absent, `host_open` returns `not supported on this host` (`-4`).
 * @returns {Promise<{exitCode: number, trapped: boolean}>} the program's exit
 *          code: 0 normally, 1 when `main` returned an `Err`, 101 for a
 *          panic, 134 if the module trapped.
 */
export async function runTyphoon(options) {
  const { runtime, program } = options;
  const stdout = new OutputStream(options.stdout);
  const stderr = new OutputStream(options.stderr);
  const encoder = new TextEncoder();
  const pathDecoder = new TextDecoder("utf-8", { ignoreBOM: true });

  const encodedArgs = Array.isArray(options.args)
    ? options.args.map((arg) => encoder.encode(String(arg)))
    : [];

  const stdinReader = typeof options.stdin === "function" ? options.stdin : null;
  let stdinBytes = new Uint8Array(0);
  if (stdinReader === null) {
    if (options.stdin instanceof Uint8Array) {
      stdinBytes = options.stdin;
    } else if (typeof options.stdin === "string") {
      stdinBytes = encoder.encode(options.stdin);
    }
  }
  let stdinPos = 0;

  const readFile = typeof options.readFile === "function" ? options.readFile : null;
  const openFiles = new Map();
  let nextFd = 3;

  const [runtimeModule, programModule] = await Promise.all([
    toModule(runtime),
    toModule(program),
  ]);

  let memory = null;
  // Guest addresses and lengths are wasm `i32`s, which JS receives signed:
  // `>>> 0` reads them as the unsigned values they are, so that memory above
  // 2 GiB is addressed correctly.
  const guestBytes = (ptr, len) => new Uint8Array(memory.buffer, ptr >>> 0, len >>> 0);
  const env = {
    host_write(fd, ptr, len) {
      if (len === 0 || memory === null) {
        return;
      }
      const bytes = guestBytes(ptr, len);
      // A copy, because the view dies with the next `memory.grow`.
      const copy = bytes.slice();
      if (fd === 2) {
        stderr.write(copy);
      } else {
        stdout.write(copy);
      }
    },
    host_exit(code) {
      throw new ExitSignal(code);
    },
    host_read(fd, ptr, len) {
      if (len === 0 || memory === null) {
        return 0;
      }
      const view = guestBytes(ptr, len);
      if (fd === 0) {
        if (stdinReader !== null) {
          try {
            return stdinReader(view);
          } catch (error) {
            return mapHostError(error);
          }
        }
        if (stdinPos >= stdinBytes.length) {
          return 0;
        }
        const n = Math.min(view.length, stdinBytes.length - stdinPos);
        view.set(stdinBytes.subarray(stdinPos, stdinPos + n));
        stdinPos += n;
        return n;
      }
      const entry = openFiles.get(fd);
      if (!entry) {
        return HOST_ERR_OTHER;
      }
      if (entry.pos >= entry.data.length) {
        return 0;
      }
      const n = Math.min(view.length, entry.data.length - entry.pos);
      view.set(entry.data.subarray(entry.pos, entry.pos + n));
      entry.pos += n;
      return n;
    },
    host_open(ptr, len) {
      if (readFile === null) {
        return HOST_ERR_NOT_SUPPORTED;
      }
      if (memory === null) {
        return HOST_ERR_OTHER;
      }
      const pathBytes = guestBytes(ptr, len);
      const path = pathDecoder.decode(pathBytes);
      try {
        const raw = readFile(path);
        const data = raw instanceof Uint8Array ? raw : new Uint8Array(raw);
        const fd = nextFd++;
        openFiles.set(fd, { data, pos: 0 });
        return fd;
      } catch (error) {
        return mapHostError(error);
      }
    },
    host_close(fd) {
      openFiles.delete(fd);
    },
    host_args_count() {
      return encodedArgs.length;
    },
    host_arg_len(i) {
      if (i < 0 || i >= encodedArgs.length) {
        return 0;
      }
      return encodedArgs[i].length;
    },
    host_arg_copy(i, ptr) {
      if (memory === null || i < 0 || i >= encodedArgs.length) {
        return;
      }
      const arg = encodedArgs[i];
      if (arg.length > 0) {
        guestBytes(ptr, arg.length).set(arg);
      }
    },
  };

  const runtimeInstance = await WebAssembly.instantiate(runtimeModule, { env });
  const exports = runtimeInstance.exports;
  memory = exports.memory;
  if (!memory) {
    throw new Error("typhoon: the runtime module does not export its memory");
  }

  // The program imports exactly the `ty_*` functions it calls, so hand it
  // everything the runtime exports and let the engine pick.
  const programInstance = await WebAssembly.instantiate(programModule, {
    env: exports,
  });
  const start = programInstance.exports._start;
  if (typeof start !== "function") {
    throw new Error("typhoon: the program does not export _start");
  }

  let exitCode = 0;
  let trapped = false;
  try {
    start();
  } catch (error) {
    if (error instanceof ExitSignal) {
      exitCode = error.code;
    } else {
      // Anything that is not our exit signal ended the program the hard way.
      // `WebAssembly.RuntimeError` covers `unreachable` and out-of-bounds
      // accesses, but not everything: V8 reports running out of stack — which
      // a deeply recursive Typhoon program can do, since the wasm stack is much
      // smaller than a native one — as a plain `RangeError`, and other engines
      // spell it differently again. Report them all the same way rather than
      // letting one escape and take the page (or the Node process) down.
      trapped = true;
      exitCode = TRAP_EXIT_CODE;
      const message = error && error.message ? error.message : String(error);
      stderr.write(encoder.encode(`trap: ${message}\n`));
    }
  } finally {
    openFiles.clear();
    stdout.finish();
    stderr.finish();
  }

  return { exitCode, trapped };
}

/**
 * Reads a `.wasm` file, in Node and in the browser alike.
 *
 * `fetch` cannot read `file:` URLs under Node, so Node goes through `fs`; the
 * dynamic import keeps the browser from ever seeing `node:fs/promises`.
 */
export async function loadWasm(url) {
  if (typeof process !== "undefined" && process.versions && process.versions.node) {
    const { readFile } = await import("node:fs/promises");
    const bytes = await readFile(url);
    return new Uint8Array(bytes);
  }
  const response = await fetch(url);
  if (!response.ok) {
    throw new Error(`typhoon: cannot fetch ${url}: ${response.status}`);
  }
  return await WebAssembly.compileStreaming(response);
}
