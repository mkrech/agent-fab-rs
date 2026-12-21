// Writes what JSON.parse says of broken JSON, which agent-fab passes on for a .board/config.json that
// it cannot read: tests/fixtures/json-parse.json, each text with its message (null where it is valid).
// The texts are some by hand and every config of BASES with one character taken out, put in or
// changed. Run it again with another Node, whose words may differ:
//   node scripts/record-json.mjs
import { writeFileSync } from "node:fs";

const BASES = ['{"agent": "opencode", "zebra": false}', '{\n  "agent": "pi",\n  "list": [1, -2.5e3, true, null, "a\\"b\\u00e9"]\n}\n'];
const CHARS = ['"', ",", "}", "]", "{", "[", ":", "x", "t", "1", "0", "-", ".", "e", " ", "\n", "\r", "\\", "u", "\u0001", "é", "😀", "\uFEFF"];
const BY_HAND = [
  "", " ", "\t", "x", "nul", "tru", "NaN", "Infinity", "undefined", "[object Object]", '"abc', '"\\', '"\\u12', '"\\€"', '"\\é"',
  "-", "-x", "01", "-01", "1.", "1.x", "1e", "1e+", "1E-x", "[" + "[".repeat(300) + "]".repeat(300) + "]", "{}\r\n\r\n x",
  '{"a": 1,\n"b": x, "cccccccccccccccccccccccccccccccc": 1, "dddddddddddddddddddddddddddddd": 2}',
  `{"${"a".repeat(120)}": x}`, `{"a": 😀😀😀😀😀😀😀😀😀😀😀😀}`, "\uFEFF{}", '{"a":\u00a01}',
];

const texts = new Set(BY_HAND);
for (const base of BASES) {
  const units = [...base];
  for (let i = 0; i <= units.length; i++) {
    if (i < units.length) texts.add([...units.slice(0, i), ...units.slice(i + 1)].join(""));
    for (const c of CHARS) {
      texts.add([...units.slice(0, i), c, ...units.slice(i)].join(""));
      if (i < units.length) texts.add([...units.slice(0, i), c, ...units.slice(i + 1)].join(""));
    }
  }
}
const parsed = [...texts].map((text) => {
  try {
    JSON.parse(text);
    return { text, message: null };
  } catch (err) {
    // as it shows: half an emoji as U+FFFD
    return { text, message: err.message.toWellFormed() };
  }
});
writeFileSync(new URL("../tests/fixtures/json-parse.json", import.meta.url), `${JSON.stringify(parsed)}\n`);
console.log(`${parsed.length} texts, ${parsed.filter((p) => p.message).length} broken`);
