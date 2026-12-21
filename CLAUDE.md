# Basewright

## Code graph (graphify, opt-in)

A knowledge graph of the engine core (`crates/basewright-core`) can be built with
[graphify](https://github.com/Graphify-Labs/graphify). It is optional: nothing in the
build, tests or hooks needs it. To use it:

```bash
uv tool install graphifyy        # or: pipx install graphifyy
scripts/graphify-core.sh         # builds crates/basewright-core/graphify-out/ (AST only, no LLM, nothing leaves the machine)
```

When `crates/basewright-core/graphify-out/graph.json` exists:

- Use the graph before grepping or reading source for a structural question about core.
  Pass `--graph crates/basewright-core/graphify-out/graph.json` to every command:
  `graphify def NAME`, `graphify callers NAME` (add `--depth 3` for callers of callers),
  `graphify callees NAME`, `graphify chain FROM TO`, `graphify outline FILE`,
  `graphify explain "X"`, `graphify path "A" "B"`, `graphify query "<question>"`.
- The graph misses some Rust calls (macro bodies, fully qualified `crate::` paths).
  `callers` prints an rg cross-check for those; trust it over the graph.
- Read `graphify-out/GRAPH_REPORT.md` only for broad architecture review.
- After changing core, run `scripts/graphify-core.sh` again; it is incremental.
- The "import cycles" in the report are Rust parent/child modules using `super::`.
  They are not design problems.

The `/graphify` skill in `.claude/skills/graphify/` drives the full pipeline from Claude Code.
