// A crash of the Worker's program must answer the requests that were under way, and the next request must work.
// Run in crates/basewright-worker after its build, with NODE_PATH pointing at the existing local runtime's node_modules.
const { Miniflare, convertV4MiniflareOptions = x => x } = require("miniflare");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");

// The program asks for the time in every request. At /trap and /stack that call fails like the program itself does
// after a panic or without memory, and when its calls are too deep.
const main = `
    import { Workspace as Real } from "./index.js";
    export { default } from "./index.js";
    const now = Date.now;
    const errors = { "/trap": () => new WebAssembly.RuntimeError("made-up"), "/stack": () => new RangeError("made-up") };
    let crash;
    Date.now = () => {
        const error = crash?.();
        crash = undefined;
        if (error) throw error;
        return now();
    };
    export class Workspace extends Real {
        fetch(request) {
            crash = errors[new URL(request.url).pathname];
            return super.fetch(request);
        }
    }
`;

async function check() {
    const runtime = new Miniflare(convertV4MiniflareOptions({
        modules: [
            { type: "ESModule", path: "main.js", contents: main },
            { type: "ESModule", path: "index.js", contents: readFileSync("build/index.js", "utf8") },
            { type: "CompiledWasm", path: "index_bg.wasm", contents: readFileSync("build/index_bg.wasm") },
        ],
        compatibilityDate: "2026-06-01",
        durableObjects: { WORKSPACE: { className: "Workspace", useSQLite: true } },
    }));
    const ask = async path => {
        const answer = await Promise.race([
            runtime.dispatchFetch("http://localhost" + path).then(async r => { await r.arrayBuffer(); return r.status; }, () => "refused"),
            new Promise(done => setTimeout(done, 10_000, "no answer")),
        ]);
        return answer;
    };
    try {
        assert.equal(await ask("/healthz"), 200);
        for (const crash of ["/trap", "/stack", "/trap"]) {
            const crashed = await ask(crash);
            assert(crashed === 500 || crashed === "refused", `the request that met the crash at ${crash}: ${crashed}`);
            assert.equal(await ask("/healthz"), 200, `the request after the crash at ${crash}`);
        }
        console.log("ok: a crash is answered, and the next request works");
    } finally {
        await runtime.dispose();
    }
}

check().then(() => process.exit(0), error => { console.error(error); process.exit(1); });
