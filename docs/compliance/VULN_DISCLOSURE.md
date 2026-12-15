# Coordinated Vulnerability Disclosure Policy

**UCF control:** VDP-001
**Standard alignment:**

- ISO/IEC 29147:2018 (Vulnerability disclosure)
- ISO/IEC 30111:2019 (Vulnerability handling processes)
- IEC 81001-5-1:2021 §9.6 (Vulnerability handling)
- FDA premarket cybersecurity guidance (2023) §VI.G (Coordinated
  vulnerability disclosure)
- ENISA guidance on coordinated vulnerability disclosure

---

## 1. Reporting channel

**Preferred (private):**

- **GitHub Security Advisories** — private reporting at
  `https://github.com/<owner>/OS/security/advisories/new`
  (preferred for code-level findings; integrates with CVE issuance)
- **Email** — `security@nexusai.example` (placeholder until SP-1
  finalizes the production address; PGP key below)

**For sensitive reports** (active exploitation, PHI exposure,
patient-safety pathway):

- **Signal** — `# <handle to be assigned during SP-1 ops setup>`
- Mark email subject `URGENT-SAFETY` or `URGENT-PHI` — these go to
  on-call rotation and are triaged within hours.

**PGP key:**

```
<placeholder — generate during SP-1 / set during first key ceremony>
Fingerprint: TBD-SP1
```

Until the production key is published, encrypt sensitive content using
the GitHub-hosted public key on the security advisory page.

---

## 2. What to report

We accept reports of:

- Vulnerabilities in NexusAI OS kernel code (`src/`)
- MicroPython sandbox-escape paths (FFI boundary, lowering of trust,
  privilege escalation across module boundaries)
- RustCrypto misuse (nonce reuse, key-zeroization gaps, AEAD
  misconstruction, weak KDF parameters)
- PHI exposure paths (any path where PHI bytes can leak to logs, audit
  trail, network output, or unauthorized memory regions)
- FFI boundary issues (unsafe pointer handling, length confusion, UTF-8
  validity assumptions)
- Supply-chain concerns (signed-artifact verification gaps, dependency
  pinning failures, build-system reproducibility)
- Authentication / authorization weaknesses
- TLS / cryptographic protocol weaknesses (SSH, gRPC/TLS, HTTPS, OTA)
- Side-channel observations that have practical impact in our threat
  model

---

## 3. Out of scope

The following are explicitly out of scope for this VDP:

- **Third-party services** we integrate with but do not ship — report to
  the upstream vendor.
- **Social engineering** of staff, customers, or third parties.
- **Denial-of-service** that requires excessive resources (volumetric
  attacks, attacker-controlled CPU saturation under benchmarking) —
  unless it bypasses a documented rate-limit or affects safety control.
- **Vulnerabilities in `qemu/`** — this is upstream QEMU; report there.
  We will accept reports of integration bugs (e.g., NexusAI mis-using a
  QEMU API).
- **Best-practice findings without a concrete impact** — these are
  welcome as feature requests, not security reports; we will respond
  but they do not engage the SLAs below.
- **Self-XSS, missing security headers on non-sensitive pages,
  open-redirect-without-impact** — common low-value report patterns;
  please include exploitation context.

A finding being out of scope does **not** mean it will be ignored — we
respond to every well-formed report, but only in-scope findings engage
the disclosure-timeline obligations below.

---

## 4. Service Level Agreements

| Stage | Target |
|---|---|
| Acknowledgment of receipt | **2 business days** |
| Triage decision (severity + accept/reject) | **5 business days** |
| Patch deployed | per ANOM-001 §5: critical 7d, high 30d, medium 90d, low next release |
| Public disclosure | **default 90 days from triage**, see §7 |

Business days exclude weekends and US federal holidays. Reports flagged
`URGENT-SAFETY` or `URGENT-PHI` engage 4-hour acknowledgment and
24-hour triage targets.

---

## 5. Triage

On triage we classify:

- **Severity** — CVSS v3.1 vector + base score
- **Software safety class** — IEC 62304 class A / B / C
- **Patient-safety pathway** — yes / no
- **PHI-exposure pathway** — yes / no
- **Customer action required** — yes / no

