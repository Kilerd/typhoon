// The Typhoon website and interactive WebAssembly playground.
//
// The top sections showcase authentic language specimens, Go 1.27.1 benchmark
// ratios, self-hosted server metrics and milestone status. The playground
// section wires an editor on the left to the real Typhoon compiler compiled to
// WebAssembly on the right, and executes compiled programs in ./worker.js so an
// infinite loop never freezes the page.
//
// No bundler and no npm: this file is an ES module the browser loads directly,
// CodeMirror comes from a CDN (with a <textarea> fallback when it does not),
// and web/build.sh emits content-hashed copies under web/assets/.

import { guardCompiler } from "./compiler.js";

// CodeMirror is split over several packages that must all end up as *one*
// instance: extensions are matched by object identity, so a second copy of
// @codemirror/language means the highlighter silently stops highlighting (and
// a second @codemirror/view makes `basicSetup` throw "Unrecognized extension
// value"). `codemirror` depends on `@codemirror/language@^6.0.0`, so asking
// esm.sh for that exact range gets the module it already loaded — do not pin
// this to an exact version, and do not use jsDelivr's `+esm`, which resolves a
// different @codemirror/view for every package.
const CDN = {
  codemirror: "https://esm.sh/codemirror@6.0.2",
  language: "https://esm.sh/@codemirror/language@^6.0.0",
  highlight: "https://esm.sh/@lezer/highlight@^1.2.0",
};

const DEFAULT_EXAMPLE = "fib.ty";
const QUICK_PILL_FILES = ["fib.ty", "traits.ty", "generics.ty", "dict_count.ty"];
const DEBOUNCE_MS = 150;

// How long a program may run before the worker is terminated. Long enough for
// the slowest example (fib(30) is a few hundred milliseconds), short enough
// that an accidental infinite loop is an inconvenience rather than a hang.
const RUN_TIMEOUT_MS = 10_000;

// A runaway `print` loop can emit megabytes a second; past this much the pane
// stops growing and says so, so that the page stays responsive enough to show
// the termination note.
const MAX_OUTPUT_CHARS = 200_000;

// Resolved against this module rather than against the page, so that the
// playground keeps working when it is not served from the site root.
const RUNTIME_URL = new URL("./pkg/typhoon_rt.wasm", import.meta.url).href;
const WORKER_URL = new URL("./worker.js", import.meta.url);

const OUTPUT_PLACEHOLDER =
  "Nothing has run yet. Press Run WASM (Ctrl/\u2318+Shift+Enter) to compile with the " +
  "wasm backend and execute the program in a Web Worker.";

// Shown when web/examples/ has not been generated (build.sh copies it there).
const FALLBACK_SOURCE = `fn fib(n: int) -> int {
    if n < 2 {
        return n;
    }
    return fib(n - 1) + fib(n - 2);
}

fn main() {
    print(fib(30));
    for i in range(5) {
        print(fib(i));
    }
}
`;

// ------------------------------------------------ hero specimens & telemetry

const HERO_SNIPPETS = {
  main: {
    code: `# main.ty — compiles stats.ty automatically
import stats;
import stats.Route;

fn parse(line: str) -> Result<tuple<Route, int>, str> {
    let parts = line.split(" ");
    if len(parts) != 3 {
        return Err(f"expected 3 fields: \`{line}\`");
    }
    let status = int.parse(parts[2])?;
    return Ok((Route(method=parts[0], path=parts[1]), status));
}

fn main() -> Result<None, str> {
    let hits: stats.Counter<Route> = stats.Counter.empty();
    let mut failed = 0;
    let logs = [
        "GET /users 200", "POST /orders 503", "GET /users 404",
    ];
    for line in logs {
        let (route, status) = parse(line)?;
        hits.add(route);
        if 500 <= status <= 599 { failed += 1; }
    }
    print(hits.counts, f"{failed} failed");
    return Ok(None);
}`,
    out: `{Route(method="GET", path="/users"): 2, Route(method="POST", path="/orders"): 1} 1 failed`,
  },
  stats: {
    code: `# stats.ty — structs, generics & field-by-field @derive
@derive(Eq, Hash, Ord, Repr)
pub struct Route {
    method: str
    path: str
}

pub struct Counter<K: Hash + Ord> {
    counts: dict<K, int>
}

impl<K: Hash + Ord> Counter<K> {
    pub fn empty() -> Self {
        return Self(counts={});
    }

    pub fn add(self, key: K) {
        self.counts[key] = self.counts.get(key, 0) + 1;
    }
}`,
    out: `pub struct Route + Counter<K: Hash + Ord> compiled statically`,
  },
  match: {
    code: `# Tagged union + exhaustive match decision tree (RFC-0008, RFC-0018)
@derive(Repr)
union Token {
    Plus
    Minus
    Num(int)
    Pair(a: int, b: int)
}

fn token_text(t: Token) -> str {
    match t {
        Token.Plus | Token.Minus => { return "op"; }
        Token.Num(0) => { return "zero"; }
        Token.Num(n) => { return f"num {n}"; }
        Token.Pair(a=x, b=y) => { return f"pair {x} {y}"; }
    }
}`,
    out: `op · zero · num 7 · pair 4 5  (exhaustive decision tree)`,
  },
};

