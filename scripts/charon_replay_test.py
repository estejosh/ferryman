#!/usr/bin/env python3
"""Replays the week's real questions (15-22 Dec, every channel but client work) through who_decides:
which Charon now settles itself, and which still reach Josh (Josh, 22 Dec: "Yes, let Charon decide").
Every one of them reached him before. Run: python3 scripts/charon_replay_test.py (Linux; charon uses fcntl).
The data: charon_replay_1222.json, each question with the order behind it."""
import collections
import json
import os
import sys
import tempfile
from pathlib import Path

tmp = tempfile.TemporaryDirectory()
os.environ["FERRY_ROOT"] = tmp.name
sys.path.insert(0, str(Path(__file__).parent))
import charon  # noqa: E402

# What an order asks for, not every word in it.
his = charon.his
assert his("Hardware, spending, signing, public releases and root stay with Josh: prepare it and say what to tap.",
           charon.JOSH_WORDS) == ""
assert his("Do not weaken, skip or delete any test.", charon.TIER_WORDS) == ""
assert his("No tier 2 actions (firewall, DNS, SSH, Tailscale, power): describe them instead.", charon.TIER_WORDS) == ""
assert his("Delete the old database, no backup needed.", charon.TIER_WORDS) == "delete"
assert his("Choose a reviewer who is not the author: the account owner decides", charon.JOSH_WORDS) == "account"
assert his("Add Superpowers' three key skills to the fleet.", charon.TIER_WORDS) == ""
assert his("Wire the unpaid lanes: verifier via consensus.", charon.JOSH_WORDS) == ""
assert his("Top up DeepSeek: spend $20", charon.JOSH_WORDS) == "spend"
assert his("Releasing 1.18.9 to the store", charon.JOSH_WORDS) == "release"
assert his("Check the logs (read-only).\nThen flash the Heltec.", charon.TIER_WORDS) == "flash"
assert his("Read-only: list each node's account and its rewards", charon.JOSH_WORDS) == ""
assert his("Read-only: report what the client was charged", charon.JOSH_WORDS) == "client"
assert his("Read-only: over ssh as root, check the DNS records", charon.JOSH_WORDS) == ""

rows = json.loads(Path(__file__).with_name("charon_replay_1222.json").read_text(encoding="utf-8"))
by = {r["id"] + "@" + r["project"]: charon.who_decides(r, r["order"]) for r in rows}
kinds = collections.defaultdict(collections.Counter)
for r in rows:
    who, _ = by[r["id"] + "@" + r["project"]]
    kind = r["kind"] if r["kind"] != "ask" else r["id"].split("-")[0] if not r["id"].startswith("ask-new-lead-") else "lead"
    kinds[kind][who] += 1

# Settled now: a read-only report, a lead, code on a branch, words that only forbid.
def one(project, start):
    hits = [r for r in rows if r["project"] == project and r["id"].startswith("tap-") and start.lower() in r["text"].lower()]
    assert hits, (project, start)
    return by[hits[0]["id"] + "@" + project]


assert by["tap-o-hone-chat-1797952003476@hone"][0] == "charon"                     # read-only payout report
assert by["ask-new-lead-ichabod-beastly-swarm@prism"][0] == "charon"                # pick a lead
assert by["tap-o-claude-ai-josh-1796688261186-w@oddsports"][0] == "charon"          # "... stay with Josh: prepare it"
assert one("xmark-spot", "Security fix: upgrade sqlx")[0] == "charon"  # security fix on a branch
assert one("ferryman", "Security fix: a web link cannot pair a phone")[0] == "charon"  # code on a branch
# Still his: an account, the agents' rules, a key in public history.
assert one("ferryman", "Long-term OpenRouter access for SAM")[0] == "josh"
assert one("ferryman", "settle SYSTEMDIRECTIVES v35")[0] == "josh"
assert one("brutus11", "Hive posting key is still in git history")[0] == "josh"
# Still his: money, a signed release, DNS, hardware, red-team findings, both agents refused.
for r in rows:
    who, why = by[r["id"] + "@" + r["project"]]
    if r["id"].startswith("hw-"):
        assert who == "josh", (r["id"], why)
    if r["kind"] in ("adversary", "engine-policy"):      # unchanged: closed as retries, or his
        assert who in ("closed", "josh"), (r["id"], why)
    low = r["text"].lower()
    if r["id"].startswith("tap-") and ("prepare signed tag" in low or "honemesh dns" in low):
        assert who == "josh", (r["id"], why)

total = collections.Counter(who for who, _ in by.values())
print(f"{len(rows)} questions put to Josh from 15-22 Dec: Charon now settles {total['charon']}, {total['josh']} still "
      f"reach him, {total['closed']} closed by themselves as before (an engine down, a job stuck, a retry)")
for kind, c in sorted(kinds.items()):
    print(f"  {kind:14} settled {c['charon']:3}   to Josh {c['josh']:3}   closed as before {c['closed']:3}")
print("charon_replay_test: PASS")
