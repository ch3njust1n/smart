import fs from "node:fs";
const {instance} = await WebAssembly.instantiate(fs.readFileSync(process.argv[2]));
const api = instance.exports;
const encoder = new TextEncoder(), decoder = new TextDecoder("utf-8", { fatal: true });
function call(fn, ...args) {
  const owned = [];
  try {
    const pointers = args.map(s => {
      if (typeof s === "number") return s;
      const data = encoder.encode(s + "\0");
      const p = api.smart_alloc(data.length);
      owned.push([p, data.length]);
      new Uint8Array(api.memory.buffer, p, data.length).set(data);
      return p;
    });
    const p = api[fn](...pointers);
    if (!p) throw Error(fn);
    if (fn === "smart_runtime_new") return p;
    try {
      const mem = new Uint8Array(api.memory.buffer);
      const end = mem.indexOf(0, p);
      if (end < 0) throw Error("unterminated result");
      return decoder.decode(mem.subarray(p, end));
    } finally { api.smart_free_str(p); }
  } finally {
    for (const [p, n] of owned) api.smart_dealloc(p, n);
  }
}
const [key,...lines] = fs.readFileSync(0, "utf8").trimEnd().split("\n");
const h = call("smart_runtime_new", key);
const names = { R:"smart_register_envelope", S:"smart_stage_patch", A:"smart_activate_patch", I:"smart_invoke" };
try {
  for (const line of lines) {
    const [op,...args] = line.split("\t");
    if (op === "I") args.push("{}");
    console.log(call(names[op], h, ...args));
    if (op === "A") global.gc();
  }
} finally { api.smart_runtime_free(h); }
