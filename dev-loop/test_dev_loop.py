import importlib.util
import pathlib
import unittest

spec = importlib.util.spec_from_file_location("dev_loop", pathlib.Path(__file__).with_name("dev_loop.py"))
dev_loop = importlib.util.module_from_spec(spec)
spec.loader.exec_module(dev_loop)


class VerificationGateTests(unittest.TestCase):
    def test_done_needs_verified_at_and_commit(self):
        reqs = [{"id": "A-1", "status": "done", "verified_at": "2026-12-30", "commit": "abc1234"}]
        self.assertEqual(dev_loop.verification_warnings({}, reqs), [])
        reqs = [{"id": "A-1", "status": "done"}]
        out = dev_loop.verification_warnings({}, reqs)
        self.assertEqual(len(out), 2)
        self.assertTrue(any("verified_at" in w for w in out))
        self.assertTrue(any("commit" in w for w in out))

    def test_legacy_allowlist_suppresses_warning(self):
        reqs = [{"id": "A-1", "status": "done"}]
        self.assertEqual(dev_loop.verification_warnings({"legacy_verification": ["A-1"]}, reqs), [])

    def test_stale_legacy_entry_warns(self):
        reqs = [{"id": "A-1", "status": "done", "verified_at": "2026-12-30", "commit": "abc1234"}]
        out = dev_loop.verification_warnings({"legacy_verification": ["A-1"]}, reqs)
        self.assertEqual(len(out), 1)
        self.assertIn("remove it from the allowlist", out[0])

    def test_unknown_legacy_entry_warns(self):
        out = dev_loop.verification_warnings({"legacy_verification": ["Z-9"]}, [])
        self.assertEqual(len(out), 1)
        self.assertIn("unknown requirement", out[0])


if __name__ == "__main__":
    unittest.main()
