"""python deploy/steward/test_inbox.py (needs `cryptography`)."""
import json
import os
import tempfile
import unittest

from cryptography.hazmat.primitives import hashes, serialization as s
from cryptography.hazmat.primitives.asymmetric import ec, ed25519

import inbox

RID = "20260101-000000-abcdef"


class Steward:
    import re
    RID = re.compile(r"^\d{8}-\d{6}-[0-9a-f]{6}$")

    def __init__(self, d):
        self.ETC, self.d, self.decided = d, d, []

    def req_dir(self):
        return self.d

    def load_json(self, p, default):
        try:
            with open(p) as f:
                return json.load(f)
        except OSError:
            return default

    def now(self):
        return 100

    def log(self, _):
        pass

    def decide(self, path, verdict):
        self.decided.append(verdict)
        return "done"


class Inbox(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.st = Steward(tmp.name)
        self.r = {"id": RID, "num": 7, "reason": "say hello", "created": 100, "status": "pending",
                  "expires": 999, "plain": {"title": "Say hello", "matches_reason": True}}
        with open(os.path.join(tmp.name, RID + ".json"), "w") as f:
            json.dump(self.r, f)
        self.ed = ed25519.Ed25519PrivateKey.generate()
        self.phone = ec.generate_private_key(ec.SECP256R1())
        conf = {"project": "ferryman", "master": "josh", "keys": {
            "josh": self.ed.public_key().public_bytes(s.Encoding.Raw, s.PublicFormat.Raw).hex(),
            "phone-josh": self.phone.public_key().public_bytes(
                s.Encoding.X962, s.PublicFormat.UncompressedPoint).hex()}}
        with open(os.path.join(tmp.name, "inbox.json"), "w") as f:
            json.dump(conf, f)

    def answer(self, word="Approve", signer="phone-josh", key=None, **over):
        qid = inbox.question_id(self.r)
        a = {"question_id": qid, "project_id": "ferryman", "answer": word, "by": "josh",
             "answered_at": "2026-01-01T00:00:00.123456789Z", "signed_by": signer,
             "shown": inbox.shown_hash(qid, inbox.card(self.r), inbox.OPTIONS), **over}
        key = key or (self.phone if signer == "phone-josh" else self.ed)
        msg = inbox.answer_payload(a)
        sig = key.sign(msg, ec.ECDSA(hashes.SHA256())) if hasattr(key, "curve") else key.sign(msg)
        return {**a, "signature": sig.hex()}

    def take(self, a):
        return inbox.take(self.st, json.dumps(a))[0]

    def test_the_phone_decides(self):
        self.assertTrue(self.take(self.answer()))
        self.assertTrue(self.take(self.answer("Deny")))
        self.assertEqual(self.st.decided, ["approve", "deny"])

    def test_nothing_else_runs(self):
        bridge = ed25519.Ed25519PrivateKey.generate()
        tampered = {**self.answer("Deny"), "answer": "Approve"}
        for bad in (self.answer(signer="josh"),  # the master's key, even pinned: a machine holds it
                    self.answer(signer="telegram-grouchly", key=bridge), self.answer(key=bridge),
                    self.answer(shown="0" * 64), self.answer(project_id="other"),
                    self.answer(answered_at="1969-01-01T00:00:00Z"), self.answer("send back"),
                    tampered, {}):
            self.assertFalse(self.take(bad), bad)
        self.assertEqual(self.st.decided, [])

    def test_off_without_pinned_keys(self):
        good = self.answer()
        os.remove(os.path.join(self.st.ETC, "inbox.json"))
        self.assertFalse(self.take(good))


if __name__ == "__main__":
    unittest.main()
