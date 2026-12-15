"""Regression tests for Charon's spend and review boundaries; no live calls.

One test per gap found in the deployed charon.py on 4 Dec (charon-safety-1204):
1. a paid call that raises was recorded as $0, so retries were unmetered;
2. a review whose patch file was missing was classified as non-code;
3. `charon.py judge --budget N` accepted a budget of any size.

Each of these fails on the script as deployed and passes on the fixed one.
"""
import contextlib
import datetime as dt
import importlib.util
import io
import json
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

spec = importlib.util.spec_from_file_location("charon", Path(__file__).with_name("charon.py"))
charon = importlib.util.module_from_spec(spec)
spec.loader.exec_module(charon)

ITEM = ("ask", "x", "id", "ask: something", 0)


class SafetyTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        for name, path in {"STATE": self.root, "LEDGER": self.root / "ledger.jsonl", "HOME": self.root / "home",
                           "COMMS": self.root / "comms", "WORK": self.root / "work",
                           "SPEND_LOG": self.root / "spent-at.json", "ROOT": self.root,
                           "NOTES": self.root / "notes.json"}.items():
            self.enterContext(patch.object(charon, name, path))
        self.notices = []
        self.enterContext(patch.object(charon, "notify", side_effect=lambda text, **kw: self.notices.append(text)))
        self.enterContext(patch.object(charon, "bridge", return_value=None))
        self.enterContext(patch.object(charon, "heartbeat", return_value=None))
        self.enterContext(patch.object(charon.subprocess, "run", side_effect=AssertionError("a test reached the real command line")))
        charon.HOME.mkdir()
        charon.COMMS.mkdir()
        charon.WORK.mkdir()

    # -- helpers

    def ledger_lines(self, *rows):
        charon.LEDGER.write_text("".join(json.dumps(r) + "\n" for r in rows))

    def seed(self, *rows):
        """Put spend in the meter as the deployed script found it: the given rows in the ledger,
        and a spend record for every row that cost money. `rows` are dicts with ts, wake, cost_usd."""
        self.ledger_lines(*rows)
        at = {str(r["wake"]): r["ts"] for r in rows if r.get("cost_usd") and "wake" in r}
        charon.SPEND_LOG.write_text(json.dumps(at))

    def today(self, cost, minutes_ago=30):
        """A spend row from earlier today that carries `cost` against today's and this month's
        caps. It is half an hour old by default, so it is past the paid-call retry limit."""
        when = charon.now() - dt.timedelta(minutes=minutes_ago)
        return {"ts": when.isoformat(), "wake": f"seed-{cost}-{minutes_ago}", "cost_usd": cost}

    def one_waiting_task(self):
        """A request waiting in a channel, as `waiting()` reports it: claimed by nobody, so it has
        no claim or release file (a request with neither is open)."""
        for tid in ("id", "id2", "id3"):
            task = charon.COMMS / "x-ferryman" / "tasks" / tid
            task.mkdir(parents=True, exist_ok=True)
            (task / "order.json").write_text('{"payload": {"task": "ask: something"}}')
        return ITEM

    def judged(self):
        """A stand-in for `judge` that records which items a wake chose to send to the model."""
        calls = []

        def judge(items, *a, **kw):
            calls.append([i[2] for i in items])
            return {"ran": True, "cost_usd": 0.0}
        self.enterContext(patch.object(charon, "judge", side_effect=judge))
        self.enterContext(patch.object(charon, "route", return_value="routed"))   # past the cap (305)
        self.enterContext(patch.object(charon, "tap", return_value="tapped"))
        return calls

    def judge_offline(self):
        """judge() with the model call and every outbound effect stubbed; the ledger is real."""
        dossier = {"id": "id", "project": "x", "kind": "ask", "order": "ask: something", "files": [], "code": False}
        for name, side in {"dossier": dossier, "notify": None,
                           "ferry": (True, ""), "act": "done"}.items():
            self.enterContext(patch.object(charon, name, return_value=side))
        return charon.judge([ITEM], 0.5, charon.CHARTER, 0.0, 0.0)

    # -- gap 1: spend is recorded before the call, and a failed paid call counts

    def test_failed_paid_call_counts_against_the_caps(self):
        boom = RuntimeError("paid call blew up")
        self.enterContext(patch.object(charon, "decide", side_effect=boom))
        out = self.judge_offline()
        self.assertEqual(out["error"], "paid call blew up")
        self.assertEqual(out["cost_usd"], 0.5)         # the authorized budget, not $0
        rows = charon.ledger()
        self.assertEqual([(r["wake"], r["cost_usd"]) for r in rows], [(1, 0.5), (1, 0.5)])  # reserve stands
        self.assertEqual(charon.spent(rows), (0.5, 0.5))      # superseded, never double-counted

    def test_spend_is_on_disk_before_the_call_can_raise(self):
        seen = {}

        def decide(_, budget, *a):
            seen["day"] = charon.spent(charon.ledger())[0]   # read the meter from inside the call
            raise RuntimeError("dies mid-call")
        self.enterContext(patch.object(charon, "decide", side_effect=decide))
        self.judge_offline()
        self.assertEqual(seen["day"], 0.5)

    def test_a_failed_wake_leaves_the_day_cap_standing(self):
        """A failed paid call counts: the day cap refuses the next paid call."""
        self.seed(self.today(0.5, minutes_ago=11), self.today(1.5))
        self.one_waiting_task()
        calls = self.judged()
        self.assertEqual(charon.wake("test")["why"], "day limit")
        self.assertEqual(calls, [])                          # nothing went to the model
        self.assertTrue(any("today's limit" in notice for notice in self.notices))

    def test_failed_paid_wakes_do_not_become_free_at_the_n8n_interval(self):
        """The next n8n look comes after the throttle window, so the failed paid call has to be
        counted by then: its retry limit ends at or before the n8n interval, never past it."""
        self.assertEqual(charon.RETRY_MIN, 5)                # half the 10 minute n8n interval
        self.one_waiting_task()
        self.seed(self.today(0.5, minutes_ago=4))            # the last paid call, inside the window
        calls = self.judged()
        self.assertEqual(charon.wake("n8n")["why"], "too soon")
        self.assertEqual(calls, [])                          # the paid call was refused, not run

    # -- two more holes the review's fix would leave open

    def test_a_wake_whose_rows_are_all_superseded_is_not_free(self):
        """A tick that found nothing charged $0 but must not hand out a fresh reserve: the spend
        event it restated still happened in this window, so the paid call is still refused."""
        self.one_waiting_task()
        self.seed(self.today(0.5, minutes_ago=4))            # the paid call, inside the window
        calls = self.judged()
        self.assertEqual(charon.wake("n8n")["why"], "too soon")
        self.assertEqual(calls, [])

    def test_the_summary_row_never_doubles_a_judged_wake(self):
        """A wake writes its spend once: the reserve before the paid call, or the summary after it.
        A summary that does not name its wake is a second charge for the same wake."""
        self.enterContext(patch.object(charon, "decide", return_value=(0.10, [], "")))
        self.judge_offline()
        rows = charon.ledger()
        self.assertEqual({r["wake"] for r in rows}, {1})   # every row names its wake

    def test_the_older_ledger_is_not_counted_twice_on_the_day_the_fix_lands(self):
        """Every wake the deployed version wrote left a keyless summary beside its reserve. The new
        code must charge that spend once, not twice, and must keep a keyless row that has no
        reserve (the deployed version's own $0.10 wake) exactly once."""
        # Midday, so rows two hours old are still today: run just after midnight UTC they were not.
        noon = dt.datetime.now(dt.timezone.utc).replace(hour=12, minute=0, second=0, microsecond=0)
        self.enterContext(patch.object(charon, "now", return_value=noon))
        paid = self.today(0.10, minutes_ago=120)
        reserve = {"ts": paid["ts"], "wake": "seed-0.1-120", "cost_usd": 0.1, "pending": True}
        summary = {k: v for k, v in paid.items() if k != "wake"}          # the old keyless summary
        lone = {"ts": (charon.now() - dt.timedelta(minutes=90)).isoformat(), "cost_usd": 0.25}
        self.seed(reserve, summary, lone)
        self.assertEqual(charon.spent(charon.ledger()), (0.35, 0.35))

    # -- gap 2: missing evidence classifies as code

    def test_review_with_a_missing_patch_is_code(self):
        task = charon.COMMS / "proj-ferryman" / "tasks" / "r"
        task.mkdir(parents=True)
        (task / "order.json").write_text('{"payload": {"task": "review this"}}')
        self.assertTrue(charon.dossier("review", "proj-ferryman", "r")["code"])

    def test_review_with_a_patch_naming_no_files_is_code(self):
        task = charon.COMMS / "proj-ferryman" / "tasks" / "r"
        task.mkdir(parents=True)
        (task / "order.json").write_text('{"payload": {"task": "review this"}}')
        w = charon.WORK / "proj" / "r-work"
        w.mkdir(parents=True)
        (w / "handin.patch").write_text("not a diff\n")
        self.assertTrue(charon.dossier("review", "proj-ferryman", "r")["code"])

    def test_result_that_made_no_commit_is_not_code(self):
        task = charon.COMMS / "proj-ferryman" / "tasks" / "r"
        task.mkdir(parents=True)
        (task / "order.json").write_text('{"payload": {"task": "run a read-only probe"}}')
        ev = {"git": True, "head_before": "abc", "head_after": "abc"}
        (task / "result.w.001.json").write_text(json.dumps({"payload": {"output": "done", "evidence": ev}}))
        self.assertFalse(charon.dossier("review", "proj-ferryman", "r")["code"])
        ev["head_after"] = "def"            # a commit with no hand-in patch still goes to Josh
        (task / "result.w.001.json").write_text(json.dumps({"payload": {"output": "done", "evidence": ev}}))
        self.assertTrue(charon.dossier("review", "proj-ferryman", "r")["code"])

    def test_past_the_cap_requests_are_queued_without_a_model(self):
        items = [("ask", "proj-ferryman", "a", "", 0), ("review", "proj-ferryman", "r", "", 0),
                 ("ask", "proj-ferryman", "t", "", 0)]
        texts = {"a": "run a report", "t": "flash the board"}
        with patch.object(charon, "order_text", side_effect=lambda ch, tid: texts[tid]),              patch.object(charon, "route", return_value="routed") as route,              patch.object(charon, "tap", return_value="tapped") as tap,              patch.object(charon, "decide") as decide:
            done = charon.queue_requests_free(items, {}, "2026-12-11")
        self.assertEqual(done, ["routed", "tapped"])
        route.assert_called_once(); tap.assert_called_once(); decide.assert_not_called()

    def test_an_order_addressed_to_charon_is_a_request(self):
        for tid, to in (("c", "charon"), ("w", "ichabod-beastly-swarm")):
            task = charon.COMMS / "x-ferryman" / "tasks" / tid
            task.mkdir(parents=True)
            (task / "order.json").write_text(json.dumps({"assigned_to": to, "payload": {"task": "ask: [sam] x"}}))
        self.assertEqual([i[2] for i in charon.waiting()], ["c"])

    def test_review_of_docs_only_is_not_code(self):
        task = charon.COMMS / "proj-ferryman" / "tasks" / "r"
        task.mkdir(parents=True)
        (task / "order.json").write_text('{"payload": {"task": "review this"}}')
        w = charon.WORK / "proj" / "r-work"
        w.mkdir(parents=True)
        (w / "handin.patch").write_text("diff --git a/docs/CHARON.md b/docs/CHARON.md\n")
        self.assertFalse(charon.dossier("review", "proj-ferryman", "r")["code"])

    def test_a_missing_patch_never_reaches_the_model(self):
        d = {"id": "id", "project": "x", "kind": "review", "order": "review this", "files": [], "code": True}
        josh = []
        said = charon.act({"id": "id", "project": "x", "verdict": "accept", "note": "ok"}, d, josh)
        # Never accepted unreviewed, and never handed to Josh to fix (13 Dec): it is tried again.
        self.assertEqual(said, "id: code review undecided; tried again tomorrow")
        self.assertEqual(josh, [])

    # -- gap 3: the manual judge cannot raise the budget

    def test_manual_judge_cannot_raise_the_budget(self):
        self.enterContext(patch.object(charon, "limits", return_value=charon.CHARTER))
        self.enterContext(patch.object(charon, "waiting", return_value=[ITEM]))
        for spent_usd, asked, allowed in ((0.0, 50, 0.5), (1.95, 50, 0.05), (0.0, 0.10, 0.1)):
            self.ledger_lines(self.today(spent_usd))
            judge = self.enterContext(patch.object(charon, "judge", return_value={}))
            with contextlib.redirect_stdout(io.StringIO()):
                self.assertEqual(charon.judge_command([], asked), 0)
            judge.assert_called_once()
            self.assertEqual(judge.call_args.args[1], allowed)

    def test_manual_judge_refuses_at_the_day_cap(self):
        self.ledger_lines(self.today(2.0))
        self.enterContext(patch.object(charon, "waiting", return_value=[ITEM]))
        judge = self.enterContext(patch.object(charon, "judge", return_value={}))
        with contextlib.redirect_stdout(io.StringIO()) as out:
            self.assertEqual(charon.judge_command([], 50), 1)
        judge.assert_not_called()
        self.assertIn("budget too small", out.getvalue())

    def test_manual_judge_refuses_a_budget_it_cannot_read(self):
        self.enterContext(patch.object(charon, "waiting", return_value=[ITEM]))
        judge = self.enterContext(patch.object(charon, "judge", return_value={}))
        for bad in (0, -1, float("inf"), float("nan")):
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(charon.judge_command([], bad), 1)
            self.assertIn("invalid budget", out.getvalue())
        judge.assert_not_called()


