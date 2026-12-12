#!/usr/bin/env bash
# Clean-machine install smoke test: a stranger installs Ferryman and runs it once.
#
#   scripts/smoke-install.sh                 # install the latest release the public way
#   FERRY_BIN=target/release/ferry scripts/smoke-install.sh   # test a binary you built
#
# Everything happens under a fresh temp HOME (and USERPROFILE/APPDATA/LOCALAPPDATA on
# Windows), so nothing of the operator's own root, config or keys is seen or touched.
# Runs on Linux, macOS and Windows (Git Bash). Exit 0 = a stranger's install works.
set -euo pipefail

say()  { printf 'smoke: %s\n' "$*"; }
fail() { printf 'smoke: FAIL: %s\n' "$*" >&2; exit 1; }

repo="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
case "$(uname -s)" in MINGW*|MSYS*|CYGWIN*) win=1 ;; *) win=0 ;; esac
command -v timeout >/dev/null || timeout() { shift; "$@"; }   # macOS has none
native() { if [ "$win" = 1 ]; then cygpath -w "$1"; else printf '%s' "$1"; fi; }

home="$work/home"
mkdir -p "$home/AppData/Roaming" "$home/AppData/Local" "$home/tmp" "$home/project"
export HOME; HOME="$(native "$home")"
export USERPROFILE="$HOME" APPDATA="$(native "$home/AppData/Roaming")" \
  LOCALAPPDATA="$(native "$home/AppData/Local")" TMPDIR="$home/tmp" \
  XDG_CONFIG_HOME="$home/.config" XDG_DATA_HOME="$home/.local/share"
bin_under_test="${FERRY_BIN:-}"
for v in $(env | grep -o -E '^FERRY[A-Z_]*' || true); do unset "$v"; done
bindir="$home/bin"
mkdir -p "$bindir"
export PATH="$bindir:$PATH"

ferry_exe="$bindir/ferry"
cleanup() {
  [ -n "${dash:-}" ] && { kill "$dash"; wait "$dash"; } 2>/dev/null || true
  [ -x "$ferry_exe" ] && (cd "$home/project" && "$ferry_exe" syncthing stop >/dev/null 2>&1) || true
  cd /
  # Syncthing stops asynchronously and Windows keeps its files locked until it has.
  [ "${KEEP:-}" = 1 ] && { say "kept $work"; return 0; }
  for _ in 1 2 3 4 5 6 7 8 9 10; do rm -rf "$work" 2>/dev/null && break; sleep 2; done
  return 0
}
trap cleanup EXIT

# 1. Install, exactly as the README says (or the binary under test).
if [ -n "$bin_under_test" ]; then
  cp "$bin_under_test" "$bindir/"
elif [ "$win" = 1 ]; then
  # FERRYMAN_NO_MODIFY_PATH: a test must not leave an entry in the real user's PATH.
  FERRYMAN_BINDIR="$(native "$bindir")" FERRYMAN_NO_MODIFY_PATH=1 \
    powershell -NoProfile -ExecutionPolicy Bypass -File "$(native "$repo/scripts/install.ps1")"
else
  FERRYMAN_BINDIR="$bindir" sh "$repo/scripts/install.sh"
fi
[ "$win" = 1 ] && ferry_exe="$bindir/ferry.exe"
[ -x "$ferry_exe" ] || fail "installer left no ferry in $bindir"
say "installed: $("$ferry_exe" --version)"

# 2. First run in a brand-new project. Captured through a pipe on purpose: an agent's
# shell tool reads it that way, and a child that keeps the pipe open hangs the agent.
# SMOKE_SYNCTHING=1 turns Syncthing on first, so enable starts (and may install) it.
if [ "${SMOKE_SYNCTHING:-}" = 1 ]; then
  "$ferry_exe" root init "$(native "$home/ferry")" >/dev/null
  printf '[syncthing]\nenabled = true\n' >"$home/ferry/ferry.toml"
fi
cd "$home/project"
git init -q . && git -c user.name=s -c user.email=s@example.invalid commit -q --allow-empty -m init
out="$(timeout 300 "$ferry_exe" enable --json --email smoke@example.com </dev/null)" \
  || fail "ferry enable failed or hung (exit $?)"
printf '%s' "$out" | grep -q '"enabled": true' || fail "enable did not report enabled: $out"
if [ "${SMOKE_SYNCTHING:-}" = 1 ]; then
  printf '%s' "$out" | grep -q '"available": true' || fail "Syncthing not available: $out"
fi
say "enable ok"

# 3. Safe to run twice.
again="$(timeout 300 "$ferry_exe" enable --json --email smoke@example.com </dev/null)" \
  || fail "second ferry enable failed"
printf '%s' "$again" | grep -q '"already_configured": true' || fail "second enable did not see the first: $again"
say "re-run ok"

# 4. The machine says it can run a task.
# A stand-in engine, so doctor finds one on a clean runner.
printf '#!/bin/sh\necho "smoke test engine"\n' >"$bindir/claude"
chmod +x "$bindir/claude"
doc="$(timeout 120 "$ferry_exe" doctor </dev/null 2>&1)" || fail "ferry doctor failed: $doc"
printf '%s' "$doc" | grep -q '^ready' || fail "doctor not ready: $doc"
say "doctor ok"

# 5. The dashboard serves its page.
port=$((20000 + RANDOM % 20000))
"$ferry_exe" dashboard --port "$port" --no-open </dev/null >"$work/dash.log" 2>&1 &
dash=$!
page=""
for _ in $(seq 60); do
  page="$(curl -fsS "http://127.0.0.1:$port/" 2>/dev/null || true)"
  [ -n "$page" ] && break
  sleep 1
done
case "$page" in *'<title>Ferryman</title>'*) ;; *) false ;; esac \
  || fail "dashboard did not answer on $port: $(cat "$work/dash.log")"
say "dashboard ok"

say "PASS"
