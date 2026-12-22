#!/usr/bin/env python3
"""Remove finished job copies on grouchly once their work is safe on Forgejo (Josh, 22 Dec: "clean up
after each job"). Dry run unless --delete.

A copy goes only when all of these hold, checked after a fresh fetch from the Forgejo remote:
  - no file changed and none untracked (`git status --porcelain`; ignored build output does not count)
  - no stash on its branch (a detached copy: no stash in the repo at all)
  - every commit it holds is reachable from a Forgejo branch (`rev-list ... --not --remotes=<forgejo>`)
  - untouched for MIN_AGE_H hours, not locked, and no process has it as cwd or a file in it open
Job worktrees (under <ferry>/work and <ferry>/tmp) go with `git worktree remove`, never --force, so git
itself refuses an unclean one. Whole-repo job copies in <ferry>/repos named <project>-<n>-<sha>
(release and build copies) go the same way, checked on every local branch. Anything else is kept
and listed with the reason. Main checkouts are never touched.
"""
import os, re, shutil, subprocess, sys, time

ROOT = os.path.realpath(os.environ.get("FERRY_ROOT", "/mnt/nvme-storage/repos/ferry"))
MIN_AGE_H = float(os.environ.get("MIN_AGE_H", "24"))
DELETE = "--delete" in sys.argv
JOB_CLONE = re.compile(r"-\d+-[0-9a-f]{8}$")


def git(cwd, *args, timeout=120):
    # --no-optional-locks: status must not rewrite the index, or every check would make the copy
    # look freshly touched and nothing would ever qualify.
    p = subprocess.run(["git", "--no-optional-locks", "-C", cwd, *args], capture_output=True, text=True, timeout=timeout,
                       env=dict(os.environ, GIT_TERMINAL_PROMPT="0"))
    return p.returncode, p.stdout


def open_paths():
    """cwd and open files of this user's processes. None when /proc cannot be read (then nothing goes)."""
    out, uid = [], os.getuid()
    try:
        pids = [p for p in os.listdir("/proc") if p.isdigit()]
    except OSError:
        return None
    for pid in pids:
        try:
            if os.stat(f"/proc/{pid}").st_uid != uid:
                continue
            out.append(os.readlink(f"/proc/{pid}/cwd"))
            for fd in os.listdir(f"/proc/{pid}/fd"):
                try:
                    out.append(os.readlink(f"/proc/{pid}/fd/{fd}"))
                except OSError:
                    pass
        except OSError:
            continue
    return out


def in_use(path, opened):
    return opened is None or any(o == path or o.startswith(path + "/") for o in opened)


def newest_mtime(path):
    """Newest mtime among the copy itself, its top-level entries (not .git) and its reflog (commits,
    checkouts). The index is left out: reading status may touch it."""
    t = os.stat(path).st_mtime
    for n in os.listdir(path):
        if n == ".git":
            continue
        try:
            t = max(t, os.lstat(os.path.join(path, n)).st_mtime)
        except OSError:
            pass
    code, gd = git(path, "rev-parse", "--absolute-git-dir")
    if code == 0:
        for n in ("HEAD", "logs/HEAD"):
            try:
                t = max(t, os.stat(os.path.join(gd.strip(), n)).st_mtime)
            except OSError:
                pass
    return t


# Josh's Forgejo on grouchly: the ssh alias, its port, or its web address.
FORGEJO_URL = re.compile(r"forgejo|//(localhost|127\.0\.0\.1):(3000|2222)/")


def forgejo_remote(repo):
    code, out = git(repo, "remote", "-v")
    for line in out.splitlines():
        name, url = line.split()[:2]
        if FORGEJO_URL.search(url):
            return name
    return None


def local_source(repo):
    """A job copy cloned from a checkout on this machine: (that checkout, its Forgejo remote) or None."""
    code, url = git(repo, "remote", "get-url", "origin")
    src = url.strip()
    if code or not src.startswith("/"):
        return None
    if not os.path.isdir(src):
        # Its source was a job worktree that is gone: use the project's main checkout, by name.
        src = os.path.join(ROOT, "repos", JOB_CLONE.sub("", os.path.basename(repo)).rsplit("-", 1)[0])
        if not os.path.isdir(os.path.join(src, ".git")):
            return None
    code, top = git(src, "rev-parse", "--show-toplevel")
    if code:
        return None
    top = top.strip()
    code, common = git(top, "rev-parse", "--path-format=absolute", "--git-common-dir")
    main = os.path.dirname(common.strip()) if code == 0 else top
    remote = forgejo_remote(main)
    return (main, remote) if remote else None


def on_forgejo_via(src, remote, shas):
    """Every sha is on a Forgejo branch of src (so are all its ancestors)."""
    for sha in shas:
        code, out = git(src, "branch", "-r", "--contains", sha, "--format=%(refname)")
        if code or not any(r.startswith(f"refs/remotes/{remote}/") for r in out.split()):
            return False
    return True


