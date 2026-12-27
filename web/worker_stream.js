// Not part of the website any more, and not published with it. It stays for the
// test `playground_worker_stream_and_exit_note` of crates/driver, which imports
// it, and goes when that test does.
//
// Pure stream-decoding and exit-label helpers for the playground worker
// (RFC-0010 §4.13 #7). Kept dependency-free so Node.js tests can import and
// exercise the exact worker logic directly.

/**
 * Decodes raw stdout and stderr byte chunks with one streaming decoder per
 * stream (`ignoreBOM: true`), ending the outgoing stream's decoder whenever
 * output switches streams and ending both on `finish()`.
 *
 * Characters split across consecutive writes to the same stream are joined,
 * whereas a character is never assembled from bytes of two different streams.
 *
 * @param {(type: "stdout" | "stderr", text: string) => void} emit
 */
export function createStreamDecoder(emit) {
  const decoders = {
    stdout: new TextDecoder("utf-8", { ignoreBOM: true }),
    stderr: new TextDecoder("utf-8", { ignoreBOM: true }),
  };
  let active = null;

  function endStream(stream) {
    const tail = decoders[stream].decode();
    if (tail.length > 0) {
      emit(stream, tail);
    }
  }

  return {
    write(stream, bytes) {
      if (active !== null && active !== stream) {
        endStream(active);
      }
      active = stream;
      const text = decoders[stream].decode(bytes, { stream: true });
      if (text.length > 0) {
        emit(stream, text);
      }
    },
    finish() {
      if (active !== null) {
        endStream(active);
        active = null;
      }
    },
  };
}

/**
 * Derives the playground status label from `runTyphoon`'s structured result
 * rather than from the numeric exit status (RFC-0010 §4.13 #7).
 *
 * @param {{ trapped: boolean, exitReason?: string }} result
 * @returns {"trap" | "panic" | "error" | undefined}
 */
export function exitNote(result) {
  if (result.trapped) {
    return "trap";
  }
  if (result.exitReason === "panic") {
    return "panic";
  }
  if (result.exitReason === "error") {
    return "error";
  }
  return undefined;
}
