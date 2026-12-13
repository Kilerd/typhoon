// The Typhoon wasm loader — the single source of truth for running a compiled
// Typhoon program, shared by `typhoon build --target wasm` (which embeds this
// file in the `<name>.js` it writes) and by the browser playground (where
// `web/build.sh` copies it to `web/pkg/loader.js`).
//
// A Typhoon wasm program is two modules (DESIGN section 6.2.1):
//
//   * `typhoon_rt.wasm`, the Typhoon runtime, which owns the linear memory and
//     exports the `ty_*` C ABI. It imports 14 host functions from `env`
//     (`host_write`, `host_exit`, `host_read`, `host_open`, `host_close`,
//     `host_args_count`, `host_arg_len`, `host_arg_copy`, `host_env_get`,
//     `host_clock`, `host_write_file`, `host_list_dir`, `host_stat`,
//     `host_take`).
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

/** Exit code reported when a write to a standard stream meets EPIPE. */
export const PIPE_EXIT_CODE = 141;

/** Error codes shared with `crates/runtime/src/io.rs` (RFC-0006 §4.9 #1). */
const HOST_ERR_NOT_FOUND = -1;
const HOST_ERR_PERMISSION_DENIED = -2;
const HOST_ERR_IS_A_DIRECTORY = -3;
const HOST_ERR_NOT_SUPPORTED = -4;
const HOST_ERR_OTHER = -5;
const HOST_ERR_TOO_LONG = -6;

/** Maximum byte length reportable via a signed 32-bit host return value. */
const MAX_HOST_RESULT_LEN = 0x7fff_ffff;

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
 * Thrown by `host_exit` or a broken standard stream pipe to unwind out of wasm.
 * `_start` never returns normally: the runtime always finishes through
 * `ty_rt_exit`.
 */
