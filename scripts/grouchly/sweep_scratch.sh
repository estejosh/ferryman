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
#   /mnt/nvme-storage/ferrytest-tmp/fastlane/*   the merge lane's test temp folder (it cleans up
#                                     after itself; this is for a pass that was killed)
# With --builds (selfheal runs it when a disk is over 90%; Josh, q210), also, at any age:
#   <ferry root>/tmp/cargo-target*    the shared cargo caches (rebuilt on the next build)
#   <shared cargo root>/*             the shared cargo cache on grouchly (/mnt/nvme-storage/cargo-target)
#   <ferry root>/repos/*/target, <ferry root>/work/*/*/target   build output in checkouts
#   any other cargo target dir (.rustc_info.json at its top) under <ferry root>/{tmp,repos,work},
#   up to 5 levels down: per-job build copies such as tmp/<job>/target (Josh, 22 Dec: the sweep
#   missed 114 GB of these, 72 GB in tmp/fastlane/_target alone)
# On every run, whatever the disk: the shared build folders under <shared cargo root> are held to
# LIMIT_GB each and CAP_GB together, the least recently used going first, never one in use
# (Josh, 22 Dec: one build folder per project, with a size limit, on the nvme).
# and only while no cargo or rustc process is running on the machine.
# Incremental caches (*/debug/incremental, */release/incremental) under EVERY cargo target dir
# on the disk (found under INCR_SCAN_ROOT, default /mnt/nvme-storage; a dir counts as a cargo
# target when its profile dir's parent, or that parent's parent, has .rustc_info.json or
# CACHEDIR.TAG) are swept on every run, one at a time, and only when no process of this user
# has the folder as its cwd or a file under it open. That check is per folder, so a running
# build does not block the others. If /proc cannot be read in full, every folder counts as
# open and nothing is deleted (see open_targets).
#
# Usage:
#   sweep_scratch.sh [--dry-run] [--builds] [--age-days N] [--verbose]
#
# Standing approval (SYSTEMDIRECTIVES v26; Josh, q210). With --dry-run nothing is deleted;
# it prints what it would free.

set -u

FERRY_ROOT="${FERRY_ROOT:-/mnt/nvme-storage/repos/ferry}"
PROC_ROOT="${PROC_ROOT:-/proc}"   # overridable so a test can hand in a /proc that cannot be read
AGE_DAYS=2
LIMIT_GB="${LIMIT_GB:-25}"   # one project's shared build folder
CAP_GB="${CAP_GB:-70}"       # all of them together: 102 GB used + 70 keeps the 234 GB nvme under 80%
DRY_RUN=0
BUILDS=0
VERBOSE=0

usage() {
    sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
}

while [ $# -gt 0 ]; do
    case "$1" in
        --dry-run|-n)
            DRY_RUN=1
            ;;
        --builds)
            BUILDS=1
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
SHARED_CARGO="${SHARED_CARGO_ROOT:-/mnt/nvme-storage/cargo-target}"
# The ferry root is a symlink (repos/ferry -> /home/ubuntclaw/ferry on /), and find -xdev from
# /mnt/nvme-storage never reaches it, so its real path is scanned too (22 Dec).
REAL_ROOT=$(readlink -f -- "$FERRY_ROOT")
INCR_SCAN_ROOT="${INCR_SCAN_ROOT:-/mnt/nvme-storage $REAL_ROOT}"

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

# open_targets — print the target of every cwd and fd of this user's processes, one per line.
# It fails (non-zero) when the scan itself fails or is cut short (killed, timed out, /proc not
# listable), so the caller can treat everything as open. Read errors on single processes are
# the only ones ignored: "Permission denied" is a hardened daemon (ssh-agent, systemd --user,
# pasta) whose /proc entries are closed to us, and "No such file" is a process that just exited.
# Builds run dumpable, so their cwd and fds are always read.
open_targets() {
    local pids all line rc
    pids=$(find "$PROC_ROOT" -mindepth 1 -maxdepth 1 -name '[0-9]*' -uid "$(id -u)" -printf '%p\n' 2>/dev/null) || return 1
    [ -n "$pids" ] || return 0
    # $pids is one path per line; the word split on newlines is what we want.
    all=$(find $pids -maxdepth 2 \( -path '*/cwd' -o -path '*/fd/*' \) -printf '%l\n' 2>&1; echo "rc=$?")
    rc=0
    while IFS= read -r line; do
        case "$line" in
            rc=*) rc=${line#rc=} ;;
            "find: "*"Permission denied"|"find: "*"No such file or directory") ;;
            "find: "*) return 1 ;;
            *) printf '%s\n' "$line" ;;
        esac
    done <<< "$all"
    case "$rc" in 0|1) return 0 ;; *) return 1 ;; esac
}

