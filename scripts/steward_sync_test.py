"""python scripts/steward_sync_test.py"""
import json
import types
import unittest

import steward_sync


class Sync(unittest.TestCase):
    def test_asks_carries_and_closes(self):
        listed = [{"question": q, "status": s, "card": "Say hello"} for q, s in
                  (("confirm-new", "pending"), ("confirm-signed", "pending"),
                   ("confirm-weak", "pending"), ("confirm-tapped", "done"), ("confirm-never", "done"))]
        states = {"confirm-signed": (True, {"answer": "Approve"}, True),
                  "confirm-weak": (True, {"answer": "Approve"}, False),
                  "confirm-tapped": (True, None, False)}
        calls, sent = [], []

        def steward(_host, command, input=None):
            if command == "inbox":
                return 0, json.dumps(listed), ""
            sent.append(json.loads(input))
            return 0, "It is running now.", ""

        def confirm(_args, qid, *more):
            if more:
                calls.append((qid, more[0]))
            asked, answer, effect = states.get(qid, (False, None, False))
            return {"asked": asked, "answer": answer, "effect": effect, "closed": False}

        steward_sync.once(types.SimpleNamespace(host="h"), steward, confirm)
        self.assertEqual(calls, [("confirm-new", "--text-file"), ("confirm-tapped", "--close")])
        self.assertEqual(sent, [{"answer": "Approve"}], "a machine delegate's word is never carried")


if __name__ == "__main__":
    unittest.main()
