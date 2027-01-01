"""steward's side of the one approval inbox. Installed beside steward.py as inbox.py.

  sudo steward-ctl inbox          requests waiting (and lately settled), with the card words
  sudo steward-ctl inbox-answer   one signed Ferryman answer on stdin

Whoever carries the answer here is only a courier: a request runs only when the answer is
signed by a phone key pinned in /etc/steward/inbox.json (the app signs with it after the
fingerprint; a key a machine holds, the master's own included, is never enough) over the exact words this program makes from the stored request. No file, no inbox approvals.
"""
import glob
import hashlib
import json
import os
import re
import sys
import threading

OPTIONS = ["Approve", "Deny"]
# ponytail: a sync that was down longer leaves a settled card open; a person closes it.
RECENT_S = 3 * 86400


def question_id(r):
    return "confirm-steward-" + r["id"]


def card(r):
    """The words Josh approves. Made only from fields that never change after filing."""
    p = r.get("plain") or {}
    one = lambda s: " ".join(str(s).split())
    lines = [one(p.get("title") or "The server asks to run a script")]
    if p.get("does"):
        lines.append("If you approve: " + one(p["does"]))
    lines.append("Why: " + one(r["reason"]))
    for name, key in (("Server impact", "impact"), ("Risk", "risk"), ("To undo", "undo")):
        if p.get(key):
            lines.append(f"{name}: {one(p[key])}")
    if p.get("fits") == "no":
        lines.append("WARNING: the server cannot comfortably carry this.")
    if p and not p.get("matches_reason"):
        lines.append("WARNING: the script does more than the request says. " + one(p.get("mismatch", "")))
    if not p:
        lines.append("The plain-English check could not run, so read the script before approving.")
    lines.append(f"If you deny, nothing runs. (Server request {r.get('num', '?')}.)")
    return "\n".join(lines)


def shown_hash(qid, text, options):
    part = lambda s: hashlib.sha256(s.encode()).hexdigest()
    body = f"ferryman-shown-v2\n{qid}\n{part(text)}\n" + "".join(part(o) + "\n" for o in options)
    return part(body)


def answer_payload(a):
    at = re.sub(r"Z$", "+00:00", a["answered_at"])
    return (f"ferryman-answer-v2\n{a['question_id']}\n{a['project_id']}\n{a['by']}\n{at}\n"
            f"{a['shown']}\n{a['answer']}").encode()


def signature_holds(key_hex, signature_hex, message):
    """A phone's P-256 key only, as ferryman-channel checks it. Ed25519 keys live on machines."""
    from cryptography.hazmat.primitives import hashes
    from cryptography.hazmat.primitives.asymmetric import ec, utils
    try:
        key, sig = bytes.fromhex(key_hex), bytes.fromhex(signature_hex)
        pub = ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), key)
        tries = [sig]
        if len(sig) == 64:
            tries.append(utils.encode_dss_signature(int.from_bytes(sig[:32], "big"),
                                                    int.from_bytes(sig[32:], "big")))
        for der in tries:
            try:
                pub.verify(der, message, ec.ECDSA(hashes.SHA256()))
                return True
            except Exception:
                pass
    except Exception:
        pass
    return False


def check(a, r, conf):
    """"" when `a` is the master's signed answer to exactly this request, else why not."""
    from datetime import datetime
    fields = ("question_id", "project_id", "answer", "by", "answered_at", "signed_by", "signature", "shown")
    if not isinstance(a, dict) or not all(isinstance(a.get(k), str) for k in fields):
        return "not a signed answer that names what was shown"
    if a["question_id"] != question_id(r) or a["project_id"] != conf["project"] or a["by"] != conf["master"]:
        return "the answer is for something else, or not the master's"
    try:
        at = re.sub(r"(\.\d{6})\d+", r"\1", re.sub(r"Z$", "+00:00", a["answered_at"]))
        if datetime.fromisoformat(at).timestamp() < r["created"] - 60:
            return "the answer is older than the request"
    except ValueError:
        return "unreadable answer time"
    if a["shown"] != shown_hash(question_id(r), card(r), OPTIONS):
        return "the words that were shown are not this request's words"
    key = conf["keys"].get(a["signed_by"].lower())
    if not key or not signature_holds(key, a["signature"], answer_payload(a)):
        return "not signed by the master's phone"
    return ""


def listing(st):
    out = []
    for p in sorted(glob.glob(os.path.join(st.req_dir(), "*.json"))):
        r = st.load_json(p, None)
        if not r:
            continue
        status = r["status"]
        if status == "pending" and r.get("expires", 0) <= st.now():
            status = "expired"
        if status == "pending" or r.get("created", 0) > st.now() - RECENT_S:
            out.append({"id": r["id"], "question": question_id(r), "status": status, "card": card(r)})
    return out


def take(st, raw):
    """Act on one answer. Returns (ran it through decide, words)."""
    conf = st.load_json(os.path.join(st.ETC, "inbox.json"), None)
    if not conf:
        return False, "the inbox is not set up here (no inbox.json)"
    try:
        a = json.loads(raw)
        rid = str(a["question_id"]).removeprefix("confirm-steward-")
    except (ValueError, KeyError, TypeError):
        return False, "not an answer"
    path = os.path.join(st.req_dir(), rid + ".json")
    r = st.load_json(path, None) if st.RID.match(rid) else None
    if not r:
        return False, "no such request"
    why = check(a, r, conf)
    if why:
        st.log(f"inbox: refused an answer for {rid}: {why}")
        return False, why
    if a["answer"] not in OPTIONS:
        return False, "only Approve or Deny does anything"
    said = st.decide(path, "approve" if a["answer"] == "Approve" else "deny")
    st.log(f"inbox: {rid} {a['answer']} signed by {a['signed_by']}: {said or 'already closed'}")
    return bool(said), said or "This request is closed."


def ctl(st, cmd):
    if cmd == "inbox":
        print(json.dumps(listing(st)))
        return 0
    ok, words = take(st, sys.stdin.read(20000))
    print(words)
    for t in threading.enumerate():  # if systemd-run failed, the script runs in a thread here
        if t is not threading.current_thread():
            t.join()
    return 0 if ok else 1