# in_use <path> — 0 when a process of this user has the path as its cwd, or a file under it
# open, or when open_targets cannot give a full answer. Only a complete answer can say "free".
in_use() {
    # /proc reports resolved paths: repos/ferry is a symlink to home/ubuntclaw/ferry on grouchly.
    local path open target
    path=$(readlink -f -- "$1") || return 0
    [ -n "$path" ] || return 0
    open=$(open_targets) || return 0
    while IFS= read -r target; do
        case "$target/" in "$path"/*) return 0 ;; esac
    done <<< "$open"
    return 1
}

# is_cargo_profile <dir> — 0 when <dir> (a debug/ or release/ profile dir's incremental child,
# e.g. .../target/debug/incremental) sits in a cargo target dir: cargo writes .rustc_info.json or
# CACHEDIR.TAG at the target root. Triple-named output (target/<triple>/release) is one level down.
is_cargo_profile() {
    local root
    root=$(dirname "$(dirname "$1")")
    [ -e "$root/.rustc_info.json" ] || [ -e "$root/CACHEDIR.TAG" ] ||
        [ -e "$(dirname "$root")/.rustc_info.json" ] || [ -e "$(dirname "$root")/CACHEDIR.TAG" ]
}

# incremental_dirs — every incremental cache under a cargo target dir on the scanned disk. The
# scan is one find (same filesystem, .git and node_modules skipped); it finds caches wherever
# they are (shared caches, per-order and checkout targets, old copies), not only in known roots.
incremental_dirs() {
    local scan
    for scan in $INCR_SCAN_ROOT; do
    [ -d "$scan" ] || continue
    find "$scan" -xdev -maxdepth 7 \( -name .git -o -name node_modules \) -prune -o \
        -type d \( -path '*/debug/incremental' -o -path '*/release/incremental' \) -print 2>/dev/null |
    while IFS= read -r d; do
        is_cargo_profile "$d" && printf '%s\n' "$d"
    done
    done
}

# cargo_targets � every cargo target dir (.rustc_info.json at its top) under the real ferry
# root's tmp, repos and work, up to 5 levels down, the outermost only. Symlinks are not
# followed, so the shared folder on the nvme is not reached from here (it has its own pass).
cargo_targets() {
    local d
    for d in "$REAL_ROOT/tmp" "$REAL_ROOT/repos" "$REAL_ROOT/work"; do
        [ -d "$d" ] || continue
        find "$d" -xdev -maxdepth 6 \( -name .git -o -name node_modules \) -prune -o \
            -type f -name .rustc_info.json -printf '%h\n' 2>/dev/null
    done | sort -u | awk 'BEGIN{last=""} last=="" || index($0, last"/")!=1 {print; last=$0}'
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

# What a killed merge-lane test run left behind (fastlane.py TEST_TMP, outside the ferry root).
LANE_TMP="${LANE_TMP:-/mnt/nvme-storage/ferrytest-tmp/fastlane}"
if [ -d "$LANE_TMP" ]; then
    while IFS= read -r path; do
        sweep_entry "$path"
    done < <(find "$LANE_TMP" -mindepth 1 -maxdepth 1 -mtime +"$AGE_DAYS" 2>/dev/null | sort)
fi

# Stale per-order cargo build copies: tmp/*-target, but never the shared
# `cargo-target*` cache that SYSTEMDIRECTIVES v25 tells agents to build in.
while IFS= read -r path; do
    sweep_entry "$path"
done < <(find "$TMP" -mindepth 1 -maxdepth 1 -name '*-target' ! -name 'cargo-target*' -mtime +"$AGE_DAYS" 2>/dev/null | sort)

# Build folders, any age, only while nothing is building (a build holds its target open
# in ways lsof on a 30 GB tree cannot check in time).
if [ "$BUILDS" -eq 1 ]; then
    if pgrep -x cargo >/dev/null 2>&1 || pgrep -x rustc >/dev/null 2>&1; then
        echo "builds: cargo or rustc is running; build folders left alone"
    else
        while IFS= read -r path; do
            sweep_entry "$path"
        done < <( { find "$TMP" -mindepth 1 -maxdepth 1 -name 'cargo-target*' -type d;
                    find "$FERRY_ROOT/repos" -mindepth 2 -maxdepth 2 -name target -type d;
                    find "$FERRY_ROOT/work" -mindepth 3 -maxdepth 3 -name target -type d;
                    find "$SHARED_CARGO" -mindepth 1 -maxdepth 1 -type d;
                    cargo_targets; } 2>/dev/null | sort -u)
    fi
fi

# Incremental caches under every cargo target dir, on every run (disk pressure or nightly). A
# cache is rebuilt by the next build. The open check is per folder, so no build has to be idle
# for these to go: sweep_entry skips any folder a process has open, or all of them if /proc
# cannot be read.
while IFS= read -r path; do
    sweep_entry "$path"
done < <(incremental_dirs | sort -u)

# Shared build folders: none over LIMIT_GB, all together under CAP_GB. Least recently used
# first (a folder's newest mtime two levels down), and never one in use.
if [ -d "$SHARED_CARGO" ]; then
    total_kib=0
    lines=""
    while IFS= read -r d; do
        n=$(kib "$d"); n=${n:-0}
        t=$(find "$d" -mindepth 1 -maxdepth 2 -printf '%T@\n' 2>/dev/null | sort -n | tail -1)
        total_kib=$((total_kib + n))
        lines="$lines${t:-0} $n $d
"
    done < <(find "$SHARED_CARGO" -mindepth 1 -maxdepth 1 -type d 2>/dev/null)
    while IFS=' ' read -r t n d; do
        [ -n "$d" ] || continue
        if [ "$n" -gt $((LIMIT_GB * 1024 * 1024)) ] || [ "$total_kib" -gt $((CAP_GB * 1024 * 1024)) ]; then
            before=$freed_kib
            sweep_entry "$d"
            [ "$freed_kib" -gt "$before" ] && total_kib=$((total_kib - n))
        fi
    done < <(printf '%s' "$lines" | sort -n)
fi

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
