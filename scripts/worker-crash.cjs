// A crash of the Worker's program must answer the requests that were under way, and the next request must work.
// Run in crates/basewright-worker after its build, with NODE_PATH pointing at the existing local runtime's node_modules.
const { Miniflare, convertV4MiniflareOptions = x => x } = require("miniflare");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");

// The program asks for the time in every request. When one asks for a crash, that call fails once: like the program
// itself does after a panic or without memory (trap), or when its calls are too deep (stack).
const crashing = `
    import { Workspace as Real } from "./index.js";
    export { default } from "./index.js";
    const now = Date.now;
    const errors = { trap: () => new WebAssembly.RuntimeError("made-up"), stack: () => new RangeError("made-up") };
    let crash;
    Date.now = () => {
        const error = crash?.();
        crash = undefined;
        if (error) throw error;
        return now();
    };
    const seen = new Set();
    export class Workspace extends Real {
        fetch(request) {
            const asked = new URL(request.url).searchParams.get("crash");
            if (asked && !seen.has(request.url)) crash = errors[asked.split("-")[0]];
            seen.add(request.url);
            return super.fetch(request);
        }
    }
`;
const plain = 'export { default } from "./index.js";';

function worker(name, main, workspace) {
    return {
        name,
        modules: [
            { type: "ESModule", path: "main.js", contents: main },
            { type: "ESModule", path: "index.js", contents: readFileSync("build/index.js", "utf8") },
            { type: "CompiledWasm", path: "index_bg.wasm", contents: readFileSync("build/index_bg.wasm") },
        ],
        compatibilityDate: "2026-06-01",
        durableObjects: { WORKSPACE: { className: "Workspace", useSQLite: true, ...workspace } },
    };
}

async function check(place, workers, afterwards) {
    const runtime = new Miniflare(convertV4MiniflareOptions({ workers }));
    const ask = (path, method = "GET") => Promise.race([
        runtime.dispatchFetch("http://localhost" + path, { method }).then(async r => ({ status: r.status, text: await r.text() }), () => ({ status: "refused" })),
        new Promise(done => setTimeout(done, 10_000, { status: "no answer" })),
    ]);
    try {
        assert.equal((await ask("/healthz")).status, 200);
        for (const crash of ["trap-1", "stack-2", "trap-3"]) {
            for (const method of ["GET", "POST"]) {
                const answer = await ask(`/api/v1/meta?crash=${crash}-${method}`, method);
                afterwards(answer, method, `${place}, ${method} that met the crash ${crash}: ${JSON.stringify(answer)}`);
                assert.equal((await ask("/healthz")).status, 200, `${place}, the request after the crash ${crash}`);
            }
        }
    } finally {
        await runtime.dispose();
    }
}

(async () => {
    // Cloudflare may run the object beside the program that takes the requests: then the crash ends both.
    await check("together", [worker("app", crashing)], (answer, _method, said) =>
        assert(answer.status === 500 || answer.status === "refused", said));
    // Or in another place: then a request that only reads is asked again, and a change is answered in words.
    await check("apart", [worker("app", plain, { scriptName: "object" }), worker("object", crashing)], (answer, method, said) => {
        assert.equal(answer.status, method === "GET" ? 401 : 503, said);
        if (method === "POST") assert.match(JSON.parse(answer.text).error.message, /Check if your change was saved/);
    });
    console.log("ok: a crash is answered, and the next request works");
})().then(() => process.exit(0), error => { console.error(error); process.exit(1); });