const BENCHMARKS = [
  { name: "k_nucleotide", ratio: 0.65, ty: null, go: null, suite: "M4 · x86-64", note: "52.5M k-mer dict lookups (interleaved --runs 9)" },
  { name: "nbody", ratio: 0.68, ty: "0.897s", go: "1.323s", suite: "M2 · Apple M4", note: "50M N-body float integration, hardware fsqrt" },
  { name: "spectral_norm", ratio: 0.81, ty: "1.291s", go: "1.588s", suite: "M2 · Apple M4", note: "list<float> matrix-vector multiply-add" },
  { name: "fib", ratio: 0.82, ty: "1.212s", go: "1.476s", suite: "M2 · Apple M4", note: "fib(44) pure-CPU recursion & call overhead" },
  { name: "bytes_scan", ratio: 0.84, ty: "0.374s", go: "0.443s", suite: "H1 · x86-64", note: "bytes index scan, append, extend, find" },
  { name: "fasta", ratio: 0.88, ty: "1.183s", go: "1.334s", suite: "M4 · x86-64", note: "100M nucleotides, str slicing & 64 KiB stdout" },
  { name: "fannkuch", ratio: 0.99, ty: "1.540s", go: "1.549s", suite: "M2 · Apple M4", note: "list<int> swaps with TBAA bounds hoisting" },
  { name: "mandelbrot", ratio: 0.99, ty: "1.507s", go: "1.528s", suite: "M2 · Apple M4", note: "9000×9000 strict IEEE-754 unfused float loop" },
  { name: "loops", ratio: 1.04, ty: "1.669s", go: "1.599s", suite: "M2 · Apple M4", note: "Tracked LLVM vs Go gc gap (matches clang -O2 C)" },
  { name: "binary_trees", ratio: 1.06, ty: "1.667s", go: "1.567s", suite: "M2 · Apple M4", note: "202M struct nodes (Boehm GC phase; ≤ 1.0× in M5)" },
];

