// The Typhoon website: language specimens, Go 1.27.1 benchmark ratios, and a
// read-only browser over the programs in examples/.
//
// No bundler, no npm and no script from another host: the page runs only this
// file, of which web/build.sh puts a content-hashed copy in web/assets/.

const DEFAULT_EXAMPLE = "fib.ty";
const QUICK_PILL_FILES = ["fib.ty", "traits.ty", "generics.ty", "dict_count.ty"];

// How long the example API may take before the page goes on to the static
// copies.
const API_TIMEOUT_MS = 3000;

// The names of examples end up in URLs and in commands to copy into a shell.
const EXAMPLE_NAME_RE = /^[A-Za-z0-9_][A-Za-z0-9_-]*$/;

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

// -------------------------------------------------------------------- copying

/** Makes `btn` copy what `text()` returns, and say whether that worked: there
 * is no clipboard on a page that is neither HTTPS nor localhost. */
function copyOnClick(btn, text) {
  const label = btn.textContent;
  let reset = null;
  btn.addEventListener("click", async () => {
    let outcome = "Copied";
    try {
      await navigator.clipboard.writeText(text());
    } catch (err) {
      console.warn("could not copy", err);
      outcome = "Copy failed";
    }
    btn.textContent = outcome;
    clearTimeout(reset);
    reset = setTimeout(() => {
      btn.textContent = label;
    }, 1200);
  });
}

/** The commands of a terminal session as one that stops at the first failure.
 * A command follows a `$` prompt, and each further line of it a `>`. */
function shellCommands(session) {
  const commands = [];
  for (const line of session.split("\n")) {
    if (line.startsWith("$ ")) {
      commands.push(line.slice(2));
    } else if (line.startsWith("> ")) {
      commands[commands.length - 1] += `\n${line.slice(2)}`;
    }
  }
  return commands.join(" &&\n");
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
    copyOnClick(btn, () => btn.dataset.copy);
  }
  for (const btn of document.querySelectorAll("[data-copy-from]")) {
    copyOnClick(btn, () => shellCommands(document.getElementById(btn.dataset.copyFrom).textContent));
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
}

// ---------------------------------------------------------- examples browser

const els = {
  select: document.getElementById("example-select"),
  pills: document.getElementById("example-pills"),
  copy: document.getElementById("copy-source"),
  file: document.getElementById("example-file"),
  source: document.getElementById("example-source"),
  name: document.getElementById("example-name"),
  milestone: document.getElementById("example-milestone"),
  description: document.getElementById("example-description"),
  commands: document.getElementById("example-commands"),
  statusDot: document.getElementById("status-dot"),
  state: document.getElementById("status-state"),
  lines: document.getElementById("status-lines"),
};

function setStatus(cls, text) {
  els.statusDot.className = `status-dot ${cls}`;
  els.state.textContent = text;
}

/** What `read` makes of the response to `url`. With `timeoutMs`, all of it has
 * to arrive in that time, the body included. */
async function fetchOk(url, read, timeoutMs) {
  const controller = new AbortController();
  const timer = timeoutMs === undefined ? undefined : setTimeout(() => controller.abort(), timeoutMs);
  try {
    const response = await fetch(url, { signal: controller.signal });
    if (!response.ok) throw new Error(`${url}: ${response.status}`);
    return await read(response);
  } finally {
    clearTimeout(timer);
  }
}

const asJson = (response) => response.json();
const asText = (response) => response.text();

// The examples come from the website server's API (site/server.ty) when it
// serves the page, and otherwise from the static copies web/build.sh writes to
// ./examples/, which is all a static host such as GitHub Pages has. Both have
// the same fields and the same sources. An entry without a plain name and the
// file of that name is left out, and a list with no other entries fails.
async function fetchIndex(url, timeoutMs) {
  const data = await fetchOk(url, asJson, timeoutMs);
  if (!Array.isArray(data)) throw new Error(`${url}: not a list`);
  const examples = data.filter(
    (e) => typeof e?.name === "string" && EXAMPLE_NAME_RE.test(e.name) && e.file === `${e.name}.ty`,
  );
  if (examples.length === 0) throw new Error(`${url}: no examples`);
  return examples;
}