class ReadVerdictsTests(unittest.TestCase):
    """A project name in brackets made the whole reply unreadable, and every verdict in it was lost."""
    ONE = [{"id": "t1", "project": "ferryman", "verdict": "accept", "note": "checked [src/a.rs]"}]

    def test_plain_list(self):
        self.assertEqual(charon.read_verdicts(json.dumps(self.ONE)), self.ONE)

    def test_bracketed_project_before_the_list(self):
        self.assertEqual(charon.read_verdicts("[ferryman] t1 is fine.\n" + json.dumps(self.ONE)), self.ONE)

    def test_bracketed_project_after_the_list(self):
        self.assertEqual(charon.read_verdicts(json.dumps(self.ONE) + "\nThat settles [ferryman]."), self.ONE)

    def test_other_json_lists_are_not_verdicts(self):
        self.assertEqual(charon.read_verdicts('[1] ["ferryman"] ```json\n' + json.dumps(self.ONE) + "\n``` [2]"), self.ONE)

    def test_no_list_or_a_cut_off_one_gives_nothing(self):
        for text in ("", "[ferryman] nothing to do", "[]", json.dumps(self.ONE)[:-1]):
            self.assertEqual(charon.read_verdicts(text), [], text)


if __name__ == "__main__":
    unittest.main()