def why_kept(copy, remote, branches, opened, check_commits=True):
    """The reason this copy must stay, or "" when it may go."""
    if in_use(copy, opened):
        return "in use"
    age_h = (time.time() - newest_mtime(copy)) / 3600
    if age_h < MIN_AGE_H:
        return f"touched {age_h:.0f} h ago"
    code, out = git(copy, "status", "--porcelain")
    if code:
        return "git status failed"
    if out.strip():
        return f"{len(out.splitlines())} changed or untracked file(s)"
    code, stashes = git(copy, "stash", "list", "--format=%gs")
    for s in stashes.splitlines():
        if not branches or not check_commits or any(re.match(rf"(WIP on|On) {re.escape(b)}:", s) for b in branches):
            return "has a stash"
    for ref in (branches or ["HEAD"]) if check_commits else []:
        code, out = git(copy, "rev-list", ref, "--not", f"--remotes={remote}")
        if code:
            return f"cannot check {ref}"
        if out.strip():
            return f"{len(out.split())} commit(s) on {ref} not on Forgejo"
    return ""


def main():
    opened = open_paths()
    if opened is None:
        print("cannot read /proc: nothing removed")
        return 1
    removed = kept = 0
    repos = sorted(os.path.join(ROOT, "repos", n) for n in os.listdir(os.path.join(ROOT, "repos")))
    for repo in repos:
        if not os.path.isdir(os.path.join(repo, ".git")):
            continue
        name = os.path.basename(repo)
        remote = forgejo_remote(repo)
        code, porcelain = git(repo, "worktree", "list", "--porcelain")
        jobs, cur = [], {}
        for line in porcelain.splitlines() + [""]:
            if not line:
                if cur.get("worktree") and os.path.realpath(cur["worktree"]) != os.path.realpath(repo):
                    jobs.append(cur)
                cur = {}
            else:
                k, _, v = line.partition(" ")
                cur[k] = v or True
        jobs = [j for j in jobs if os.path.realpath(j["worktree"]).startswith((ROOT + "/work/", ROOT + "/tmp/"))
                and os.path.isdir(j["worktree"])]
        is_job_clone = bool(JOB_CLONE.search(name))
        if not jobs and not is_job_clone:
            continue
        if is_job_clone and not remote and not jobs and (src := local_source(repo)):
            main_repo, src_remote = src
            if git(main_repo, "fetch", "-q", src_remote, timeout=300)[0]:
                print(f"keep  {repo}: fetch from {src_remote} in {main_repo} failed"); kept += 1; continue
            code, heads = git(repo, "for-each-ref", "--format=%(objectname)", "refs/heads")
            shas = heads.split() + [git(repo, "rev-parse", "HEAD")[1].strip()]
            why = why_kept(os.path.realpath(repo), None, None, opened, check_commits=False)
            if not why and not on_forgejo_via(main_repo, src_remote, shas):
                why = f"a commit is not on a Forgejo branch of {os.path.basename(main_repo)}"
            if why:
                kept += 1; print(f"keep  {repo}: {why}")
            elif DELETE:
                shutil.rmtree(repo); removed += 1; print(f"removed {repo} (job copy of {os.path.basename(main_repo)})")
            else:
                removed += 1; print(f"would remove {repo} (job copy of {os.path.basename(main_repo)})")
            continue
        if not remote:
            print(f"keep  {name}: no Forgejo remote")
            kept += len(jobs) + is_job_clone
            continue
        code, _ = git(repo, "fetch", "-q", remote, timeout=300)
        if code:
            print(f"keep  {name}: fetch from {remote} failed")
            kept += len(jobs) + is_job_clone
            continue
        for j in jobs:
            path = os.path.realpath(j["worktree"])
            branch = j.get("branch", "").removeprefix("refs/heads/")
            why = "locked" if j.get("locked") else why_kept(path, remote, [branch] if branch else [], opened)
            if why:
                kept += 1
                print(f"keep  {path}: {why}")
                continue
            if DELETE:
                code, out = git(repo, "worktree", "remove", path)
                if code:
                    kept += 1
                    print(f"keep  {path}: git refused: {out.strip()[:120]}")
                    continue
                print(f"removed {path}")
            else:
                print(f"would remove {path}")
            removed += 1
        if is_job_clone:
            code, heads = git(repo, "for-each-ref", "--format=%(refname:short)", "refs/heads")
            why = why_kept(os.path.realpath(repo), remote, heads.split() + ["HEAD"], opened)
            if not why and jobs:
                why = "it still has job worktrees"
            if why:
                kept += 1
                print(f"keep  {repo}: {why}")
            else:
                if DELETE:
                    shutil.rmtree(repo)
                    print(f"removed {repo} (job copy)")
                else:
                    print(f"would remove {repo} (job copy)")
                removed += 1
    print(f"{'removed' if DELETE else 'would remove'} {removed}, kept {kept}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
