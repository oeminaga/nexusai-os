#!/usr/bin/env python3
"""Tests for the NexusAI board/manufacturer catalog."""

from __future__ import annotations

import pathlib
import sys
import unittest

REPO_ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
sys.path.insert(0, str(REPO_ROOT / "tools"))

import nexusai_board_library as lib  # type: ignore  # noqa: E402


class BoardLibraryTests(unittest.TestCase):
    def test_expected_manufacturers_present(self) -> None:
        self.assertIn("Orange Pi", lib.MANUFACTURERS)
        self.assertIn("Raspberry Pi", lib.MANUFACTURERS)

    def test_orange_pi_5b_profile_is_addressable(self) -> None:
        profile = lib.get_board_profile("orangepi5b")
        self.assertIsNotNone(profile)
        assert profile is not None
        self.assertEqual(profile.display_name, "Orange Pi 5B")
        self.assertEqual(profile.manufacturer, "Orange Pi")
        self.assertEqual(profile.release_channel, "edge")
        self.assertTrue(profile.package_url)
        self.assertEqual(profile.resolved_image(), (lib.REPO_ROOT / ".state/board-images/orangepi-5b/disk.img").resolve())

    def test_profiles_for_orange_pi_include_plus_and_ai_station(self) -> None:
        names = [profile.display_name for profile in lib.board_profiles_for("Orange Pi")]
        self.assertIn("Orange Pi 5 Plus", names)
        self.assertIn("Orange Pi AI Station", names)
        self.assertIn("Orange Pi 5 Ultra", names)

    def test_board_photo_and_logo_paths_are_local_paths(self) -> None:
        profile = lib.get_board_profile("Orange Pi 5 Plus")
        self.assertIsNotNone(profile)
        assert profile is not None
        self.assertIsInstance(lib.board_photo_path(profile), pathlib.Path)
        self.assertIsInstance(lib.vendor_logo_path(profile), pathlib.Path)


if __name__ == "__main__":
    unittest.main(verbosity=2)
