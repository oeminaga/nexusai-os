---
name: nexusai-site
description: Use when editing or refreshing the NexusAI OS public GitHub Pages site (docs/site/), the README positioning, release notes or any public statement about readiness, compliance, medical protocol support or board verification. Keeps public claims honest and gated by tools/ci/check_site.py.
---

# NexusAI OS public site and claims

NexusAI OS is **a 0.x release in active development, not certified or cleared for any regulated use**; it is a general-purpose OS, so responsibility for products built on it sits with integrators. The site is
for developers (edge/embedded AI and medical-device software); owner and
publisher is **Okyaz Eminaga**; license **GPL-2.0-only**. Credibility with
medical readers depends on never overclaiming. Design and plan:
`docs/superpowers/specs/2026-10-31-github-pages-open-source-design.md`.

## Before you edit anything

Read, in this order — claims come from these, never from memory or from the
current wording of the site:

1. `docs/PRODUCTION_READINESS.md` — the release gate; **it wins** over the site and README.
2. `SECURITY.md` — threat model, limitations, trust boundaries.
3. `docs/medical-protocols.md` plus the "Medical Protocol Runtime Surface" section of the gate.
4. `docs/evidence/board/manifest.json` — the only source for "board-verified" claims.
5. `README.md` maturity tags — which boards are silicon-verified vs QEMU-only.

## Rules

- **Vendors and users decide** (owner, 2026-12-14 and 2026-12-23): never write what the system is not for ("not for clinical use", "not a finished product", "not ready for production", "pre-production"). Say that vendors and users decide and are responsible, state the open items as facts, and link the gate. The `**Status:** Blocked` line in `docs/PRODUCTION_READINESS.md` is read by `scripts/production-readiness-checks.sh`: it changes only with the evidence.
- **Never write** production-ready, certified, HIPAA-compliant, FDA-approved/cleared, or clinically validated as an affirmative claim. Say "documented, not certified". Pressure to say otherwise (marketing, "the owner approved") is resolved by changing `docs/PRODUCTION_READINESS.md` first through the normal review, not by editing the site.
- **Medical protocols** stay inside the documented narrow surface: FHIR read-only; HL7 receive-and-ACK; DICOM C-ECHO, C-STORE (images, reports, waveforms, radiotherapy; kept, not interpreted), Study Root C-FIND/C-GET, worklist and exam reports (MPPS) that never change the order (a completed one leaves the worklist only under a switch that is off by default), no C-MOVE; 11073 association/event-report only; outbound only the read-only look-ups of `medical remote` (FHIR, HL7 patient query), tested against our own servers, and `medical send` (experimental, off by default, in no image: a clinician releases each set of readings, unless an Admin approved an app or the agent for `send-unattended`; received messages never relayed; its status and protocols come from the `MEDICAL SEND STATUS` block in `tools/site/site_content.py`). `medical.html` must keep stating these limits.
- **Verification wording:** the readiness-gate checks (watchdog reset, panic reset, `reboot`, wall-clock time, thermal throttle) are "board-verified" only when `docs/evidence/board/manifest.json` has a matching entry (it was empty on 2026-10-31); otherwise say "QEMU-verified" or "implemented". "Boots on silicon" for a board comes from the README maturity tags (today: Orange Pi 5B only).
- **Every claim links** to the repo file that supports it, using `https://github.com/oeminaga/nexusai-os/blob/main/<path>` (the checker confirms the path exists). If the repo moves, change `REPO_BASE` in `tools/ci/check_site.py` and re-point the links.
- Footer on every page: Okyaz Eminaga, GPL-2.0, the no-warranty / integrator-responsibility sentence. Do not invent logos or branding; the owner supplies them.
- No external resources (fonts, CDNs, scripts, analytics). No JS framework. Pages stay phone-width safe.
- Do not hand-edit `COMPLIANCE_*_CONTROLS.md` (generated). `HANDBOOK.md` is compiled into the on-device index: after a longer edit run the handbook host tests (`cargo test --target host-tuple --test kernel_unit_tests handbook`).
- Compliance statements trace to `docs/compliance/UCF.md`.

## Refreshing the site from the repo

1. Re-read the sources above; list what changed since the page was written (`git log --stat` on those files).
2. Update only the affected statements; move an item to "board-verified" only for what the manifest shows, and keep the rest "QEMU-verified".
3. Keep the wording style: "documented", "QEMU-verified", "board-verified", "not yet".

## Done means (run all, read the output)

```bash
python3 tools/ci/check_site.py          # claims, footer, links, no external loads
python3 tools/ci/check_third_party.py   # every bundled asset has recorded terms
python3 tools/ci/check_tree_hygiene.py
python3 tests/python/test_check_site.py
```

Then view the changed pages at 390 px width: no horizontal scroll. If the
checker's wording rule trips on your own honest sentence (for example a
sentence quoting a banned word), reword the page; do not loosen the rule.
