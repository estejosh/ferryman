import io, json, subprocess, sys, unittest
sys.path.insert(0, __file__.rsplit("fleet_guard_test", 1)[0])
import fleet_guard as g

NOLOGIN = lambda cwd: None
URL = lambda name, cwd: {"origin": "forgejo:estejosh/x.git", "gh": "git@github.com:estejosh/x.git"}.get(name, "")


def chk(cmd, cwd="X:/ferry/work/x", login=NOLOGIN):
    return g.check(cmd, cwd, login, URL)


class Guard(unittest.TestCase):
    def test_github_push_blocked(self):
        for c in ["git push github main", "git push https://github.com/a/b.git main",
                  "git -C r push gh HEAD", "git add . && git push github"]:
            self.assertIn("GitHub", chk(c) or "", c)

    def test_forgejo_push_allowed(self):
        self.assertIsNone(chk("git push origin main"))
        self.assertIsNone(chk("git push"))

    def test_ai_trailer_blocked(self):
        self.assertIn("trailers", chk('git commit -m "x\n\nCo-Authored-By: Claude <noreply@anthropic.com>"'))
        self.assertIsNone(chk('git commit -m "fix thing"'))

    def test_gh_switch_and_pr(self):
        self.assertTrue(chk("gh auth switch"))
        self.assertTrue(chk("gh pr create --fill"))

    def test_shindevlin_outside_hone(self):
        who = lambda cwd: "shindevlin"
        self.assertIn("Hone", chk("git push origin main", login=who))
        self.assertIn("Hone", chk("gh api repos/a/b/issues -f title=x", login=who))
        self.assertIsNone(chk("git push origin main", cwd="X:/ferry/repos/hone", login=who))
        self.assertIsNone(chk("gh api repos/a/b", login=who))  # read: no /user call

    def test_hook_exit_code(self):
        p = {"tool_name": "Bash", "tool_input": {"command": "git push github main"}, "cwd": "."}
        self.assertEqual(g.hook(io.StringIO(json.dumps(p))), 2)
        p["tool_input"]["command"] = "git status"
        self.assertEqual(g.hook(io.StringIO(json.dumps(p))), 0)

    def test_cli_exit_code(self):
        r = subprocess.run([sys.executable, g.__file__, "--command", "gh auth switch"], capture_output=True)
        self.assertEqual(r.returncode, 2)


if __name__ == "__main__":
    unittest.main()
