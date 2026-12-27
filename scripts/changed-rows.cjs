// Run with NODE_PATH pointing at the existing local runtime's node_modules.
const { Miniflare, convertV4MiniflareOptions = x => x } = require("miniflare");
const assert = require("node:assert/strict");

async function main() {
    const runtime = new Miniflare(convertV4MiniflareOptions({
        modules: true,
        compatibilityDate: "2026-06-01",
        durableObjects: { TEST: { className: "Counts", useSQLite: true } },
        script: `
            import { DurableObject } from "cloudflare:workers";
            export default {};
            export class Counts extends DurableObject {
                async fetch() {
                    const sql = this.ctx.storage.sql;
                    const results = [];
                    const schema = /^\\s*(CREATE|ALTER|DROP)(?:\\s|$)/i;
                    function check(statement, expected) {
                        const cursor = sql.exec(statement);
                        cursor.toArray();
                        const written = cursor.rowsWritten;
                        const count = written && !schema.test(statement) ? sql.exec("SELECT changes()").raw().next().value[0] : 0;
                        results.push({statement, written, count, expected});
                    }
                    for (const table of ["plain", "indexed"]) {
                        check("CREATE TABLE " + table + " (id TEXT, v INTEGER)", 0);
                        if (table === "indexed") {
                            check("CREATE INDEX by_value ON indexed(v)", 0);
                            check("CREATE UNIQUE INDEX by_id ON indexed(id)", 0);
                        }
                        check("INSERT INTO " + table + " VALUES ('a',1),('b',2),('c',3)", 3);
                        check("SELECT * FROM " + table, 0);
                        check("UPDATE " + table + " SET v=4 WHERE id='a' RETURNING id", 1);
                        check("PRAGMA table_info(" + table + ")", 0);
                        check("UPDATE " + table + " SET v=5 WHERE v<4", 2);
                        check("UPDATE " + table + " SET v=6 WHERE id='missing'", 0);
                        check("INSERT INTO " + table + " (rowid,id,v) VALUES (1,'a',9) ON CONFLICT DO NOTHING", 0);
                        check("DELETE FROM " + table + " WHERE id='a'", 1);
                        check("DELETE FROM " + table + " WHERE id='a'", 0);
                        check("DELETE FROM " + table, 2);
                    }
                    check("REPLACE INTO indexed VALUES ('d',1)", 1);
                    check("  aLtEr TABLE indexed ADD COLUMN extra TEXT", 0);
                    check("WITH c(x) AS (SELECT 1) DELETE FROM indexed WHERE v IN (SELECT x FROM c)", 1);
                    check("drop table indexed", 0);
                    check("CREATE TABLE suspended (name TEXT PRIMARY KEY)", 0);
                    check("INSERT INTO suspended VALUES ('one')", 1);
                    check("CREATE TABLE audit (name TEXT)", 0);
                    check("CREATE TRIGGER log_delete AFTER DELETE ON suspended BEGIN INSERT INTO audit VALUES (old.name); END", 0);
                    check("DELETE FROM suspended WHERE name='one'", 1);
                    check("DELETE FROM suspended WHERE name='one'", 0);
                    check("DELETE FROM audit", 1);
                    return Response.json(results);
                }
            }
        `,
    }));
    try {
        const ns = await runtime.getDurableObjectNamespace("TEST");
        const response = await ns.get(ns.newUniqueId()).fetch("http://localhost/");
        const results = await response.json();
        for (const row of results) assert.equal(row.count, row.expected, row.statement);
        assert(results.some(row => row.written > row.count && row.count > 0), "expected extra index writes");
        console.log("ok   " + results.length + " direct row counts");
    } finally {
        await runtime.dispose();
    }
}

main().catch(error => {
    console.error(error);
    process.exitCode = 1;
});