The reporter receives the triage decision and any clarifying questions
within the §4 SLA.

---

## 6. Patch development

Patch development follows ANOM-001 §4: a regression test must exist
before close. The reporter is invited to verify the fix in a
pre-release build under embargo.

---

## 7. Coordinated disclosure timeline

**Default:** 90 calendar days from triage to public disclosure.

**Extensions** are negotiated case-by-case for:

- Hardware-vendor coordination (firmware updates, microcode)
- Cross-vendor coordination (industry-wide issue)
- Customer migration windows for breaking changes

**Acceleration** is automatic if active exploitation is observed
in-the-wild — same-day public disclosure is on the table once a patch
exists, even if the original 90-day clock has not run out.

If the reporter and NexusAI cannot agree on a disclosure date, NexusAI
will publish the advisory at the 90-day mark with the reporter's
analysis included (or a fact-based summary if the reporter declines to
contribute).

---

## 8. CVE assignment

NexusAI is a **CNA-LR (CVE Numbering Authority — Limited Root)
candidate**. Until accreditation, CVE IDs are requested through MITRE
via the standard form on `cveform.mitre.org`.

Once accredited, NexusAI will issue CVEs directly for in-scope
products under our root; reporters receive the CVE ID at advisory
publication time at the latest, earlier when feasible.

---

## 9. Researcher safe harbor

Good-faith security research that:

- Does not access more PHI than necessary to demonstrate the issue
- Does not exfiltrate, retain, or share PHI obtained during the research
- Does not degrade service availability for customers
- Does not pivot beyond the scope of the issue under investigation
- Is reported through the channels in §1 with reasonable detail
- Allows the disclosure timeline of §7

…is **welcomed**. We will not pursue legal action, will not request that
hosting providers terminate accounts, and will publicly defend
researchers who acted within these bounds if a third party brings claims.

This safe harbor explicitly authorizes such testing under the US
Computer Fraud and Abuse Act and the EU NIS2 framework's
"vulnerability research" carve-outs to the extent permitted by
applicable law.

This safe harbor does **not** waive the privacy rights of patients —
PHI access during research is bounded by the necessity principle and
must be reported and discarded promptly.

---

## 10. Recognition

- Researchers are **named in published advisories** (opt-in;
  pseudonyms accepted).
- A **bug bounty** will be introduced once the org is bootstrapped (SP-1+).
- Until then, we maintain a public **acknowledgments page** at
  `docs/compliance/advisories/ACKNOWLEDGMENTS.md` (planned).

---

## 11. Advisory format

Each public advisory is a Markdown file under
`docs/compliance/advisories/<CVE-ID>.md` with at minimum:

- CVE ID
- Affected versions (range, pinned)
- Fixed versions
- CVSS v3.1 vector + base score
- IEC 62304 software safety class affected
- Patient-safety pathway (yes/no) — if yes, hazard ID linked
- Description (problem statement)
- Impact (what an attacker achieves)
- Mitigation (workaround for users who cannot upgrade immediately)
- Patch (link to commit + release tag)
- Credit (researcher names per §10)
- Timeline (report → triage → patch → disclosure)
- References (related CVEs, upstream advisories, RFCs)

The advisory is also published via:

- GitHub Security Advisory
- CVE.org / NVD (auto-flow once CNA-LR)
- Customer notification list (planned, SP-3)

---

## 12. Public advisory archive

`docs/compliance/advisories/` (directory created lazily on first
advisory) — every advisory ever published, immutable after
publication. Retraction is impossible; corrections are issued as
follow-up advisories that supersede.

---

## 13. Cross-references

- Anomaly log policy: `docs/compliance/ANOMALY_LOG.md` (ANOM-001)
- Post-market surveillance: `docs/compliance/POST_MARKET_SURVEILLANCE.md` (PMS-001)
- Risk register: `docs/compliance/RISK_REGISTER.md`
- Risk treatment: `docs/compliance/RISK_TREATMENT_PLAN.md`
- Top-level security overview: `SECURITY.md`
