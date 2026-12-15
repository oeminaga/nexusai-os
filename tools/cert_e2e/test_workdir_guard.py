#!/usr/bin/env python3
"""Work-directory guard of the cert e2e harness (pure Python, no Docker).

  python3 tools/cert_e2e/test_workdir_guard.py

2026-11-26 harness review C1: an empty CERT_E2E_DIR used to resolve to the
current directory and `stack.py down --purge` removed it (from
`make test-cert-sync`: the whole checkout).  This proves the refusals.

Safety of the test itself: every path that is ever handed to a REMOVING call
(`purge_workdir`) is created inside this test's own TemporaryDirectory, and
`_purge` re-checks that before calling it.  Real paths (`/`, the home
directory, this checkout) are only ever given to the pure `*_refusal`
functions, which change nothing — so even a bug in the guard cannot delete
anything outside the temp directory.  `create_workdir` is only called on temp
paths too.
"""

from __future__ import annotations

import json
import os
import sys
import tempfile
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))

import common  # noqa: E402
from common import (MARKER, E2EError, create_workdir, purge_refusal,  # noqa: E402
                    purge_workdir, resolve_out, workdir_refusal)


class WorkdirGuard(unittest.TestCase):
    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="cert-e2e-guard-")
        self.tmp = Path(self._tmp.name).resolve()
        self.repo = self.tmp / "repo"
        self.home = self.tmp / "home"
        (self.repo / "src").mkdir(parents=True)
        (self.repo / "src" / "keep.rs").write_text("keep\n")
        self.home.mkdir()
        (self.home / "keep.txt").write_text("keep\n")
        self.sentinel = self.tmp / "sentinel"
        self.sentinel.write_text("must survive\n")

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def _purge(self, path: Path) -> None:
        # Test-side belt and braces: nothing outside the temp dir is ever
        # passed to the removing call.
        resolved = path.resolve()
        assert resolved != self.tmp and self.tmp in resolved.parents, resolved
        purge_workdir(path, self.repo, self.home)

    def assert_survivors(self) -> None:
        self.assertTrue(self.sentinel.is_file())
        self.assertTrue((self.repo / "src" / "keep.rs").is_file())
        self.assertTrue((self.home / "keep.txt").is_file())

    # ── empty = unset ──────────────────────────────────────────────────────
    def test_empty_env_is_the_default_not_the_current_directory(self) -> None:
        default = (self.repo / ".state" / "cert-e2e").resolve()
        for value in ("", "   "):
            self.assertEqual(resolve_out({"CERT_E2E_DIR": value}, self.repo), default)
        self.assertEqual(resolve_out({}, self.repo), default)
        self.assertNotEqual(resolve_out({"CERT_E2E_DIR": ""}, self.repo), Path.cwd().resolve())

    # ── pure refusals on real and fake dangerous paths (no deletion) ──────
    def test_root_home_repo_and_ancestors_are_refused(self) -> None:
        self.assertIn("filesystem root", workdir_refusal(Path("/"), self.repo, self.home))
        self.assertIn("home", workdir_refusal(self.home, self.repo, self.home))
        self.assertIn("repository", workdir_refusal(self.repo, self.repo, self.home))
        self.assertIsNotNone(workdir_refusal(self.tmp, self.repo, self.home))  # ancestor
        # The real checkout, its parent and the real home, checked only.
        real_repo, real_home = common.REPO, Path.home()
        for path in (real_repo, real_repo.parent, real_home, Path("/")):
            self.assertIsNotNone(workdir_refusal(path, real_repo, real_home), path)
            self.assertIsNotNone(purge_refusal(path, real_repo, real_home), path)

    def test_marked_root_or_repo_is_still_refused(self) -> None:
        # A marker cannot make the repository root purgeable.
        (self.repo / MARKER).write_text(json.dumps(
            {"tool": common.MARKER_TOOL, "dir": str(self.repo)}))
        self.assertIn("repository", purge_refusal(self.repo, self.repo, self.home))
        with self.assertRaises(E2EError):
            purge_workdir(self.repo, self.repo, self.home)  # refused before any removal
        self.assert_survivors()

    # ── marker ─────────────────────────────────────────────────────────────
    def test_unmarked_directory_is_refused_and_kept(self) -> None:
        work = self.tmp / "work"
        work.mkdir()
        (work / "data").write_text("x")
        self.assertIn("marker", purge_refusal(work, self.repo, self.home))
        with self.assertRaises(E2EError):
            self._purge(work)
        self.assertTrue((work / "data").is_file())

    def test_created_directory_is_purged_and_nothing_else(self) -> None:
        work = self.tmp / "state" / "cert-e2e"
        create_workdir(work, self.repo, self.home)
        self.assertEqual(os.stat(work).st_mode & 0o777, 0o700)
        self.assertEqual(os.stat(work / MARKER).st_mode & 0o777, 0o600)
        (work / "service").mkdir()
        (work / "service" / "k.pem").write_text("secret")
        self.assertIsNone(purge_refusal(work, self.repo, self.home))
        self._purge(work)
        self.assertFalse(work.exists())
        self.assertTrue((self.tmp / "state").is_dir())
        self.assert_survivors()

    def test_copied_or_linked_marker_is_refused(self) -> None:
        work = self.tmp / "work"
        create_workdir(work, self.repo, self.home)
        other = self.tmp / "other"
        other.mkdir()
        (other / MARKER).write_text((work / MARKER).read_text())  # names `work`
        self.assertIn("does not name", purge_refusal(other, self.repo, self.home))
        third = self.tmp / "third"
        third.mkdir()
        (third / MARKER).symlink_to(work / MARKER)
        self.assertIn("marker", purge_refusal(third, self.repo, self.home))
        link = self.tmp / "link"
        link.symlink_to(work)
        self.assertIn("symlink", purge_refusal(link, self.repo, self.home))
        for path in (other, third, link):
            with self.assertRaises(E2EError):
                self._purge(path)
        self.assertTrue((work / MARKER).is_file())

    def test_up_never_adopts_a_populated_unmarked_directory(self) -> None:
        populated = self.tmp / "populated"
        populated.mkdir()
        (populated / "file").write_text("x")
        with self.assertRaises(E2EError):
            create_workdir(populated, self.repo, self.home)
        self.assertFalse((populated / MARKER).exists())
        with self.assertRaises(E2EError):
            create_workdir(self.repo, self.repo, self.home)
        self.assertFalse((self.repo / MARKER).exists())
        empty = self.tmp / "empty"
        empty.mkdir()
        create_workdir(empty, self.repo, self.home)  # empty: adopted
        self.assertIsNone(purge_refusal(empty, self.repo, self.home))

    def test_a_live_other_run_holds_the_lock(self) -> None:
        # Review I2: the lock file next to the work directory names its run;
        # another live run (pid 1 stands in: always alive, never us) can
        # neither start nor tear down; a dead owner's lock is stale.
        work = self.tmp / "state" / "cert-e2e"
        saved = os.environ.get("CERT_E2E_OWNER_PID")
        try:
            os.environ["CERT_E2E_OWNER_PID"] = "1"
            common.acquire_lock(work)
            self.assertTrue(common.lock_path(work).is_file())
            os.environ["CERT_E2E_OWNER_PID"] = str(os.getpid())
            self.assertEqual(common.lock_holder(work)["owner_pid"], 1)
            with self.assertRaises(E2EError):
                common.acquire_lock(work)
            common.release_lock(work)  # not ours: kept
            self.assertTrue(common.lock_path(work).is_file())
            # A dead owner: stale, taken over, released by its new owner.
            common.write_private(common.lock_path(work), json.dumps({"owner_pid": 2 ** 22 + 7}))
            self.assertIsNone(common.lock_holder(work))
            common.acquire_lock(work)
            common.release_lock(work)
            self.assertFalse(common.lock_path(work).exists())
        finally:
            if saved is None:
                os.environ.pop("CERT_E2E_OWNER_PID", None)
            else:
                os.environ["CERT_E2E_OWNER_PID"] = saved

    def test_lock_is_taken_atomically_and_names_how_to_clear_it(self) -> None:
        # Final-fix review A2-1 (2026-11-26): O_EXCL create, so an existing
        # live lock is never overwritten; the refusal says how to clear a
        # stale one whose pid was reused.
        work = self.tmp / "state" / "cert-e2e"
        saved = os.environ.get("CERT_E2E_OWNER_PID")
        try:
            os.environ["CERT_E2E_OWNER_PID"] = "1"
            common.acquire_lock(work)
            before = common.lock_path(work).read_text()
            os.environ["CERT_E2E_OWNER_PID"] = str(os.getpid())
            with self.assertRaises(E2EError) as refused:
                common.acquire_lock(work)
            self.assertIn(f"rm '{common.lock_path(work)}'", str(refused.exception))
            self.assertEqual(common.lock_path(work).read_text(), before, "live lock untouched")
            self.assertEqual(list(work.parent.glob("*.stale.*")), [], "nothing left aside")
            # Re-acquiring our own lock is a no-op.
            os.environ["CERT_E2E_OWNER_PID"] = "1"
            common.acquire_lock(work)
            self.assertEqual(common.lock_path(work).read_text(), before)
            # A garbage lock (no owner) is stale: taken over.
            os.environ["CERT_E2E_OWNER_PID"] = str(os.getpid())
            common.lock_path(work).write_text("not json")
            common.acquire_lock(work)
            self.assertIsNone(common.lock_holder(work))
            self.assertEqual(json.loads(common.lock_path(work).read_text())["owner_pid"],
                             os.getpid())
            common.release_lock(work)
            self.assertFalse(common.lock_path(work).exists())
        finally:
            if saved is None:
                os.environ.pop("CERT_E2E_OWNER_PID", None)
            else:
                os.environ["CERT_E2E_OWNER_PID"] = saved

    def test_old_format_workdir_names_the_directory_to_remove(self) -> None:
        # Final-fix review A1-1: a pre-marker work directory is refused (never
        # auto-deleted) with the exact path to remove by hand.
        old = self.tmp / "old" / "cert-e2e"
        old.mkdir(parents=True)
        (old / "stack.json").write_text("{}")
        with self.assertRaises(E2EError) as refused:
            create_workdir(old, self.repo, self.home)
        self.assertIn(f"rm -rf '{old.resolve()}'", str(refused.exception))
        self.assertIn("older cert e2e harness", str(refused.exception))
        self.assertTrue((old / "stack.json").is_file(), "not deleted")

    def test_foreign_project_keeps_paths_with_spaces_whole(self) -> None:
        # Final-fix review A2-2: `docker ps` prints one working dir per line;
        # split() broke a path with a space into pieces that all looked
        # foreign.  No Docker: subprocess.run is replaced.
        import stack  # noqa: E402  (import has no side effects)
        mine = self.tmp / "my checkout" / "server" / "certsvc"
        mine.mkdir(parents=True)

        class Result:
            stdout = f"{mine}\n{mine}\n"

        saved_dir, saved_run = stack.CERTSVC_DIR, stack.subprocess.run
        try:
            stack.CERTSVC_DIR = mine
            stack.subprocess.run = lambda *a, **k: Result()
            self.assertIsNone(stack.foreign_project())
            Result.stdout = f"{mine}\n/elsewhere/server/certsvc\n"
            self.assertEqual(stack.foreign_project(), "/elsewhere/server/certsvc")
        finally:
            stack.CERTSVC_DIR, stack.subprocess.run = saved_dir, saved_run

    def test_write_private_replaces_a_planted_symlink(self) -> None:
        target = self.tmp / "victim"
        target.write_text("original\n")
        planted = self.tmp / "planted.key.pem"
        planted.symlink_to(target)
        common.write_private(planted, "secret")
        self.assertFalse(planted.is_symlink())
        self.assertEqual(target.read_text(), "original\n")
        self.assertEqual(os.stat(planted).st_mode & 0o777, 0o600)


if __name__ == "__main__":
    unittest.main(verbosity=2)
