// Checks the "Started or failed?" code node of allowance-hourly.json. Run: node deploy/n8n/allowance-hourly.test.mjs
import { readFileSync } from "node:fs";
import assert from "node:assert/strict";

const wf = JSON.parse(readFileSync(new URL("./allowance-hourly.json", import.meta.url), "utf8"));
const js = wf.nodes.find((n) => n.type === "n8n-nodes-base.code").parameters.jsCode;
const node = new Function("$input", "$getWorkflowStaticData", "console", js);
const quiet = { log() {} };
const run = (json, s = {}) => node({ first: () => ({ json }) }, () => s, quiet);

assert.deepEqual(run({ stdout: '{"started":false}\nHTTP 200' }), []);
assert.equal(run({ stdout: '{"started":true,"message":"Burner on: Claude weekly 40% left"}\nHTTP 200' })[0].json.text,
  "Burner on: Claude weekly 40% left");
assert.match(run({ stdout: '{"started":true}\nHTTP 200' })[0].json.text, /started the burner/);
assert.deepEqual(run({ stdout: "Not Found\nHTTP 404" }), []);
assert.deepEqual(run({ error: "Command failed: oshha@beastly: Permission denied (publickey)." }), []);
const s = {};
assert.match(run({ stdout: "boom\nHTTP 500" }, s)[0].json.text, /HTTP 500/);
assert.deepEqual(run({ stdout: "boom\nHTTP 500" }, s), [], "second alert inside 6h is dropped");
assert.match(run({ error: "Command failed: ssh: connect to host beastly port 22: timed out" }, {})[0].json.text, /no answer/);
console.log("ok");
