#!/usr/bin/env node
// Stands in for pi in tests: `pi --mode rpc` whose model says what $FAKE_PI/answers.json has, one entry for
// each prompt. An entry may run a command first ("do"), say something ("say"), fail as a model does
// ("error"), end pi ("crash"), never answer ("hang"), not even to an abort ("deaf"), stop by itself ("aborted") or say half a character ("half"), refuse texts while it works ("refuse"),
// and open the dialogs of an extension, one after the other ("ask"): their answers are in $FAKE_PI/dialogs.jsonl.
// What it was told is in $FAKE_PI/told.jsonl, the model it was started with in started.jsonl, and what it was
// told while it worked in steered.jsonl: a steer as its message, a follow-up with its type.
import { spawnSync } from "node:child_process";
import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs";
import { createInterface } from "node:readline";

const dir = process.env.FAKE_PI, args = process.argv.slice(2);
const option = (name) => args[args.indexOf(name) + 1];
const out = (what) => process.stdout.write(`${JSON.stringify(what)}\n`);
const resumed = args.includes("--session");
// the model check of agent-fab's daemon: ok, and no answer of the scenario is used for it
const checks = args.includes("--no-session");
const file = resumed ? option("--session") : `${option("--session-dir")}/${process.pid}.jsonl`;
let text = "", prompts = 0, deaf = false, refuse = [], dialogs = [], finish;
const model = Object.fromEntries(["--provider", "--model", "--thinking"].filter((name) => args.includes(name)).map((name) => [name.slice(2), option(name)]));
if (!checks) appendFileSync(`${dir}/started.jsonl`, `${JSON.stringify(model)}\n`);

function prompt(message) {
  if (checks) {
    out({ type: "message_end", message: { role: "assistant", stopReason: "stop" } });
    return out({ type: "agent_settled", aborted: false });
  }
  const answers = JSON.parse(readFileSync(`${dir}/answers.json`, "utf8"));
  const told = existsSync(`${dir}/told.jsonl`) ? readFileSync(`${dir}/told.jsonl`, "utf8").split("\n").length - 1 : 0;
  const answer = answers[told] ?? { error: "no more answers" };
  appendFileSync(`${dir}/told.jsonl`, `${JSON.stringify({ name: option("--name"), session: prompts++ ? "open" : resumed ? "resumed" : "new", message })}\n`);
  if (answer.do) spawnSync("sh", ["-c", answer.do], { stdio: ["ignore", "ignore", "inherit"] });
  writeFileSync(file, "a session\n");
  if (answer.crash) process.exit(3);
  deaf = answer.deaf;
  refuse = answer.refuse ?? [];
  if (answer.hang) return;
  text = (answer.say ?? "ok") + (answer.half ? "\ud83d" : "");
  // nobody is there to answer it
  out({ type: "extension_ui_request", id: "q", method: "notify", message: "x" });
  finish = () => {
    out({ type: "message_end", message: answer.error ? { role: "assistant", stopReason: "error", errorMessage: answer.error } : { role: "assistant", stopReason: "stop" } });
    out({ type: "agent_settled", aborted: answer.aborted === true });
  };
  dialogs = (answer.ask ?? []).map((dialog, i) => ({ type: "extension_ui_request", id: `d${prompts}-${i}`, ...dialog }));
  next();
}

/** The next dialog, or the end of the prompt once they are answered */
function next() {
  const dialog = dialogs.shift();
  if (dialog) out(dialog);
  else finish?.();
}

createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, type, message, ...rest } = JSON.parse(line);
  if (type === "extension_ui_response") {
    appendFileSync(`${dir}/dialogs.jsonl`, `${JSON.stringify({ id, ...rest })}\n`);
    return next();
  }
  const data = { get_state: { sessionFile: file }, get_last_assistant_text: { text }, get_session_stats: { tokens: { total: 1 }, cost: 0 } }[type];
  const steering = type === "steer" || type === "follow_up";
  if (steering && refuse.includes(message)) return out({ type: "response", command: type, id, success: false, error: `refused: ${message}` });
  out({ type: "response", command: type, id, success: true, ...(data ? { data } : {}) });
  if (type === "prompt") prompt(message);
  if (steering) appendFileSync(`${dir}/steered.jsonl`, `${JSON.stringify(type === "steer" ? { message } : { type, message })}\n`);
  if (type === "abort" && !deaf) out({ type: "agent_settled", aborted: true });
}).on("close", () => process.exit(0));
