// The playground compiler, kept usable after a compilation traps.
//
// Every compilation runs under a memory limit that grows with the size of the
// program (DESIGN 6.4). One that would cross it cannot be stopped from the
// inside: the compiler is wasm built with `panic = "abort"`, so its allocator
// records the limit, refuses the allocation, and the module traps back into
// this file. A trapped instance is not safe to use again — its stack pointer
// and heap are wherever the trap left them, and its memory has grown to the
// limit and can never shrink — so after any trap the instance is replaced by a
// fresh one of the same compiled module, with the `__wbg_reset_state` that
// web/build.sh asks wasm-bindgen to generate. The old memory is the host's to
// reclaim once nothing refers to it, not necessarily at once; the strings on
// this side, the source and the parsed result, are not in the limit at all.
// If the limit is what trapped,
// the caller gets the limit's error in the shape the entry point returns; any
// other trap is a compiler bug, and is rethrown for the page to report.

/**
 * Wraps the two entry points of an initialised `pkg/typhoon_playground.js`.
 * Both take the program's source and return the parsed result, as
 * `JSON.parse(glue.compile(source))` would.
 */
export function guardCompiler(glue) {
  const call = (entry, overLimit, source) => {
    try {
      return JSON.parse(entry(source));
    } catch (err) {
      // Read before the reset: the limit is recorded in the trapped instance.
      const limit = glue.memory_limit_hit();
      glue.__wbg_reset_state();
      if (limit > 0) {
        return JSON.parse(overLimit(limit));
      }
      throw err;
    }
  };
  return {
    compile: (source) => call(glue.compile, glue.memory_limit_output, source),
    compileWasm: (source) => call(glue.compile_wasm, glue.memory_limit_wasm_output, source),
  };
}
