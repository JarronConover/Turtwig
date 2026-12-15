"""mac-watch's return from offline: a short bridge stall must not wake orchestrators or leave marks behind."""
import importlib.machinery
import importlib.util
import time
import unittest
from pathlib import Path
from unittest import mock

BIN = Path(__file__).resolve().parent.parent


def load():
    loader = importlib.machinery.SourceFileLoader("mac_watch_under_test", str(BIN / "mac-watch"))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class ReturnTests(unittest.TestCase):
    def back(self, gone_secs, legs, waiting):
        """One successful probe after `gone_secs` offline: (features woken, details set, state)."""
        mw = load()
        st = {"waiting": waiting, "wake_features": ["f"]}
        snap = {"features": [{"id": "f", "status": "Building", "total_count": 1}], "legs": legs}
        details, woken = {}, []
        now = time.time()
        with mock.patch.object(mw.macstate, "probe", return_value=(True, None)), \
                mock.patch.object(mw.macstate, "read", return_value={"online": False, "offline_since": now - gone_secs}), \
                mock.patch.object(mw.macstate, "write"), \
                mock.patch.object(mw, "snapshot", return_value=snap), \
                mock.patch.object(mw, "set_detail", lambda leg, d: details.__setitem__(leg["id"], d)), \
                mock.patch.object(mw, "start_resume", woken.extend), \
                mock.patch.object(mw, "log"):
            mw.tick(st)
        return woken, details, st

    def leg(self, lid):
        return {"id": lid, "feature_id": "f", "phase": "building", "detail": "Waiting for the Mac"}

    def test_short_drop_restores_and_wakes_nobody(self):
        woken, details, st = self.back(120, [self.leg("a")], {"a": {"feature": "f", "prev_detail": "checking"}})
        self.assertEqual((woken, details, st["waiting"]), ([], {"a": "checking"}, {}))

    def test_short_drop_still_wakes_for_a_leg_that_waits_by_itself(self):
        woken, details, _ = self.back(120, [self.leg("a"), self.leg("b")], {"a": {"feature": "f", "prev_detail": "checking"}})
        self.assertEqual((woken, details), (["f"], {"a": "checking"}))

    def test_long_absence_wakes_and_leaves_marks_for_the_orchestrator(self):
        woken, details, _ = self.back(7200, [self.leg("a")], {"a": {"feature": "f", "prev_detail": "checking"}})
        self.assertEqual((woken, details), (["f"], {}))


if __name__ == "__main__":
    unittest.main()