class ExitSignal extends Error {
  constructor(code, reason = null) {
    super(`typhoon: exit ${code}`);
    this.name = "ExitSignal";
    this.code = code;
    this.reason = reason;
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
  constructor(textSink, bytesSink) {
    this.textSink = typeof textSink === "function" ? textSink : null;
    this.bytesSink = typeof bytesSink === "function" ? bytesSink : null;
    this.decoder = this.bytesSink ? null : new TextDecoder("utf-8", { ignoreBOM: true });
  }

  write(bytes) {
    if (this.bytesSink !== null) {
      try {
        this.bytesSink(bytes);
      } catch (error) {
        if (error && error.code === "EPIPE") {
          throw new ExitSignal(PIPE_EXIT_CODE, "pipe");
        }
        // Any other error is a failed write, ignored per RFC-0010 §4.2 #9, §4.13 #5.
      }
      return;
    }
    if (this.textSink === null) {
      return;
    }
    const text = this.decoder.decode(bytes, { stream: true });
    if (text.length > 0) {
      this.textSink(text);
    }
  }

  finish() {
    if (this.bytesSink !== null || this.textSink === null) {
      return;
    }
    const text = this.decoder.decode();
    if (text.length > 0) {
      this.textSink(text);
    }
  }
}

/** Maps `ty_rt_exit_reason()` integer codes to loader reason strings. */
function decodeExitReason(code) {
  switch (code) {
    case 0:
      return "return";
    case 1:
      return "exit";
    case 2:
      return "error";
    case 3:
      return "panic";
    default:
      return "exit";
  }
}

/** Reads the host wall clock (0) or monotonic clock (1) in nanoseconds. */
function readHostClock(clock) {
  if (clock === 0) {
    return BigInt(Date.now()) * 1000000n;
  }
  if (
    typeof process !== "undefined" &&
    process.hrtime &&
    typeof process.hrtime.bigint === "function"
  ) {
    return process.hrtime.bigint();
  }
  return BigInt(Math.floor(performance.now() * 1000000));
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
 * @param {(text: string) => void} [options.stdout] receives decoded standard output.
 * @param {(text: string) => void} [options.stderr] receives decoded standard error.
 * @param {(bytes: Uint8Array) => void} [options.stdoutBytes] receives raw
 *        standard output bytes; replaces `stdout` when provided.
 * @param {(bytes: Uint8Array) => void} [options.stderrBytes] receives raw
 *        standard error bytes; replaces `stderr` when provided.
 * @param {string[]} [options.args] command-line arguments after the program name.
 * @param {Record<string, string>} [options.env] environment variables (own
 *        properties only; default empty).
 * @param {Uint8Array|string|((buffer: Uint8Array) => number)} [options.stdin]
 *        standard input bytes, text, or a synchronous reader returning bytes read.
 * @param {(path: string) => Uint8Array} [options.readFile] reads a whole file
 *        by path, throwing an error with a Node.js-style `code` on failure;
 *        when absent, `host_open` returns `not supported on this host` (`-4`).
 * @param {(path: string, bytes: Uint8Array) => void} [options.writeFile]
 *        creates or truncates a file and writes `bytes`, throwing an error with
 *        a Node.js-style `code` on failure; when absent, `host_write_file`
 *        returns `-4`.
 * @param {(path: string) => Uint8Array[]} [options.listDir] lists directory
 *        entry names as raw `Uint8Array`s, throwing an error with a Node.js-style
 *        `code` on failure; when absent, `host_list_dir` returns `-4`.
 * @param {(path: string) => ("file"|"dir"|"other")} [options.stat] queries a
 *        path's type (following symlinks), throwing an error with a Node.js-style
 *        `code` on failure; when absent, `host_stat` returns `-4`.
 * @returns {Promise<{exitCode: number, trapped: boolean, exitReason: string}>}
 */
export async function runTyphoon(options) {
  const { runtime, program } = options;
  const stdout = new OutputStream(options.stdout, options.stdoutBytes);
  const stderr = new OutputStream(options.stderr, options.stderrBytes);
  const encoder = new TextEncoder();
  const pathDecoder = new TextDecoder("utf-8", { ignoreBOM: true });

  const encodedArgs = Array.isArray(options.args)
    ? options.args.map((arg) => encoder.encode(String(arg)))
    : [];
  const envVars = options.env && typeof options.env === "object" ? options.env : null;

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
  const writeFile = typeof options.writeFile === "function" ? options.writeFile : null;
  const listDir = typeof options.listDir === "function" ? options.listDir : null;
  const stat = typeof options.stat === "function" ? options.stat : null;
  const openFiles = new Map();
  let nextFd = 3;
  let pendingResult = null;

  const [runtimeModule, programModule] = await Promise.all([
    toModule(runtime),
    toModule(program),
  ]);

  let memory = null;
  // Guest addresses and lengths are wasm `i32`s, which JS receives signed:
  // `>>> 0` reads them as unsigned 32-bit values, and JS doubles represent
  // `offset + size` (at most 2^33 - 2) without overflow (RFC-0010 §4.13 #1).
  const guestBytes = (ptr, len) => {
    const offset = ptr >>> 0;
    const size = len >>> 0;
    if (memory === null || offset + size > memory.buffer.byteLength) {
      throw new RangeError(
        `typhoon: out of bounds guest memory access (${offset}..${offset + size})`,
      );
    }
    return new Uint8Array(memory.buffer, offset, size);
  };

  const env = {
    host_write(fd, ptr, len) {
      const size = len >>> 0;
      if (size === 0 || memory === null) {
        return;
      }
      const bytes = guestBytes(ptr, size);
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
      const size = len >>> 0;
      if (size === 0 || memory === null) {
        return 0;
      }
      const view = guestBytes(ptr, size);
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
    host_env_get(ptr, len) {
      const nameBytes = guestBytes(ptr, len);
      if (envVars === null) {
        return HOST_ERR_NOT_FOUND;
      }
      const name = pathDecoder.decode(nameBytes);
      if (!Object.prototype.hasOwnProperty.call(envVars, name)) {
        return HOST_ERR_NOT_FOUND;
      }
      const value = envVars[name];
      if (typeof value !== "string") {
        return HOST_ERR_NOT_FOUND;
      }
      const encoded = encoder.encode(value);
      if (encoded.length > MAX_HOST_RESULT_LEN) {
        pendingResult = null;
        return HOST_ERR_TOO_LONG;
      }
      pendingResult = encoded;
      return encoded.length;
    },
    host_clock(clock) {
      return readHostClock(clock);
    },
    host_write_file(pathPtr, pathLen, dataPtr, dataLen) {
      if (writeFile === null) {
        return HOST_ERR_NOT_SUPPORTED;
      }
      if (memory === null) {
        return HOST_ERR_OTHER;
      }
      const path = pathDecoder.decode(guestBytes(pathPtr, pathLen));
      const data = guestBytes(dataPtr, dataLen).slice();
      try {
        writeFile(path, data);
        return 0;
      } catch (error) {
        return mapHostError(error);
      }
    },
    host_list_dir(ptr, len) {
      if (listDir === null) {
        return HOST_ERR_NOT_SUPPORTED;
      }
      if (memory === null) {
        return HOST_ERR_OTHER;
      }
      const path = pathDecoder.decode(guestBytes(ptr, len));
      try {
        const entries = listDir(path);
        let total = 0;
        const normalized = [];
        for (const entry of entries) {
          const bytes =
            entry instanceof Uint8Array
              ? entry
              : typeof entry === "string"
                ? encoder.encode(entry)
                : new Uint8Array(entry);
          total += bytes.length + 1;
          if (total > MAX_HOST_RESULT_LEN) {
            pendingResult = null;
            return HOST_ERR_TOO_LONG;
          }
          normalized.push(bytes);
        }
        const packed = new Uint8Array(total);
        let offset = 0;
        for (const bytes of normalized) {
          packed.set(bytes, offset);
          offset += bytes.length;
          packed[offset++] = 0;
        }
        pendingResult = packed;
        return packed.length;
      } catch (error) {
        return mapHostError(error);
      }
    },
    host_stat(ptr, len) {
      if (stat === null) {
        return HOST_ERR_NOT_SUPPORTED;
      }
      if (memory === null) {
        return HOST_ERR_OTHER;
      }
      const path = pathDecoder.decode(guestBytes(ptr, len));
      try {
        const kind = stat(path);
        if (kind === "file") {
          return 1;
        }
        if (kind === "dir") {
          return 2;
        }
        if (kind === "other") {
          return 3;
        }
        return HOST_ERR_OTHER;
      } catch (error) {
        return mapHostError(error);
      }
    },
    host_take(ptr) {
      if (pendingResult === null) {
        throw new Error("typhoon: host_take called with no pending result");
      }
      const data = pendingResult;
      pendingResult = null;
      const view = guestBytes(ptr, data.length);
      if (data.length > 0) {
        view.set(data);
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
  let exitReason = "return";
  try {
    start();
  } catch (error) {
    if (error instanceof ExitSignal) {
      exitCode = error.code;
      if (error.reason === "pipe") {
        exitReason = "pipe";
      } else if (typeof exports.ty_rt_exit_reason === "function") {
        exitReason = decodeExitReason(exports.ty_rt_exit_reason());
      } else {
        exitReason = "exit";
      }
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
      exitReason = "trap";
      const message = error && error.message ? error.message : String(error);
      try {
        stderr.write(encoder.encode(`trap: ${message}\n`));
      } catch {
        // Ignore stderr failure while reporting a trap.
      }
    }
  } finally {
    pendingResult = null;
    openFiles.clear();
    stdout.finish();
    stderr.finish();
  }

  return { exitCode, trapped, exitReason };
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
