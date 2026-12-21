#!/usr/bin/env sh
# Build or refresh the graphify code graph of crates/basewright-core.
# Optional tooling; see CLAUDE.md. Output goes to crates/basewright-core/graphify-out/ (git-ignored).
set -eu
cd "$(dirname "$0")/.."
if ! command -v graphify >/dev/null 2>&1; then
  echo "graphify is not installed. Install it with: uv tool install graphifyy (or pipx install graphifyy)" >&2
  exit 1
fi
graphify update crates/basewright-core --no-cluster
graphify cluster-only crates/basewright-core --no-label
echo "Graph: crates/basewright-core/graphify-out/ (open graph.html, read GRAPH_REPORT.md)"
