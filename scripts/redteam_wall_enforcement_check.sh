#!/bin/sh
# Red team, 29 Dec 2026: the client wall had no filesystem-level control.
#
# Exits NON-ZERO unless the engine spawn site and the GPU queue go through the wall
# (`confine`) and its behavioural tests pass: a non-walled worker's read of a dummy
# client file is refused, and a container mount that would show it is refused.
set -eu
OPS=crates/ferryman-ops/src
for site in agent.rs gpu_jobs.rs eval.rs; do
  grep -q 'confine::confine(' "$OPS/$site" 2>/dev/null || {
    echo "FAIL: $OPS/$site starts processes without the client wall."
    exit 1
  }
done
cargo test -p ferryman-ops --lib confine::
echo "ok: the client wall holds"
