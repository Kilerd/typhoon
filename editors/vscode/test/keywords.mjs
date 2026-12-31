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

// `match text { "a" | "b" => { return x; } … _ => { return y; } }`, as pairs of a word and what is returned for it.
function arms(name, where) {
  const at = `\`${name}\` in compiler/${where}`;
  const whole = /^match \w+ {\s*([^]*?)\s*_ => { return \w+; }\s*}$/.exec(body(name, where));
  assert.ok(whole, `${at} is one \`match\` with a last arm for the rest`);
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

const matched = (name, where) => arms(name, where).map(([word]) => word);

// The words that `name` is compared with. Every quote and every use of `name` in an operator is part of such a
// comparison.
function compared(name, where) {
  const text = body(name, where);
  const known = new RegExp(`\\bname [=!]= (?:${STRING})|\\bname is None\\b|\\blet name = `, "g");
  const unknown = /["']|\bname\s*(?:[=!<>]=?|\b(?:in|not|is)\b)/;
  assert.doesNotMatch(text.replaceAll(known, ""), unknown, `\`${name}\` in compiler/${where} compares \`name\` with words`);
  return unique(wordsOf(text), name);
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

// Any other rule with letters in it could bring in words that nobody looks at. These have none, or not as words.
const OTHERS = /^(comment|code|number|capitalized|(string|bytes|fstring|escape|hole|group)(-.*)?)$/;
for (const rule of Object.keys(source.repository)) assert.ok(FORMS[rule] || OTHERS.test(rule), `the rule ${rule} is known`);
for (const pattern of [...source.patterns, ...source.repository.code.patterns]) {
  assert.deepEqual(Object.keys(pattern), ["include"]);
}

const same = (rules, expected) => {
  const actual = rules.flatMap(words);
  assert.deepEqual(actual.toSorted(), expected.toSorted(), `${rules.join(", ")} against the compiler`);
};

const keywords = arms("lookup_keyword", "lexer/token.ty");
same(KEYWORDS, keywords.map(([word]) => word));
const reflection = ["is_meta_primitive", "is_const_iterable"].flatMap((name) => compared(name, "parser/meta_exprs.ty"));
same(["reflection"], reflection);
same(["attribute"], compared("parse_at_stmt", "parser/meta_exprs.ty"));
same(["build"], compared("at_const_build", "parser/reflect.ty"));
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
const after = [...next.matchAll(/token_kind_eq\(k1, (TokenKind\.\w+)\)/g)];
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
