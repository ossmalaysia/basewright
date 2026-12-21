#!/bin/sh
# Basewright installer for Linux and macOS.
#   curl -fsSL https://raw.githubusercontent.com/ossmalaysia/basewright/main/install.sh | sh
# Options (environment): BASEWRIGHT_VERSION=v0.0.1  BASEWRIGHT_INSTALL_DIR=/path
set -eu

# Accept the earlier spelling when the new variable is unset.
basewright_env() {
  printenv "BASEWRIGHT_$1" || printenv "KEELSON_$1"
}

REPO="ossmalaysia/basewright"
os=$(uname -s)
arch=$(uname -m)
case "$os-$arch" in
  Linux-x86_64 | Linux-amd64) target="x86_64-unknown-linux-musl" ;;
  Darwin-arm64) target="aarch64-apple-darwin" ;;
  Darwin-x86_64) target="x86_64-apple-darwin" ;;
  *) echo "basewright: no prebuilt program for $os $arch. Build from source: https://github.com/$REPO#build-from-source" >&2; exit 1 ;;
esac

base=$(basewright_env DOWNLOAD_BASE || true)
version=$(basewright_env VERSION || true)
if [ -z "$base" ]; then
  if [ -n "$version" ]; then
    base="https://github.com/$REPO/releases/download/$version"
  else
    base="https://github.com/$REPO/releases/latest/download"
  fi
fi

dir=$(basewright_env INSTALL_DIR || true)
if [ -z "$dir" ]; then
  if [ "$(id -u)" = 0 ]; then
    dir="/usr/local/bin"
  else
    dir="$HOME/.local/bin"
  fi
fi

tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
echo "basewright: downloading basewright-$target"
# Downloads use HTTPS only. A plain-HTTP base is accepted only on this machine
# (the install test serves the files locally), and then without redirects.
fetch() {
  url=$1 dest=$2
  case "$url" in
    http://127.0.0.1:*|http://localhost:*) curl -fsS "$url" -o "$dest" ;;
    *) curl --proto '=https' --tlsv1.2 -fsSL "$url" -o "$dest" ;;
  esac
}
fetch "$base/basewright-$target" "$tmp/basewright"
fetch "$base/basewright-$target.sha256" "$tmp/basewright.sha256"

expected=$(cut -d' ' -f1 < "$tmp/basewright.sha256" | tr 'A-F' 'a-f')
if command -v sha256sum >/dev/null 2>&1; then
  actual=$(sha256sum "$tmp/basewright" | cut -d' ' -f1)
else
  actual=$(shasum -a 256 "$tmp/basewright" | cut -d' ' -f1)
fi
if [ -z "$expected" ] || [ "$expected" != "$actual" ]; then
  echo "basewright: checksum mismatch, not installing" >&2
  exit 1
fi

mkdir -p "$dir"
chmod +x "$tmp/basewright"
mv "$tmp/basewright" "$dir/basewright"
echo "basewright: installed $("$dir/basewright" --version) to $dir/basewright"
case ":$PATH:" in
  *":$dir:"*)
    echo "basewright: next, in an empty folder:  basewright serve"
    ;;
  *)
    # Not on PATH yet. Save it in the shell's startup file so new terminals
    # find basewright, and give a command that works in this terminal right now.
    case "${SHELL:-}" in
      */zsh) profile="$HOME/.zshrc" ;;
      */bash) if [ "$(uname -s)" = "Darwin" ]; then profile="$HOME/.bash_profile"; else profile="$HOME/.bashrc"; fi ;;
      *) profile="$HOME/.profile" ;;
    esac
    line="export PATH=\"$dir:\$PATH\""
    if ! grep -qsF "$line" "$profile"; then
      printf '\n# Added by the Basewright installer\n%s\n' "$line" >> "$profile"
      echo "basewright: added $dir to your PATH in $profile (new terminals)"
    fi
    echo "basewright: next, in an empty folder:  basewright serve"
    echo "basewright: in this terminal, run it as:  \"$dir/basewright\" serve   (or open a new terminal)"
    ;;
esac
