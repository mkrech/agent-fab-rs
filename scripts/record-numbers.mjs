// Writes how JS writes numbers as text, which agent-fab does for every number it answers or saves:
// tests/fixtures/numbers.tsv, each number's 64 bits in hex and String(number). The numbers are some by
// hand, numbers of every size from random bits, and decimals of 15 to 17 digits, where two candidates
// of the shortest digits can be as near (JS takes the even one). A seed keeps them the same:
//   node scripts/record-numbers.mjs
import { writeFileSync } from "node:fs";

let seed = 20251221;
const random = () => ((seed = (seed * 1103515245 + 12345) % 2 ** 31) / 2 ** 31);
const BY_HAND = [1000000000000000.2, 1234567890123456.2, -1113178120592002.3, 5e-324, 1.7976931348623157e308, 2 ** 53, 0.1 + 0.2, 1e21, 1e-7, 123e-20, 0.000001, 1e300 * 10];
const numbers = [...BY_HAND];
const view = new DataView(new ArrayBuffer(8));
for (let i = 0; i < 6000; i++) {
  view.setUint32(0, Math.floor(random() * 2 ** 32));
  view.setUint32(4, Math.floor(random() * 2 ** 32));
  const x = view.getFloat64(0);
  if (Number.isFinite(x)) numbers.push(x);
}
for (let i = 0; i < 6000; i++) {
  const digits = 15 + Math.floor(random() * 3);
  let text = String(1 + Math.floor(random() * 9));
  for (let d = 1; d < digits; d++) text += Math.floor(random() * 10);
  const point = Math.floor(random() * (digits + 1));
  const x = Number(`${text.slice(0, point)}.${text.slice(point)}e${Math.floor(random() * 40) - 20}`);
  numbers.push(random() < 0.5 ? x : -x);
}
const lines = numbers.map((x) => {
  view.setFloat64(0, x);
  const bits = view.getBigUint64(0).toString(16).padStart(16, "0");
  return `${bits}\t${String(x)}`;
});
writeFileSync(new URL("../tests/fixtures/numbers.tsv", import.meta.url), `${lines.join("\n")}\n`);
console.log(`${lines.length} numbers`);
