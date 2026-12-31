// Every word that the compiler knows has its place in the grammar, and every word in the grammar is one that the
// compiler knows. The words come from the compiler's sources, so a new keyword or builtin fails here. Both sides are
// read as a whole: what does not have the form that is known here fails too, instead of being left out.
//
//     node test/keywords.mjs [REPOSITORY [GRAMMAR]]
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { loadGrammar, repository, source as ours } from "./textmate.mjs";

const [root = fileURLToPath(repository), file] = process.argv.slice(2);
const source = file ? JSON.parse(fs.readFileSync(file, "utf8")) : ours;

const STRING = String.raw`"\w+"|'\w+'`;
const wordsOf = (text) => [...text.matchAll(new RegExp(STRING, "g"))].map(([word]) => word.slice(1, -1));

// The lines of one function without its first and last: up to the brace that is indented like its `fn`.
function body(name, where) {
  const text = fs.readFileSync(path.join(root, "compiler", where), "utf8");
  const found = [...text.matchAll(new RegExp(`^( *)(?:pub )?fn ${name}\\([^;{]*{\\n([^]*?)^\\1}$`, "gm"))];
  assert.equal(found.length, 1, `compiler/${where} has one \`fn ${name}\``);
  return found[0][2].replaceAll(/#.*/g, "").trim();
}

function unique(words, name) {
  assert.notEqual(words.length, 0, `\`${name}\` has words`);
  assert.equal(new Set(words).size, words.length, `\`${name}\` has every word once`);
  return words;
}

// `match text { "a" | "b" => { return x; } … _ => { return OTHER; } }`, as pairs of a word and what is returned for it.
function arms(name, where, other) {
  const at = `\`${name}\` in compiler/${where}`;
  const whole = /^match \w+ {\s*([^]*?)\s*_ => { return (\w+); }\s*}$/.exec(body(name, where));
  assert.ok(whole, `${at} is one \`match\` with a last arm for the rest`);
  assert.equal(whole[2], other, `${at} says ${other} for any other word`);
  const arm = new RegExp(`((?:${STRING})(?:\\s*\\|\\s*(?:${STRING}))*)\\s*=>\\s*{ return ([\\w.]+); }\\s*`, "y");
  const pairs = [];
  while (arm.lastIndex < whole[1].length) {
    const { lastIndex } = arm;
    const found = arm.exec(whole[1]);
    assert.ok(found, `${at} has an arm of another form: ${whole[1].slice(lastIndex).split("\n")[0]}`);
    pairs.push(...wordsOf(found[1]).map((word) => [word, found[2]]));
  }
  unique(pairs.map(([word]) => word), name);
  return pairs;
}

// The words for which such a function says True.
function matched(name, where) {
  const pairs = arms(name, where, "False");
  for (const [word, value] of pairs) assert.equal(value, "True", `\`${name}\` in compiler/${where} knows ${word}`);
  return pairs.map(([word]) => word);
}

// The words of `name == "a" or name == "b" …` in the one place of a function that `around` describes, with WORDS for
// the comparisons. Nothing else in the function has quotes or tells names apart.
function compared(name, where, around, operator = "==") {
  const text = body(name, where).replaceAll(/\s+/g, " ");
  const at = `\`${name}\` in compiler/${where}`;
  const one = `name ${operator} (?:${STRING})`;
  const place = around.replaceAll(/[;(){}.]/g, "\\$&").replace("WORDS", `(${one}(?: or ${one})*)`);
  const found = [...text.matchAll(new RegExp(place, "g"))];
  assert.equal(found.length, 1, `${at} has \`${around}\` once, with comparisons of \`name\``);
  const rest = text.replace(found[0][0], "").replaceAll(/\bname is None\b|\blet name = /g, "");
  assert.doesNotMatch(rest, /["']|\bname\s*(?:[=!<>]=?|\b(?:in|not|is)\b)/, `${at} compares \`name\` nowhere else`);
  return unique(wordsOf(found[0][1]), name);
}

// What stands around the list of words in each rule that has one, and nothing else is in it.
const KEYWORDS =
  ["declaration", "modifier", "control", "import", "word-operator", "deprecated", "reserved", "constant", "result"];
const FORMS = {
  ...Object.fromEntries(KEYWORDS.map((rule) => [rule, [String.raw`\b(`, String.raw`)\b`]])),
  reflection: ["@(", String.raw`)\b`],
  attribute: ["@(", String.raw`)\b`],
  "builtin-type": [String.raw`(?<!\.)\b(`, String.raw`)\b`],
  "builtin-function": [String.raw`(?<!\.)\b(`, String.raw`)(?=\()`],
  "compile-time": [String.raw`\b(const)\s++(`, String.raw`)\b`],
  build: [String.raw`\b(const)\s++(`, String.raw`)\b(?!\s*+[:=])`],
  "function-name": [String.raw`\b(`, String.raw`)\s++([A-Za-z_][A-Za-z0-9_]*+)`],
  "type-name": [String.raw`\b(`, String.raw`)\s++([A-Za-z_][A-Za-z0-9_]*+)`],
  self: [String.raw`\b`, String.raw`\b`],
  "self-type": [String.raw`\b`, String.raw`\b`],
};
function words(rule) {
  const { match, begin, patterns } = source.repository[rule];
  const [before, behind] = FORMS[rule];
  const hasForm = !begin && !patterns && match.startsWith(before) && match.endsWith(behind);
  assert.ok(hasForm, `the rule ${rule} has the form that is known here`);
  const list = match.slice(before.length, match.length - behind.length);
  assert.match(list, /^\w+(\|\w+)*$/, `the rule ${rule} chooses between words`);
  return unique(list.split("|"), rule);
}

// The other rules. There are no words in them, only the prefix of a literal and the letter after a backslash, and they
// say of nothing that it is a word: their scopes are those of comments and literals. `capitalized` is for any name.
const QUOTED = ["string", "bytes", "fstring", "hole", "group"].flatMap((rule) => [`${rule}-double`, `${rule}-single`]);
const OTHERS = ["comment", "string", "escape", "escape-plain", "escape-unknown", "bytes-text", "fstring-text", "code"];
OTHERS.push("number", "capitalized", ...QUOTED);
assert.deepEqual(Object.keys(source).toSorted(), ["fileTypes", "name", "patterns", "repository", "scopeName"]);
assert.deepEqual(Object.keys(source.repository).toSorted(), [...Object.keys(FORMS), ...OTHERS].toSorted(), "the rules");
const CAPITALIZED = { name: "entity.name.type.typhoon", match: String.raw`\b[A-Z][A-Za-z0-9_]*+` };
assert.deepEqual(source.repository.capitalized, CAPITALIZED);
for (const pattern of [...source.patterns, ...source.repository.code.patterns]) {
  assert.deepEqual(Object.keys(pattern), ["include"], "a rule has its place in the repository, where it has a name");
}
const KEYS = /^(comment|name|contentName|match|begin|end|captures|beginCaptures|endCaptures|patterns|include|\d+)$/;
const KEYS_OF_WORDS = /^(comment|name|match|captures|\d+)$/;
const LITERALS = ["comment", "string", "punctuation", "meta", "constant.character", "constant.numeric"];
LITERALS.push("constant.other.format-spec", "invalid.illegal", "storage.type.string");
const SCOPE = new RegExp(`^(${LITERALS.join("|").replaceAll(".", "\\.")})\\.[\\w.-]+$`);
function check(rule, node) {
  for (const [key, value] of Object.entries(node)) {
    if (!Array.isArray(node)) assert.match(key, FORMS[rule] ? KEYS_OF_WORDS : KEYS, `the rule ${rule}`);
    if (/^(name|contentName)$/.test(key) && !FORMS[rule] && rule !== "capitalized") {
      assert.match(value, SCOPE, `the rule ${rule} is not for words`);
    }
    if (key === "include") {
      assert.ok(value[0] === "#" && Object.hasOwn(source.repository, value.slice(1)), `the rule ${rule}: ${value}`);
    }
    if (typeof value === "object") check(rule, value);
    else if (["match", "begin", "end"].includes(key) && !(FORMS[rule] && node === source.repository[rule])) {
      const plain = value.replace(/^\\b\([bf]\)\(["']\)$/, "").replaceAll(/\\\\[ux]|\\.|\[(?:[^\]\\]|\\.)*\]/g, "");
      assert.doesNotMatch(plain, /[A-Za-z]/, `the rule ${rule} has no word in ${value}`);
    }
  }
}
check("patterns", source.patterns);
for (const [rule, node] of Object.entries(source.repository)) check(rule, node);

const same = (rules, expected) => {
  const actual = rules.flatMap(words);
  assert.deepEqual(actual.toSorted(), expected.toSorted(), `${rules.join(", ")} against the compiler`);
};

const keywords = arms("lookup_keyword", "lexer/token.ty", "None");
for (const [word, kind] of keywords) {
  assert.match(kind, new RegExp(`^TokenKind\\.(Kw)?${word}$`, "i"), `\`${word}\` has a token of its own`);
}
same(KEYWORDS, keywords.map(([word]) => word));
const META = "parser/meta_exprs.ty";
const reflection = ["is_meta_primitive", "is_const_iterable"].flatMap((name) => compared(name, META, "return WORDS;"));
same(["reflection"], reflection);
same(["attribute"], compared("parse_at_stmt", META, "if WORDS { return self.reject_nested_attribute(); }"));
same(["build"], compared("at_const_build", "parser/reflect.ty", "if name is None or WORDS { return False; }", "!="));
same(["builtin-type"], [...matched("is_builtin_type", "sema/types_defs.ty"), "Result"]);
same(["builtin-function"], matched("is_builtin", "sema/exprs_names.ty"));
same(["self"], ["self"]);
same(["self-type"], ["Self"]);
const declarations = words("declaration");
for (const word of [...words("function-name"), ...words("type-name")]) assert.ok(declarations.includes(word), word);

// What may come after `const`, by the names of the tokens.
const kinds = new Map(keywords.map(([word, kind]) => [kind, word]));
assert.equal(kinds.size, keywords.length);
const next = body("parse_const_stmt", "parser/reflect.ty").replace("let k1 = self.peek_at(1);", "");
const after = [...next.matchAll(/\bif token_kind_eq\(k1, (TokenKind\.\w+)\) {/g)];
assert.equal(after.length, next.match(/\bk1\b/g).length, "every use of `k1` compares it with a token");
same(["compile-time"], after.map(([, kind]) => kinds.get(kind)));

// A rule that has a word is of no use when another one takes the word first.
const grammar = await loadGrammar(source);
const around = { reflection: ["@", "("], attribute: ["@", "("], "builtin-function": ["", "("] };
let count = 0;
for (const rule of [...KEYWORDS, "reflection", "attribute", "builtin-type", "builtin-function"]) {
  const [before, behind] = around[rule] ?? ["", ""];
  for (const word of words(rule)) {
    const line = ` ${before}${word}${behind} `;
    const token = grammar.tokenizeLine(line, null).tokens.find(({ endIndex }) => endIndex > 1);
    const where = `\`${line.trim()}\` by the rule ${rule}`;
    assert.deepEqual(token.scopes, [source.scopeName, source.repository[rule].name], where);
    assert.equal(line.slice(token.startIndex, token.endIndex), before + word, where);
    count++;
  }
}
console.log(`${count} words are the same in the compiler and in the grammar`);
