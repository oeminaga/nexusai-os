"""Unit tests for tools/ci/check_workflow_policy.py (CI gap plan Task 1)."""
import os
import sys
import unittest

sys.path.insert(0, os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))

import yaml  # noqa: E402

import check_workflow_policy as policy  # noqa: E402


def _doc(text: str) -> dict:
    return yaml.safe_load(text)


class FloatingToolchainTests(unittest.TestCase):
    def test_flags_dtolnay_stable(self):
        doc = _doc(
            "jobs:\n  b:\n    runs-on: ubuntu-24.04\n    steps:\n"
            "      - uses: dtolnay/rust-toolchain@stable\n      - run: cargo build\n"
        )
        errs = policy.check_no_floating_toolchain(doc, "w.yml")
        self.assertEqual(len(errs), 1)
        self.assertIn("dtolnay/rust-toolchain@stable", errs[0])

    def test_pinned_action_passes(self):
        doc = _doc(
            "jobs:\n  b:\n    runs-on: ubuntu-24.04\n    steps:\n"
            "      - uses: ./.github/actions/rust-pinned\n      - run: cargo build\n"
        )
        self.assertEqual(policy.check_no_floating_toolchain(doc, "w.yml"), [])
        self.assertEqual(policy.check_cargo_jobs_use_pinned(doc, "w.yml"), [])

    def test_cargo_before_pinned_is_flagged(self):
        doc = _doc(
            "jobs:\n  b:\n    runs-on: ubuntu-24.04\n    steps:\n"
            "      - run: cargo fmt --check\n      - uses: ./.github/actions/rust-pinned\n"
        )
        errs = policy.check_cargo_jobs_use_pinned(doc, "w.yml")
        self.assertEqual(len(errs), 1)
        self.assertIn("runs cargo before", errs[0])

    def test_reusable_workflow_job_without_steps_is_ignored(self):
        doc = _doc("jobs:\n  p:\n    uses: org/repo/.github/workflows/x.yml@v1\n")
        self.assertEqual(policy.check_cargo_jobs_use_pinned(doc, "w.yml"), [])


SHA = "11d5960a326750d5838078e36cf38b85af677262"


class ExtendedPolicyTests(unittest.TestCase):
    def test_mutable_tag_is_flagged_and_sha_passes(self):
        bad = _doc("jobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@v4\n")
        good = _doc(f"jobs:\n  a:\n    runs-on: x\n    steps:\n      - uses: actions/checkout@{SHA} # v4\n")
        self.assertEqual(len(policy.check_actions_sha_pinned(bad, "w.yml")), 1)
        self.assertEqual(policy.check_actions_sha_pinned(good, "w.yml"), [])

    def test_slsa_generator_may_use_a_tag(self):
        doc = _doc(
            "jobs:\n  p:\n    uses: slsa-framework/slsa-github-generator/.github/workflows/"
            "generator_generic_slsa3.yml@v2.0.0\n"
        )
        self.assertEqual(policy.check_actions_sha_pinned(doc, "w.yml"), [])

    def test_host_tests_on_x86_are_flagged(self):
        doc = _doc(
            "jobs:\n  t:\n    runs-on: ubuntu-latest\n    steps:\n"
            "      - uses: ./.github/actions/rust-pinned\n"
            "      - run: cargo test --target x86_64-unknown-linux-gnu --tests\n"
        )
        self.assertEqual(len(policy.check_host_tests_on_arm(doc, "w.yml")), 1)

    def test_job_permissions_without_contents_are_flagged(self):
        doc = _doc(
            f"jobs:\n  c:\n    runs-on: x\n    permissions:\n      pull-requests: write\n"
            f"    steps:\n      - uses: actions/checkout@{SHA}\n"
        )
        self.assertEqual(len(policy.check_checkout_permissions(doc, "w.yml")), 1)

    def test_disabled_placeholder_job_is_flagged(self):
        doc = _doc("jobs:\n  z:\n    if: false\n    runs-on: x\n    steps:\n      - run: echo hi\n")
        self.assertEqual(len(policy.check_no_disabled_jobs(doc, "w.yml")), 1)

    def test_unreachable_event_guard_is_flagged(self):
        doc = _doc(
            "on:\n  schedule:\n    - cron: '0 6 * * *'\njobs:\n  d:\n"
            "    if: github.event_name == 'pull_request'\n    runs-on: x\n    steps:\n      - run: echo\n"
        )
        self.assertEqual(len(policy.check_event_guards_reachable(doc, "w.yml")), 1)


class RepositoryTests(unittest.TestCase):
    def test_repository_workflows_pass(self):
        self.assertEqual(policy.main([]), 0)


if __name__ == "__main__":
    unittest.main()
