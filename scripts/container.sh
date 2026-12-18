#!/bin/sh
set -eu

basewright_env() {
  printenv "BASEWRIGHT_$1" || printenv "KEELSON_$1"
}

port=$(basewright_env PORT || true)
exec wget -qO /dev/null "http://127.0.0.1:${port:-${PORT:-8080}}/healthz"