function escapeHtml(text) {
  return text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

// ------------------------------------------------------------------ syntax

const TYPHOON_KEYWORDS = new Set([
  "fn",
  "struct",
  "union",
  "enum",
  "impl",
  "trait",
  "pub",
  "extern",
  "let",
  "mut",
  "const",
  "if",
  "else",
  "while",
  "for",
  "in",
  "not",
  "and",
  "or",
  "return",
  "break",
  "continue",
  "is",
  "import",
  "from",
  "try",
  "except",
  "finally",
  "raise",
  "match",
  "case",
  "as",
]);

const TYPHOON_ATOMS = new Set(["True", "False", "None", "Ok", "Err", "self", "Self"]);

const TYPHOON_TYPES = new Set([
  "int",
  "float",
  "bool",
  "str",
  "bytes",
  "list",
  "dict",
  "set",
  "tuple",
  "Result",
]);

const TYPHOON_BUILTINS = new Set([
  "print",
  "eprint",
  "len",
  "range",
  "abs",
  "min",
  "max",
  "sorted",
  "hash",
  "repr",
  "ord",
  "chr",
  "panic",
]);

function highlightTyphoon(src) {
  const tokenRe =
    /(#[^\n]*|@[A-Za-z_][A-Za-z0-9_]*|[fb]?"(?:\\.|[^"\\])*"|[fb]?'(?:\\.|[^'\\])*'|\b\d[\d_]*(?:\.\d[\d_]*)?\b|\b[A-Za-z_][A-Za-z0-9_]*\b|=>|\.\.)/g;

  return src
    .split("\n")
    .map((line) => {
      let out = "";
      let last = 0;
      let m;
      tokenRe.lastIndex = 0;
      while ((m = tokenRe.exec(line)) !== null) {
        if (m.index > last) out += escapeHtml(line.slice(last, m.index));
        const tok = m[0];
        if (tok.startsWith("#")) {
          out += `<span class="tok-cm">${escapeHtml(tok)}</span>`;
        } else if (tok.startsWith("@")) {
          out += `<span class="tok-at">${escapeHtml(tok)}</span>`;
        } else if (
          tok.startsWith('"') ||
          tok.startsWith("'") ||
          tok.startsWith('f"') ||
          tok.startsWith('b"') ||
          tok.startsWith("f'") ||
          tok.startsWith("b'")
        ) {
          out += `<span class="tok-str">${escapeHtml(tok)}</span>`;
        } else if (/^\d/.test(tok)) {
          out += `<span class="tok-num">${escapeHtml(tok)}</span>`;
        } else if (tok === "=>" || tok === "..") {
          out += `<span class="tok-op">${escapeHtml(tok)}</span>`;
        } else if (TYPHOON_KEYWORDS.has(tok)) {
          out += `<span class="tok-kw">${escapeHtml(tok)}</span>`;
        } else if (TYPHOON_ATOMS.has(tok)) {
          out += `<span class="tok-atom">${escapeHtml(tok)}</span>`;
        } else if (TYPHOON_TYPES.has(tok) || /^[A-Z][A-Za-z0-9_]*$/.test(tok)) {
          out += `<span class="tok-ty">${escapeHtml(tok)}</span>`;
        } else if (TYPHOON_BUILTINS.has(tok)) {
          out += `<span class="tok-bi">${escapeHtml(tok)}</span>`;
        } else {
          out += escapeHtml(tok);
        }
        last = tokenRe.lastIndex;
      }
      if (last < line.length) out += escapeHtml(line.slice(last));
      return out;
    })
    .join("\n");
}

function renderNumberedCode(container, src) {
  const htmlLines = highlightTyphoon(src).split("\n");
  container.innerHTML = htmlLines
    .map(
      (line, idx) =>
        `<div class="code-line"><span class="ln">${idx + 1}</span><span class="lc">${line || " "}</span></div>`,
    )
    .join("");
}

function initShowcase() {
  const heroView = document.getElementById("hero-code-view");
  const heroOut = document.getElementById("hero-code-out");
  const heroTabs = Array.from(document.querySelectorAll("[data-hero-file]"));

  function selectHeroFile(key) {
    const item = HERO_SNIPPETS[key] ?? HERO_SNIPPETS.main;
    if (heroView) renderNumberedCode(heroView, item.code);
    if (heroOut) heroOut.textContent = item.out;
    for (const btn of heroTabs) {
      const active = btn.dataset.heroFile === key;
      btn.classList.toggle("active", active);
      btn.setAttribute("aria-selected", String(active));
    }
  }

  for (const btn of heroTabs) {
    btn.addEventListener("click", () => selectHeroFile(btn.dataset.heroFile));
  }
  selectHeroFile("main");

  for (const el of document.querySelectorAll("[data-highlight]")) {
    el.innerHTML = highlightTyphoon(el.textContent);
  }

  for (const btn of document.querySelectorAll("[data-copy]")) {
    btn.addEventListener("click", () => {
      const txt = btn.getAttribute("data-copy") ?? "";
      if (navigator.clipboard) {
        navigator.clipboard.writeText(txt).catch(() => {});
      }
      const prev = btn.textContent;
      btn.textContent = "Copied";
      setTimeout(() => {
        btn.textContent = prev;
      }, 1200);
    });
  }

  const benchChart = document.getElementById("bench-chart");
  if (benchChart) {
    benchChart.innerHTML = BENCHMARKS.map((b) => {
      const pct = Math.min(100, (b.ratio / 1.25) * 100).toFixed(1);
      const isWarn = b.ratio > 1.0;
      const timing = b.ty && b.go ? `${b.ty} / ${b.go}` : b.suite;
      return (
        `<div class="bench-row" title="${escapeHtml(b.note)}">` +
        `<span class="bench-name">${escapeHtml(b.name)}</span>` +
        `<div class="bench-track"><div class="bench-fill ${isWarn ? "warn" : ""}" style="width:${pct}%"></div></div>` +
        `<span class="bench-ratio ${isWarn ? "warn" : ""}">${b.ratio.toFixed(2)}×</span>` +
        `<span class="bench-meta">${escapeHtml(timing)}</span>` +
        `</div>`
      );
    }).join("");
  }

  for (const link of document.querySelectorAll("[data-focus-playground]")) {
    link.addEventListener("click", (event) => {
      const target = document.getElementById("playground");
      if (!target) return;
      event.preventDefault();
      target.scrollIntoView({ behavior: "smooth", block: "start" });
      setTimeout(() => {
        if (editor) editor.focus();
      }, 360);
    });
  }
}

// ------------------------------------------------------------ playground DOM

const els = {
  editor: document.getElementById("editor"),
  examples: document.getElementById("example-select"),
  pills: document.getElementById("example-pills"),
  filename: document.getElementById("pg-filename"),
  run: document.getElementById("run"),
  args: document.getElementById("args-input"),
  stdin: document.getElementById("stdin-input"),
  description: document.getElementById("example-description"),
  diagCount: document.getElementById("diag-count"),
  statusDot: document.getElementById("status-dot"),
  state: document.getElementById("status-state"),
  timings: document.getElementById("status-timings"),
  status: document.getElementById("status"),
  tabs: Array.from(document.querySelectorAll(".tab")),
  panel: (name) => document.getElementById(`panel-${name}`),
};

// --------------------------------------------------------------------- tabs

function selectTab(name) {
  for (const tab of els.tabs) {
    const active = tab.dataset.tab === name;
    tab.classList.toggle("active", active);
    tab.setAttribute("aria-selected", String(active));
    els.panel(tab.dataset.tab).hidden = !active;
  }
}

for (const tab of els.tabs) {
  tab.addEventListener("click", () => selectTab(tab.dataset.tab));
}
els.status.addEventListener("click", () => selectTab("diagnostics"));

function setPanel(name, text, placeholder) {
  const panel = els.panel(name);
  const empty = !text;
  panel.textContent = empty ? placeholder : text;
  panel.classList.toggle("empty", empty);
}

// ------------------------------------------------------------------ editor

// Typhoon syntax highlighter and 4-space brace indenter built on
// `@codemirror/language`'s `StreamLanguage`.
function createTyphoonMode(language) {
  return language.StreamLanguage.define({
    startState: () => ({ depth: 0 }),
    copyState: (state) => ({ depth: state.depth }),
    token(stream, state) {
      if (stream.eatSpace()) return null;
      if (stream.peek() === "#") {
        stream.skipToEnd();
        return "comment";
      }
      if (stream.match(/^@[A-Za-z_][A-Za-z0-9_]*/)) {
        return "meta";
      }
      if (stream.match(/^[fb]?(?:"(?:\\.|[^"\\])*"?|'(?:\\.|[^'\\])*'?)/)) {
        return "string";
      }
      if (
        stream.match(
          /^(?:0[xX][0-9a-fA-F_]+|0[bB][01_]+|0[oO][0-7_]+|\d[\d_]*(?:\.\d[\d_]*)?(?:[eE][+-]?\d[\d_]*)?)/,
        )
      ) {
        return "number";
      }
      if (stream.match(/^[A-Za-z_][A-Za-z0-9_]*/)) {
        const word = stream.current();
        if (TYPHOON_KEYWORDS.has(word)) return "keyword";
        if (TYPHOON_ATOMS.has(word)) return "atom";
        if (TYPHOON_TYPES.has(word)) return "typeName";
        if (TYPHOON_BUILTINS.has(word)) return "builtin";
        return "variableName";
      }
      // `=>` and `..` (RFC-0008) are single operators.
      if (stream.match("=>") || stream.match("..")) return "operator";
      const ch = stream.next();
      if (ch === "{" || ch === "(" || ch === "[") {
        state.depth += 1;
        return "bracket";
      }
      if (ch === "}" || ch === ")" || ch === "]") {
        state.depth = Math.max(0, state.depth - 1);
        return "bracket";
      }
      if ("+-*/%=<>!&|^~:.?".includes(ch)) {
        stream.eatWhile(/[=<>/*-]/);
        return "operator";
      }
      return null;
    },
    indent(state, textAfter, cx) {
      const closing = /^\s*[})\]]/.test(textAfter) ? 1 : 0;
      return Math.max(0, state.depth - closing) * cx.unit;
    },
    languageData: {
      commentTokens: { line: "#" },
      indentOnInput: /^\s*[})\]]$/,
    },
  });
}

function createStormfrontTheme(cm, language, lezerHighlight) {
  const extensions = [
    cm.EditorView.theme(
      {
        "&": {
          color: "#eef3fa",
          backgroundColor: "#0b0e15",
        },
        ".cm-content": {
          caretColor: "#38bdf8",
        },
        ".cm-cursor, .cm-dropCursor": {
          borderLeftColor: "#38bdf8",
        },
        "&.cm-focused > .cm-scroller > .cm-selectionLayer .cm-selectionBackground, .cm-selectionBackground, .cm-content ::selection":
          {
            backgroundColor: "rgba(56, 189, 248, 0.22)",
          },
        ".cm-activeLine": {
          backgroundColor: "rgba(56, 189, 248, 0.06)",
        },
        ".cm-gutters": {
          backgroundColor: "#0b0e15",
          color: "#64748b",
          borderRight: "1px solid rgba(148, 174, 214, 0.14)",
        },
        ".cm-activeLineGutter": {
          backgroundColor: "rgba(56, 189, 248, 0.08)",
          color: "#93a2b8",
        },
        ".cm-matchingBracket": {
          backgroundColor: "rgba(56, 189, 248, 0.2)",
          outline: "1px solid rgba(56, 189, 248, 0.45)",
        },
      },
      { dark: true },
    ),
  ];

  if (lezerHighlight && lezerHighlight.tags && language.HighlightStyle && language.syntaxHighlighting) {
    const t = lezerHighlight.tags;
    const style = language.HighlightStyle.define([
      { tag: t.keyword, color: "#c084fc", fontWeight: "500" },
      { tag: [t.typeName, t.className], color: "#38bdf8" },
      { tag: t.string, color: "#34d399" },
      { tag: t.number, color: "#fbbf24" },
      { tag: t.comment, color: "#64748b", fontStyle: "italic" },
      { tag: t.meta, color: "#f472b6" },
      { tag: [t.atom, t.bool, t.self], color: "#fb923c" },
      { tag: t.standard(t.variableName), color: "#93c5fd" },
      { tag: [t.operator, t.punctuation], color: "#38bdf8" },
      { tag: t.bracket, color: "#93a2b8" },
    ]);
    extensions.push(language.syntaxHighlighting(style));
  }

  return extensions;
}

// Both editor implementations expose the same three methods, so the rest of
// the page never learns which one it got.
async function createEditor(host, initialDoc, onChange) {
  try {
    const [cm, language, lezerHighlight] = await Promise.all([
      import(CDN.codemirror),
      import(CDN.language),
      import(CDN.highlight).catch(() => null),
    ]);

    const typhoon = createTyphoonMode(language);
    const themeExtensions = createStormfrontTheme(cm, language, lezerHighlight);

    const editorView = new cm.EditorView({
      doc: initialDoc,
      parent: host,
      extensions: [
        cm.basicSetup,
        typhoon,
        ...themeExtensions,
        language.indentUnit.of("    "),
        cm.EditorView.lineWrapping,
        cm.EditorView.updateListener.of((update) => {
          if (update.docChanged) onChange();
        }),
      ],
    });

    return {
      getValue: () => editorView.state.doc.toString(),
      setValue: (text) => {
        editorView.dispatch({
          changes: { from: 0, to: editorView.state.doc.length, insert: text },
          selection: { anchor: 0 },
        });
      },
      focus: () => editorView.focus(),
    };
  } catch (err) {
    console.warn("CodeMirror could not be loaded, falling back to a textarea", err);
    const area = document.createElement("textarea");
    area.spellcheck = false;
    area.value = initialDoc;
    area.setAttribute("aria-label", "Typhoon source");
    area.addEventListener("input", onChange);
    host.appendChild(area);
    return {
      getValue: () => area.value,
      setValue: (text) => {
        area.value = text;
      },
      focus: () => area.focus(),
    };
  }
}

// ------------------------------------------------------------------- state

let editor = null;
let compileFn = null;
let compileWasmFn = null;
let debounce = null;

function scheduleCompile() {
  clearTimeout(debounce);
  debounce = setTimeout(compileNow, DEBOUNCE_MS);
}

// Ctrl/Cmd+Enter compiles immediately, and with Shift it runs. Capturing at
// the document means the bindings also work in the textarea fallback, and that
// CodeMirror's own Mod-Enter never sees them.
document.addEventListener(
  "keydown",
  (event) => {
    if ((event.metaKey || event.ctrlKey) && event.key === "Enter") {
      event.preventDefault();
      event.stopPropagation();
      clearTimeout(debounce);
      if (event.shiftKey) {
        runNow();
      } else {
        compileNow();
      }
    }
  },
  true,
);

function setStatus(cls, text) {
  els.state.className = `state ${cls}`;
  els.state.textContent = text;
  if (els.statusDot) {
    els.statusDot.className = `status-dot ${cls}`;
  }
}

function compileNow() {
  if (!compileFn || !editor) return;

  let result;
  try {
    result = compileFn(editor.getValue());
  } catch (err) {
    // A panic in the compiler traps the wasm module; say so instead of
    // silently showing stale output. (Crossing the memory limit traps it too,
    // but ./compiler.js turns that into an ordinary result with the error.)
    console.error(err);
    setStatus("error", "the compiler crashed — see the browser console");
    setPanel("diagnostics", String(err), "");
    selectTab("diagnostics");
    return;
  }

  const errors = result.diagnostics.filter((d) => d.startsWith("error")).length;
  const warnings = result.diagnostics.length - errors;

  setPanel(
    "diagnostics",
    result.diagnostics.join("\n\n"),
    "No diagnostics. The program compiles cleanly with 0 warnings.",
  );
  setPanel(
    "llvm_ir",
    result.llvm_ir,
    "No LLVM IR: the program did not compile. See the Diagnostics tab.",
  );
  setPanel("ast", result.ast, "");
  setPanel("tokens", result.tokens, "");
  setPanel(
    "hir",
    result.hir,
    "No typed HIR: the program did not get past parsing or type checking.",
  );

  els.diagCount.textContent = String(errors);
  els.diagCount.classList.toggle("has-errors", errors > 0);

  const plural = (n, word) => `${n} ${word}${n === 1 ? "" : "s"}`;
  if (result.ok) {
    const lines = result.llvm_ir ? result.llvm_ir.split("\n").length : 0;
    setStatus(
      "ok",
      warnings > 0
        ? `ok — ${plural(warnings, "warning")}, ${plural(lines, "line")} of LLVM IR`
        : `ok — ${plural(lines, "line")} of LLVM IR`,
    );
  } else {
    setStatus(
      "error",
      warnings > 0
        ? `${plural(errors, "error")}, ${plural(warnings, "warning")}`
        : plural(errors, "error"),
    );
  }

  const t = result.timings_ms;
  const total = t.lex + t.parse + t.sema + t.codegen;
  const ms = (value) => value.toFixed(2);
  els.timings.textContent =
    `lex ${ms(t.lex)} · parse ${ms(t.parse)} · sema ${ms(t.sema)} · ` +
    `codegen ${ms(t.codegen)} · total ${ms(total)} ms`;
}

// --------------------------------------------------------------------- run
//
// Running a program is a second compilation — the wasm backend, not the LLVM
// one — plus a worker that instantiates the module against the Typhoon runtime
// in typhoon_rt.wasm. The worker exists to be killable: `terminate()` is the
// only way to stop wasm that has decided not to come back.

let worker = null;
let runTimer = null;

// Output arrives one flush at a time and is appended on an animation frame:
// merging what a print loop emitted between two frames turns thousands of DOM
// mutations into one.
let queued = [];
let flushHandle = null;
let outputChars = 0;
let outputTruncated = false;
let outputAtLineStart = true;

function clearOutput() {
  const panel = els.panel("output");
  panel.textContent = "";
  panel.classList.remove("empty");
  if (flushHandle !== null) {
    cancelAnimationFrame(flushHandle);
    flushHandle = null;
  }
  queued = [];
  outputChars = 0;
  outputTruncated = false;
  outputAtLineStart = true;
}

function queueOutput(kind, text) {
  if (outputTruncated) return;
  queued.push([kind, text]);
  if (flushHandle === null) {
    flushHandle = requestAnimationFrame(flushOutput);
  }
}

function flushOutput() {
  if (flushHandle !== null) {
    cancelAnimationFrame(flushHandle);
    flushHandle = null;
  }
  if (queued.length === 0) return;

  const panel = els.panel("output");
  // Follow the output only while the reader is at the end, so that scrolling
  // back into a long run is not undone by the next line.
  const following = panel.scrollHeight - panel.scrollTop - panel.clientHeight < 24;
  for (const [kind, text] of queued) {
    appendOutput(kind, text);
  }
  queued = [];
  if (following) {
    panel.scrollTop = panel.scrollHeight;
  }
}

function appendOutput(kind, text) {
  if (outputTruncated) return;

  let chunk = text;
  if (outputChars + chunk.length > MAX_OUTPUT_CHARS) {
    chunk = chunk.slice(0, MAX_OUTPUT_CHARS - outputChars);
    outputTruncated = true;
  }
  if (chunk.length > 0) {
    outputChars += chunk.length;
    outputAtLineStart = chunk.endsWith("\n");
    const panel = els.panel("output");
    if (kind === "stderr") {
      const span = document.createElement("span");
      span.className = "stream-err";
      span.textContent = chunk;
      panel.appendChild(span);
    } else {
      // A text node, never innerHTML: this is the program's output, and the
      // program is whatever the visitor typed.
      panel.appendChild(document.createTextNode(chunk));
    }
  }
  if (outputTruncated) {
    outputNote(`--- output truncated after ${MAX_OUTPUT_CHARS} characters ---`, "bad");
  }
}

/** Appends one line of the playground's own commentary, on its own line. */
function outputNote(text, cls) {
  const span = document.createElement("span");
  span.className = `run-note ${cls}`;
  // The note carries its own newlines, so that it never shares a line with a
  // program that did not end its output with one.
  span.textContent = `${outputAtLineStart ? "" : "\n"}${text}\n`;
  outputAtLineStart = true;

  const panel = els.panel("output");
  panel.appendChild(span);
  // Always scrolled to: the exit line is the point of the pane.
  panel.scrollTop = panel.scrollHeight;
}

/** Bytes of a standard-base64 string; `wasm` from `compile_wasm` is one. */
function decodeBase64(text) {
  const binary = atob(text);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i += 1) {
    bytes[i] = binary.charCodeAt(i);
  }
  return bytes;
}

/** Kills the current run, if any, and forgets it. */
function stopRun() {
  if (runTimer !== null) {
    clearTimeout(runTimer);
    runTimer = null;
  }
  if (worker !== null) {
    worker.terminate();
    worker = null;
  }
}

function runNow() {
  if (!compileWasmFn || !editor) return;

  // Whatever was running is abandoned: the pane is about to be cleared, and a
  // second worker would interleave its output with the first one's.
  stopRun();
  clearTimeout(debounce);
  // Keep the other tabs showing the program that is about to run.
  compileNow();

  let result;
  try {
    result = compileWasmFn(editor.getValue());
  } catch (err) {
    console.error(err);
    setStatus("error", "the compiler crashed — see the browser console");
    setPanel("diagnostics", String(err), "");
    selectTab("diagnostics");
    return;
  }

  if (!result.ok) {
    // The two backends run the same frontend, so these are the diagnostics
    // `compileNow` just showed; re-rendering them keeps the pane right even if
    // one backend ever rejects what the other accepts.
    setPanel("diagnostics", result.diagnostics.join("\n\n"), "");
    selectTab("diagnostics");
    setStatus("error", "the program does not compile");
    return;
  }

  clearOutput();
  selectTab("output");
  setStatus("busy", "running…");

  try {
    worker = new Worker(WORKER_URL, { type: "module" });
  } catch (err) {
    // Module workers are the one modern feature the page cannot do without;
    // say so plainly rather than leaving an empty pane behind.
    console.error(err);
    worker = null;
    outputNote(`--- this browser cannot run programs: ${err} ---`, "bad");
    setStatus("error", "this browser has no module workers");
    return;
  }

  const started = performance.now();

  worker.onmessage = (event) => {
    const message = event.data;
    if (message.type === "stdout" || message.type === "stderr") {
      queueOutput(message.type, message.text);
      return;
    }
    if (message.type !== "exit") return;

    // `exit` is the last message the worker sends, and messages are delivered
    // in order, so everything the program wrote has already been queued.
    stopRun();
    flushOutput();
    if (message.error) {
      outputNote(`--- could not run: ${message.error} ---`, "bad");
      setStatus("error", "could not run the program");
      return;
    }
    const suffix = message.note ? ` (${message.note})` : "";
    const footer = `exit ${message.code} · ${Math.round(message.ms)} ms${suffix}`;
    const ok = message.code === 0;
    outputNote(`--- ${footer} ---`, ok ? "ok" : "bad");
    setStatus(ok ? "ok" : "error", footer);
  };

  worker.onerror = (event) => {
    // Fires when worker.js itself cannot load — a missing build output, or a
    // browser that ignored `type: "module"`.
    event.preventDefault();
    console.error(event.message ?? event);
    stopRun();
    flushOutput();
    // Chrome hides the reason a worker script failed to load, so the note
    // names the likeliest cause when the event carries no message.
    const detail = event.message ? `: ${event.message}` : " (has web/build.sh been run?)";
    outputNote(`--- could not start the runner${detail} ---`, "bad");
    setStatus("error", "could not start the runner — see the browser console");
  };

  // The module is transferred rather than copied; the page has no use for it
  // afterwards. Arguments are split on runs of whitespace (RFC-0006 §4.10 #2).
  const program = decodeBase64(result.wasm);
  const rawArgs = els.args ? els.args.value.trim() : "";
  const args = rawArgs.length > 0 ? rawArgs.split(/\s+/) : [];
  const stdin = els.stdin ? els.stdin.value : "";
  worker.postMessage({ wasm: program, runtimeUrl: RUNTIME_URL, args, stdin }, [program.buffer]);

  runTimer = setTimeout(() => {
    stopRun();
    flushOutput();
    const seconds = ((performance.now() - started) / 1000).toFixed(1);
    outputNote(`--- terminated after ${seconds}s ---`, "bad");
    setStatus("error", `terminated after ${seconds}s`);
  }, RUN_TIMEOUT_MS);
}

els.run.addEventListener("click", runNow);

// ----------------------------------------------------------------- startup

// The examples come from the website server's API (site/server.ty) when it
// serves the page, and otherwise from the static copies web/build.sh writes to
// ./examples/, which is all a static host such as GitHub Pages has. Both lists
// have the same fields; `source(example)` fetches one example's text, or
// resolves to null when it cannot. A list that is not a list fails, and an
// entry without a `name` and a `file` is left out.
function exampleList(data, what) {
  if (!Array.isArray(data)) throw new Error(`${what}: not a list`);
  return data.filter((e) => typeof e?.name === "string" && typeof e?.file === "string");
}

async function loadApiExamples() {
  const response = await fetch("./api/examples");
  if (!response.ok) throw new Error(`api/examples: ${response.status}`);
  const examples = exampleList(await response.json(), "api/examples");
  const source = async (example) => {
    const detail = await fetch(`./api/examples/${encodeURIComponent(example.name)}`);
    if (!detail.ok) return null;
    const data = await detail.json();
    return typeof data?.source === "string" ? data.source : null;
  };
  return { examples, source };
}

async function loadStaticExamples() {
  const response = await fetch("./examples/index.json");
  if (!response.ok) throw new Error(`examples/index.json: ${response.status}`);
  const examples = exampleList(await response.json(), "examples/index.json");
  const source = async (example) => {
    const file = await fetch(`./examples/${example.file}`);
    return file.ok ? await file.text() : null;
  };
  return { examples, source };
}

async function loadExamples() {
  try {
    return await loadApiExamples();
  } catch (err) {
    console.info("no example API here; falling back to examples/index.json", err);
    return await loadStaticExamples();
  }
}

async function setupExamples() {
  let examples;
  let source;
  try {
    ({ examples, source } = await loadExamples());
  } catch (err) {
    console.warn("no examples/index.json; run web/build.sh to generate it", err);
    els.examples.innerHTML = "";
    const option = document.createElement("option");
    option.textContent = "(examples unavailable)";
    els.examples.appendChild(option);
    els.examples.disabled = true;
    return;
  }

  els.examples.innerHTML = "";
  for (const example of examples) {
    const option = document.createElement("option");
    option.value = example.file;
    option.textContent = `${example.name} — ${example.milestone ?? "?"}`;
    option.dataset.description = example.description ?? "";
    els.examples.appendChild(option);
  }

  const syncExampleChrome = (file) => {
    if (els.filename) els.filename.textContent = file;
    const selected = els.examples.selectedOptions[0];
    if (els.description) {
      els.description.textContent = selected ? selected.dataset.description : "";
    }
    if (els.pills) {
      for (const pill of els.pills.querySelectorAll(".ide-pill")) {
        pill.classList.toggle("active", pill.dataset.ex === file);
      }
    }
  };

  // An example that fails to load (a network error, a response that is not
  // JSON) leaves the editor as it is; the playground keeps working.
  const load = async (file) => {
    const example = examples.find((e) => e.file === file);
    let text = null;
    try {
      text = example ? await source(example) : null;
    } catch (err) {
      console.warn(`could not load the example ${file}`, err);
    }
    if (text === null) return;
    els.examples.value = file;
    editor.setValue(text);
    syncExampleChrome(file);
    compileNow();
  };

  // Populate quick-example pills synced bidirectionally with <select>.
  if (els.pills) {
    els.pills.innerHTML = "";
    const preferred = QUICK_PILL_FILES
      .map((file) => examples.find((e) => e.file === file))
      .filter(Boolean);
    const pillList = preferred.length > 0 ? preferred : examples.slice(0, 4);
    for (const ex of pillList) {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "ide-pill";
      btn.dataset.ex = ex.file;
      btn.textContent = ex.file;
      btn.addEventListener("click", () => load(ex.file));
      els.pills.appendChild(btn);
    }
  }

  els.examples.addEventListener("change", () => load(els.examples.value));

  const initial = examples.find((e) => e.file === DEFAULT_EXAMPLE) ?? examples[0];
  if (initial) {
    els.examples.value = initial.file;
    await load(initial.file);
  }
}

async function main() {
  initShowcase();
  selectTab("llvm_ir");
  setPanel("output", "", OUTPUT_PLACEHOLDER);
  // Armed once the compiler is in memory; a click before that would do
  // nothing, and a dead button says so better than one that ignores you.
  els.run.disabled = true;
  editor = await createEditor(els.editor, FALLBACK_SOURCE, scheduleCompile);

  setStatus("busy", "loading the compiler…");
  try {
    const wasm = await import("./pkg/typhoon_playground.js");
    await wasm.default();
    const compiler = guardCompiler(wasm);
    compileFn = compiler.compile;
    compileWasmFn = compiler.compileWasm;
    els.run.disabled = false;
  } catch (err) {
    console.error(err);
    setStatus("error", "could not load the compiler (web/pkg is missing?)");
    setPanel(
      "diagnostics",
      `${err}\n\nBuild the WebAssembly module with web/build.sh, then serve the ` +
        `web/ directory (python3 -m http.server -d web 8000).`,
      "",
    );
    selectTab("diagnostics");
    return;
  }

  await setupExamples();
  compileNow();
}

main();