async function apiSource(example) {
  const url = `./api/examples/${example.name}`;
  const data = await fetchOk(url, asJson, API_TIMEOUT_MS);
  if (typeof data?.source !== "string") throw new Error(`${url}: no source`);
  return data.source;
}

function staticSource(example) {
  return fetchOk(`./examples/${example.file}`, asText);
}

async function loadExamples() {
  try {
    const examples = await fetchIndex("./api/examples", API_TIMEOUT_MS);
    const source = (example) => apiSource(example).catch(() => staticSource(example));
    return { examples, source, from: "served by site/server.ty" };
  } catch (err) {
    console.info("no example API here; falling back to examples/index.json", err);
    return { examples: await fetchIndex("./examples/index.json"), source: staticSource, from: "static copy" };
  }
}

function showCommands(example) {
  const path = `examples/${example.file}`;
  els.commands.replaceChildren(
    ...[`typhoon run ${path}`, `typhoon build ${path} -o ${example.name}`, `typhoon emit-ir ${path}`].map((command) => {
      const row = document.createElement("div");
      row.className = "ex-command";
      const code = document.createElement("code");
      code.textContent = command;
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "copy-btn";
      btn.textContent = "Copy";
      btn.setAttribute("aria-label", `Copy: ${command}`);
      copyOnClick(btn, () => command);
      row.append(code, btn);
      return row;
    }),
  );
}

async function initExamples() {
  let examples;
  let source;
  let from;
  try {
    ({ examples, source, from } = await loadExamples());
  } catch (err) {
    console.warn("no examples; web/build.sh generates examples/index.json", err);
    els.select.options[0].textContent = "(unavailable)";
    setStatus("error", "the examples could not be loaded");
    return;
  }

  let shown = "";
  // The last example asked for: an answer that arrives after a later click is
  // for an example nobody wants to see any more.
  let wanted = null;

  // An example that fails to load leaves the one that is shown as it is.
  const show = async (example) => {
    wanted = example;
    let text;
    try {
      text = await source(example);
    } catch (err) {
      console.warn(`could not load the example ${example.file}`, err);
      if (wanted === example) {
        els.select.value = els.file.dataset.file ?? example.file;
        setStatus("error", `could not load ${example.file}`);
      }
      return;
    }
    if (wanted !== example) return;

    shown = text;
    renderNumberedCode(els.source, text.replace(/\n$/, ""));
    els.source.scrollTo(0, 0);
    els.copy.disabled = false;
    els.file.textContent = `examples/${example.file}`;
    els.file.dataset.file = example.file;
    els.name.textContent = example.name;
    els.milestone.textContent = example.milestone ?? "?";
    els.milestone.hidden = false;
    els.description.textContent = example.description ?? "";
    els.select.value = example.file;
    for (const pill of els.pills.children) {
      const active = pill.dataset.file === example.file;
      pill.classList.toggle("active", active);
      pill.setAttribute("aria-pressed", String(active));
    }
    showCommands(example);
    els.lines.textContent = `${els.source.childElementCount} lines`;
    setStatus("ok", `${examples.length} examples · ${from}`);
  };

  const byFile = (file) => examples.find((e) => e.file === file);

  els.select.replaceChildren(
    ...examples.map((e) => new Option(`${e.name} — ${e.milestone ?? "?"}`, e.file)),
  );
  els.select.disabled = false;
  els.select.addEventListener("change", () => show(byFile(els.select.value)));

  const quick = QUICK_PILL_FILES.map(byFile).filter(Boolean);
  els.pills.replaceChildren(
    ...(quick.length > 0 ? quick : examples.slice(0, 4)).map((example) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "ide-pill";
      btn.dataset.file = example.file;
      btn.textContent = example.file;
      btn.addEventListener("click", () => show(example));
      return btn;
    }),
  );

  copyOnClick(els.copy, () => shown);
  await show(byFile(DEFAULT_EXAMPLE) ?? examples[0]);
}

initShowcase();
initExamples();
