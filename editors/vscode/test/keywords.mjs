// Every word that the compiler knows has its place in the grammar, and every word in the grammar is one that the
// compiler knows. The words come from the compiler's sources, so a new keyword or builtin fails here.
import assert from "node:assert/strict";
import fs from "node:fs";
import { loadGrammar, repository, source } from "./textmate.mjs";

// The lines of one function: up to the brace that is indented like its `fn`.
function body(file, name) {
  const text = fs.readFileSync(new URL(`compiler/${file}`, repository), "utf8");
  const found = [...text.matchAll(new RegExp(`^( *)(?:pub )?fn ${name}\\([^;{]*{\\n[^]*?^\\1}$`, "gm"))];
  assert.equal(found.length, 1, `compiler/${file} has one \`fn ${name}\``);
  return found[0][0].replaceAll(/#.*/g, "");
}

function strings(file, ...names) {
  const words = names.flatMap((name) => {
    const found = [...body(file, name).matchAll(/"(\w+)"/g)].map(([, word]) => word);
    assert.notEqual(found.length, 0, `\`${name}\` in compiler/${file} has no words`);
    return found;
  });
  return [...new Set(words)];
}

// The words between which a rule chooses: its last `(a|b|c)`.
function words(rule) {
  const list = /\((\w+(?:\|\w+)*)\)(?!.*\(\w+(?:\|\w+)*\))/.exec(source.repository[rule].match);
  assert.ok(list, `the rule ${rule} has a list of words`);
  return list[1].split("|");
}

const same = (rules, expected) => {
  const actual = rules.flatMap(words);
  assert.deepEqual(actual.toSorted(), expected.toSorted(), `${rules.join(", ")} against the compiler`);
};

const KEYWORDS =
  ["declaration", "modifier", "control", "import", "word-operator", "deprecated", "reserved", "constant", "result"];
const keywords = strings("lexer/token.ty", "lookup_keyword");
same(KEYWORDS, keywords);
same(["reflection"], strings("parser/meta_exprs.ty", "is_meta_primitive", "is_const_iterable"));
same(["attribute"], strings("parser/meta_exprs.ty", "parse_at_stmt"));
same(["build"], strings("parser/reflect.ty", "at_const_build"));
same(["builtin-type"], [...strings("sema/types_defs.ty", "is_builtin_type"), "Result"]);
same(["builtin-function"], strings("sema/exprs_names.ty", "is_builtin"));

// What may come after `const`, by the names of the tokens.
const arms = body("lexer/token.ty", "lookup_keyword").matchAll(/"(\w+)" => { return TokenKind\.(\w+); }/g);
const kinds = new Map([...arms].map(([, word, kind]) => [kind, word]));
assert.equal(kinds.size, keywords.length);
const after = [...body("parser/reflect.ty", "parse_const_stmt").matchAll(/token_kind_eq\(k1, TokenKind\.(\w+)\)/g)];
same(["compile-time"], after.map(([, kind]) => kinds.get(kind)));

// A rule that has a word is of no use when another one takes the word first.
const grammar = await loadGrammar();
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
