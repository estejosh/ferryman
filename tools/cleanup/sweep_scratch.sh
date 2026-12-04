#!/usr/bin/env bash
# sweep_scratch.sh — delete stale Ferryman build and test scratch on grouchly.
#
# The safety net behind the standing "clean up after yourself" rule (SYSTEMDIRECTIVES
# v25). It removes only Ferryman-owned scratch that is (a) older than AGE_DAYS and
# (b) not open by any process, and it touches nothing else. It is meant to run nightly
# from grouchly n8n.
#
# Paths it may touch, and nothing else:
#   <ferry root>/tmp/runtime/*        per-order runtime scratch (test machines, TMPDIR)
#   <ferry root>/tmp/*-target         per-order cargo build copies (never cargo-target*)
#
# Usage:
#   sweep_scratch.sh [--dry-run] [--age-days N] [--verbose]
#
# Deleting is Tier 2: the first real run needs Josh's approval. Until then, run with
# --dry-run. With --dry-run nothing is deleted; it prints what it would free.

set -u

FERRY_ROOT="${FERRY_ROOT:-/mnt/nvme-storage/repos/ferry}"
AGE_DAYS=2
DRY_RUN=0
VERBOSE=0

usage() {
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run|-n)
            DRY_RUN=1
            ;;
        --age-days)
            AGE_DAYS="$2"
            shift
            ;;
        --verbose|-v)
            VERBOSE=1
            ;;
        --help|-h)
            usage
            exit 0
            ;;
        *)
            echo "sweep_scratch.sh: unknown argument: $1" >&2
            usage >&2
            exit 2
            ;;
    esac
    shift
done

TMP="$FERRY_ROOT/tmp"
RUNTIME="$TMP/runtime"

if [ ! -d "$TMP" ]; then
    echo "sweep_scratch.sh: no scratch folder at $TMP; nothing to sweep" >&2
    exit 0
fi

freed_kib=0
freed_entries=0

# human <path> — human-readable size of one entry, empty when it cannot be measured.
human() {
    du -sh "$1" 2>/dev/null | cut -f1
}

# kib <path> — disk usage of one entry in kibibytes, for the running total.
kib() {
    du -sk "$1" 2>/dev/null | cut -f1
}

# in_use <path> — 0 when some process has the path, or a file under it, open.
in_use() {
    local path="$1"
    # lsof: any open file anywhere under the path (recursive).
    if command -v lsof >/dev/null 2>&1; then
        if timeout 20 lsof +D "$path" 2>/dev/null | grep -q .; then
            return 0
        fi
    fi
    # fuser: the path itself is a process's cwd or otherwise in use.
    if command -v fuser >/dev/null 2>&1; then
        if fuser -s "$path" 2>/dev/null; then
            return 0
        fi
    fi
    return 1
}

# sweep_entry <path> — remove one stale entry, or say that it would be removed.
sweep_entry() {
    local path="$1"
    [ -e "$path" ] || return 0
    if in_use "$path"; then
        if [ "$VERBOSE" -eq 1 ]; then
            echo "skip (in use): $path"
        fi
        return 0
    fi
    local size n
    size=$(human "$path")
    n=$(kib "$path")
    if [ "$DRY_RUN" -eq 1 ]; then
        echo "would delete ${size:-?}  $path"
    else
        echo "deleted ${size:-?}  $path"
        rm -rf -- "$path"
    fi
    freed_kib=$((freed_kib + ${n:-0}))
    freed_entries=$((freed_entries + 1))
}

# Stale entries directly under tmp/runtime.
if [ -d "$RUNTIME" ]; then
    while IFS= read -r path; do
        sweep_entry "$path"
    done < <(find "$RUNTIME" -mindepth 1 -maxdepth 1 -mtime +"$AGE_DAYS" 2>/dev/null | sort)
fi

# Stale per-order cargo build copies: tmp/*-target, but never the shared
# `cargo-target*` cache that SYSTEMDIRECTIVES v25 tells agents to build in.
while IFS= read -r path; do
    sweep_entry "$path"
done < <(find "$TMP" -mindepth 1 -maxdepth 1 -name '*-target' ! -name 'cargo-target*' -mtime +"$AGE_DAYS" 2>/dev/null | sort)

if command -v numfmt >/dev/null 2>&1; then
    total=$(numfmt --to=iec $((freed_kib * 1024)))
else
    total="${freed_kib} KiB"
fi

if [ "$DRY_RUN" -eq 1 ]; then
    echo "dry run: $freed_entries entry/entries, $total would be freed"
else
    echo "freed $freed_entries entry/entries, $total"
fi
