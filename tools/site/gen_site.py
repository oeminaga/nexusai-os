"""Static-site generator for docs/site (the HTML pages).  Run:

    python3 tools/site/gen_site.py [--out DIR]       # default: docs/site

Page bodies live in site_content.py (executed into this module's namespace).
CSS, the logo and media are committed files; only the .html pages are generated.
tools/ci/check_site.py is the claims/links gate for the output.
"""
import argparse
import pathlib

HERE = pathlib.Path(__file__).resolve().parent
_ap = argparse.ArgumentParser()
_ap.add_argument("--out", default=str(HERE.parents[1] / "docs" / "site"))
_ap.add_argument("--repo", default=str(HERE.parents[1]), help="repository root holding images/ manifests")
_args = _ap.parse_args()
OUT = pathlib.Path(_args.out)
REPO_DIR = pathlib.Path(_args.repo)
OUT.mkdir(parents=True, exist_ok=True)
# Cache-bust the stylesheet: GitHub Pages serves site.css with a long cache
# lifetime, so a new page could render against an old stylesheet (2026-12-01:
# the new footer showed as one squashed row). The query changes with content.
import hashlib as _hashlib
_css = OUT / "site.css"
if not _css.exists():  # --out to a scratch dir (tests): hash the committed stylesheet
    _css = HERE.parents[1] / "docs" / "site" / "site.css"
CSS_VER = _hashlib.sha256(_css.read_bytes()).hexdigest()[:10] if _css.exists() else "0"
R = "https://github.com/oeminaga/nexusai-os/blob/main/"
GH = "https://github.com/oeminaga/nexusai-os"
RT = "https://github.com/oeminaga/nexusai-os/tree/main/"


def tree_links(html):
    """Repo links to folders use GitHub's /tree/ form; /blob/ is for files."""
    import re
    def fix(m):
        rel = m.group(1)
        return f'href="{RT}{rel}' if (REPO_DIR / rel.split("#")[0].rstrip("/")).is_dir() else m.group(0)
    return re.sub(r'href="' + re.escape(R) + r'([^"#?]*)', fix, html)
NAV = [("features.html", "Features"), ("kernel.html", "Kernel"), ("get-started.html", "Get started"), ("drivers.html", "Drivers"), ("images.html", "Images"), ("medical.html", "Medical protocols"), ("roadmap.html", "Roadmap"), ("status.html", "Status"), ("contribute.html", "Community")]

def wrap_tables(html):
    """A wide table scrolls inside its own focusable region.  The table itself
    keeps `display: table`, so assistive technology still sees rows and columns
    (`display: block` on the table drops those roles in some browsers)."""
    return html.replace("<table>", '<div class="tscroll" role="region" aria-label="Table" tabindex="0"><table>').replace("</table>", "</table></div>")


def page(fname, title, desc, body):
    nav = "".join(f'<a href="{h}"{" aria-current=page" if h == fname else ""}>{t}</a>' for h, t in NAV)
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{title}</title>
<meta name="description" content="{desc}">
<meta name="color-scheme" content="light dark">
<meta property="og:type" content="website">
<meta property="og:title" content="{title}">
<meta property="og:description" content="{desc}">
<link rel="icon" href="logo-mark.svg" type="image/svg+xml">
<link rel="stylesheet" href="site.css?v={CSS_VER}">
</head>
<body>
<a class="skip" href="#main">Skip to content</a>
<header class="top"><div class="wrap">
<a class="brand" href="index.html"><img src="logo-mark.svg" alt="" width="28" height="28"> NexusAI OS</a>
<nav aria-label="Main">{nav}</nav>
</div></header>
<main class="wrap" id="main">
{wrap_tables(body)}
</main>
<footer><div class="wrap">
<div class="fcols">
<div class="fbrand"><a class="brand" href="index.html"><img src="logo-mark.svg" alt="" width="24" height="24"> NexusAI OS</a>
<p>An open-source operating system for medical devices and edge AI.</p>
<p><a href="{GH}">GitHub</a></p></div>
<nav aria-label="Project"><h2>Project</h2><ul>
<li><a href="features.html">Features</a></li>
<li><a href="roadmap.html">Roadmap</a></li>
<li><a href="status.html">Release status</a></li>
<li><a href="{R}CHANGELOG.md">Changelog</a></li>
<li><a href="{GH}">Source code</a></li>
</ul></nav>
<nav aria-label="Community"><h2>Community</h2><ul>
<li><a href="contribute.html">Contribute</a></li>
<li><a href="{GH}/discussions">Discussions</a></li>
<li><a href="{R}SUPPORT.md">Getting help</a></li>
<li><a href="{R}GOVERNANCE.md">Governance</a></li>
<li><a href="{R}CODE_OF_CONDUCT.md">Code of conduct</a></li>
</ul></nav>
<nav aria-label="Legal"><h2>Legal</h2><ul>
<li><a href="legal.html">Terms and notices</a></li>
<li><a href="{R}LICENSE">License (GPL-2.0-only)</a></li>
<li><a href="{R}NOTICE">Notice</a></li>
<li><a href="{R}THIRD_PARTY.md">Third-party licenses</a></li>
<li><a href="{R}SECURITY.md">Report a vulnerability</a></li>
</ul></nav>
</div>
<p class="fine">Copyright (C) AI VOBIS LLC and Okyaz Eminaga. NexusAI OS is free software under GPL-2.0-only, provided without warranty. It is pre-production software and is not certified as a medical device; integrators are responsible for the safety and regulatory status of products built on it. <a href="legal.html">Terms and notices</a>.</p>
</div></footer>
</body>
</html>
"""


FIG_ARCH = f"""<figure class="fig">
<svg viewBox="0 0 640 330" role="img" aria-labelledby="fa-t fa-d">
<title id="fa-t">NexusAI OS architecture</title>
<desc id="fa-d">Four layers: hardware at the bottom, the kernel above it, runtimes above the kernel, and services and the agent control plane on top.</desc>
<rect class="layer l4" x="20" y="14" width="600" height="68" rx="8"/>
<text class="lt" x="34" y="36">Services</text>
<rect class="box" x="34" y="44" width="170" height="28" rx="5"/><text class="bt" x="119" y="63">Agent control plane</text>
<rect class="box" x="214" y="44" width="200" height="28" rx="5"/><text class="bt" x="314" y="63">Medical listeners (mTLS)</text>
<rect class="box" x="424" y="44" width="182" height="28" rx="5"/><text class="bt" x="515" y="63">SSH / SFTP / gRPC</text>
<rect class="layer l3" x="20" y="92" width="600" height="68" rx="8"/>
<text class="lt" x="34" y="114">Runtimes</text>
<rect class="box" x="34" y="122" width="170" height="28" rx="5"/><text class="bt" x="119" y="141">MicroPython VM</text>
<rect class="box" x="214" y="122" width="200" height="28" rx="5"/><text class="bt" x="314" y="141">On-device LLM runtime</text>
<rect class="box" x="424" y="122" width="182" height="28" rx="5"/><text class="bt" x="515" y="141">NXGraph (vision)</text>
<rect class="layer l2" x="20" y="170" width="600" height="68" rx="8"/>
<text class="lt" x="34" y="192">Kernel (one binary)</text>
<rect class="box" x="34" y="200" width="130" height="28" rx="5"/><text class="bt" x="99" y="219">Scheduler + MMU</text>
<rect class="box" x="172" y="200" width="130" height="28" rx="5"/><text class="bt" x="237" y="219">Net + TLS 1.3</text>
<rect class="box" x="310" y="200" width="130" height="28" rx="5"/><text class="bt" x="375" y="219">EFS2 filesystem</text>
<rect class="box" x="448" y="200" width="158" height="28" rx="5"/><text class="bt" x="527" y="219">A/B OTA + audit chain</text>
<rect class="layer l1" x="20" y="248" width="600" height="68" rx="8"/>
<text class="lt" x="34" y="270">Hardware</text>
<rect class="box" x="34" y="278" width="170" height="28" rx="5"/><text class="bt" x="119" y="297">AArch64 CPU</text>
<rect class="box" x="214" y="278" width="130" height="28" rx="5"/><text class="bt" x="279" y="297">NPU + GPU</text>
<rect class="box" x="354" y="278" width="130" height="28" rx="5"/><text class="bt" x="419" y="297">SD / eMMC / NVMe</text>
<rect class="box" x="494" y="278" width="112" height="28" rx="5"/><text class="bt" x="550" y="297">Ethernet / USB</text>
</svg>
<figcaption>Figure 1. NexusAI OS layers. Source: <a href="{R}docs/architecture/system-overview.md">system overview</a>.</figcaption>
</figure>"""

FIG_FLOW = """<figure class="fig">
<svg viewBox="0 0 640 120" role="img" aria-labelledby="ff-t ff-d">
<title id="ff-t">From source to a running board</title>
<desc id="ff-d">Four steps: build the kernel, compose a disk image, write the SD card, boot the board and open the serial console.</desc>
<rect class="box big" x="10" y="30" width="135" height="60" rx="8"/><text class="bt" x="77" y="55">1. Build</text><text class="st" x="77" y="74">make image-...</text>
<rect class="box big" x="175" y="30" width="135" height="60" rx="8"/><text class="bt" x="242" y="55">2. Image</text><text class="st" x="242" y="74">disk.img</text>
<rect class="box big" x="340" y="30" width="135" height="60" rx="8"/><text class="bt" x="407" y="55">3. Write</text><text class="st" x="407" y="74">GUI or CLI</text>
<rect class="box big" x="505" y="30" width="125" height="60" rx="8"/><text class="bt" x="567" y="55">4. Boot</text><text class="st" x="567" y="74">UART 1500000</text>
<path class="arrow" d="M147 60h26M312 60h26M477 60h26"/>
</svg>
<figcaption>Figure 2. The path from source to a booted board.</figcaption>
</figure>"""

def card(h, p, href=None, cta=None):
    link = f'<p><a href="{href}">{cta}</a></p>' if href else ""
    return f'<div class="card"><h3>{h}</h3><p>{p}</p>{link}</div>'

exec(open(HERE / 'site_content.py', encoding='utf-8').read())

medical = f"""
<h1>Medical protocols</h1>
<p class="lead">NexusAI OS is a general-purpose operating system that medical-device makers can build on. It includes four medical protocol listeners and a documented compliance program; the regulatory status of a product built on it belongs to its manufacturer.</p>

<section>
<h2>Security model</h2>
<ul>
<li>TLS 1.3 only with hybrid post-quantum key agreement (<code>X25519MLKEM768</code>) and ML-DSA-65 CertificateVerify by default. Classical identities require an explicit migration build. The TLS stack is custom and has <strong>not</strong> been externally audited.</li>
<li>SSH uses the <code>mlkem768x25519-sha256</code> hybrid and ML-DSA-65 host/user authentication by default; classical compatibility is migration-only.</li>
<li>Filesystem encryption at rest protects confidentiality only: data extents carry no integrity tag, and the default key is ephemeral per boot. Signed A/B OTA artifacts with rollback protection.</li>
<li>The outbound TLS client authenticates a server by a pinned certificate or by validating its chain up to a trust anchor the operator sets per host. There is no built-in CA list and no CRL or OCSP lookup; the operator can revoke a certificate by its fingerprint. Tested on the host and in QEMU, not on a board.</li>
<li>Hash-chained audit log with an on-device verifier.</li>
</ul>
<p><a href="{R}SECURITY.md">SECURITY.md</a> · <a href="{R}docs/security/THREAT_MODEL_REFRESH.md">Threat model</a></p>
</section>

<section>
<h2>Protocol listeners and their limits</h2>
<p>All four listeners accept only TLS 1.3 with mutual TLS: a client without a trusted certificate is refused. Each one is a build feature, so an image carries only the listeners it was built with. The surface is deliberately narrow. The network exchanges in this table were exercised from host clients against the kernel in QEMU, not on a board; the console views ran in QEMU only in the recordings below, and image decoding is covered by host tests only. None of it has been tested against an external interoperability suite or a real device from another vendor. The table describes what is implemented; it is not a conformance claim.</p>
<table>
<thead><tr><th>Protocol</th><th>Port</th><th>What it does</th><th>What it does not do</th></tr></thead>
<tbody>
<tr><td>FHIR R4 (HTTPS)</td><td>8443</td><td>Serves a read-only surface: the <code>metadata</code> capability statement, the device's own <code>DeviceDefinition</code>, the project's profile for it (a StructureDefinition) and a GraphQL endpoint. <code>DeviceDefinition/$validate</code> checks a resource you post against that profile and answers with an OperationOutcome; it stores nothing. Once an administrator has switched remote reads on at the device console (off by default), a client whose certificate holds the separate patient-data grant can also read and search what the HL7 listener keeps as <code>Patient</code>, <code>Encounter</code>, <code>Observation</code> and <code>ServiceRequest</code> resources shaped to US Core 6.1.0, and check a posted resource of those types with <code>$validate</code></td><td>No create, update or delete. The patient resources follow the project's own reading of the US Core required elements: they have not been run against the HL7 validator or the Inferno test kit, there is no SMART app launch, and the endpoint is not a US Core server. A resource the sender left incomplete is served without the profile claim. Searches take a short fixed list of parameters and refuse the rest. Paging (<code>_count</code>, <code>_offset</code> and next/previous links), one sort key per type and <code>_include</code> of the patient exist but have host tests only so far; a page is a view of that moment, because the records behind it change. No chained search or reverse includes. The device's own profile is a draft. No terminology lookups</td></tr>
<tr><td>HL7 v2 over MLLP</td><td>2575</td><td>Parses each message with the delimiters it declares and replies AA, AE or AR. Admissions, transfers and discharges (ADT A01, A02, A03, A04, A06, A07, A08, A11, A12, A13) update a bed census; orders (ORM^O01, OML^O21, OMG^O19, OMI^O23) and results (ORU^R01 and the point-of-care R30, R31, R32) go into a list of recent orders and results. A repeated message is acknowledged but kept once. A signed-in clinician reads these on the local console</td><td>Kept in memory only, until restart: 64 census places, 64 orders, 256 results. Received values never appear on a monitor screen and never raise an alarm. Other message types are acknowledged and not processed. Nothing is forwarded to other systems</td></tr>
<tr><td>DICOM SCP</td><td>11112</td><td>C-ECHO verification. C-STORE for Secondary Capture, saved as a DICOM Part 10 file. C-FIND (Study Root) over the stored objects at study, series and image level, with exact, wildcard, UID-list and date-range matching. Stores Implicit VR, Explicit VR, JPEG Baseline, lossless JPEG and RLE objects. Uncompressed grayscale and RGB images, the same images under lossless JPEG or RLE, and 8-bit JPEG Baseline ones, decode for device Python. A Modality Worklist query is answered from the HL7 orders the device holds in memory, one entry per open order, only when the client certificate holds both the query grant and the patient-data read grant and an administrator has switched remote reads of patient data on</td><td>Little endian only; no JPEG-LS or JPEG 2000. Lossless JPEG and RLE decoding is checked on the host against files written by GDCM, not yet on a device. No retrieval (C-MOVE, C-GET). The worklist is checked by host tests only and has not been run against a modality; it is gone after a reboot with the orders, has no procedure-step updates (MPPS), and an order that names no modality or station never matches a query that filters on one. A query returns at most 64 matches. Querying needs its own grant on the client certificate; a client holding it can query everything stored, not only its own objects</td></tr>
<tr><td>ISO/IEEE 11073-20601</td><td>11073</td><td>Manager role: association, configuration and event reports, release. Decodes measurements from the standard pulse oximeter, blood pressure, thermometer, weighing scale and glucose configurations, from an extended configuration whose numeric objects the device describes in its configuration report, and from variable-format reports, and keeps the most recent ones for a signed-in clinician to read on the local console</td><td>Runs over TLS on TCP, which is not a standard 11073 transport, so a device needs a TLS bridge to connect. Kept in memory only (8 devices, 32 measurements each, 24 hours). An extended configuration is kept only for the connection that reported it and only when every numeric object in it can be decoded; this path has host tests only and has not met a real device. No Bluetooth HDP. USB PHDC is recognised in code but has no data path</td></tr>
</tbody>
</table>
<p>Your own code can handle the messages. When an administrator switches script access on (it is off by default), a Python script on the device takes whole messages from the MLLP, DICOM and 11073 listeners with <code>mllp.open()</code>, <code>dicom.open()</code> and <code>ieee11073.open()</code>, while the kernel keeps the listener, the mutual TLS, the framing and the replies. While a script is attached, MLLP holds the acknowledgement until the script takes the message: after 5 seconds the sender gets AE "Receiver busy", and a message over 1 MiB gets AR "Message too large". The built-in HL7 processing steps aside while a script is attached.</p>
<p>Source of truth: <a href="{R}docs/PRODUCTION_READINESS.md">PRODUCTION_READINESS.md</a> and the <a href="{R}docs/medical-protocols.md">medical protocol guide</a>.</p>
</section>

<section id="listener-examples">
<h2>See the listeners run</h2>
<p>Each video is a recording of real exchanges: a host client, or a Python script on the device, talks to the kernel running in QEMU over mutual TLS 1.3, and the frames show what was sent, what the device answered and what its console printed. Lines starting with <code>#</code> are notes added by the recording script. All patient data is made up for the test. The kernel is a lab build in which the sign-in code is not checked, so the console views can be shown; a normal build checks it. Nothing here was recorded on a board or against another vendor&rsquo;s system.</p>
<div class="videos">
<figure><video controls preload="metadata" poster="media/nexusai-fhir-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-fhir-qemu.mp4" type="video/mp4"></video><figcaption>FHIR R4: the capability statement, the device&rsquo;s own DeviceDefinition, <code>$validate</code> accepting that resource and reporting the errors in a broken copy, and a client without a certificate answered 401.</figcaption></figure>
<figure><video controls preload="metadata" poster="media/nexusai-hl7-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-hl7-qemu.mp4" type="video/mp4"></video><figcaption>HL7 v2 over MLLP: an admission, an order and a result are acknowledged AA; the repeated result is acknowledged but kept once; a result without its OBR segment is answered AE. The console views then show the census, the order and the two results after a sign-in.</figcaption></figure>
<figure><video controls preload="metadata" poster="media/nexusai-dicom-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-dicom-qemu.mp4" type="video/mp4"></video><figcaption>DICOM: C-ECHO, two Secondary Capture images stored with C-STORE, a data set whose UIDs do not match its command refused with 0xA900, and C-FIND at study and image level. The stored Part 10 files are listed on the device.</figcaption></figure>
<figure><video controls preload="metadata" poster="media/nexusai-ieee11073-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-ieee11073-qemu.mp4" type="video/mp4"></video><figcaption>ISO/IEEE 11073-20601: association, a confirmed blood-pressure report and its confirmation, release, an agent with an unknown configuration, and the two measurements the manager kept, read on the console after a sign-in.</figcaption></figure>
<figure><video controls preload="metadata" poster="media/nexusai-medpy-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-medpy-qemu.mp4" type="video/mp4"></video><figcaption>Python on the device: <code>fhir.validate</code>, <code>hl7.parse</code>, <code>dicom.find</code> and <code>ieee11073.decode_report</code> call the same code as the listeners. Reading the stored DICOM objects and the kept census, results and measurements is refused until an administrator switches script access on.</figcaption></figure>
</div>
<h3>Run the same exchanges</h3>
<p>Both commands provision test certificates, build the kernel with the medical listeners, boot it in QEMU and talk to it from the host:</p>
<pre><code>make test-medical-e2e            # pass/fail checks on all four listeners
make record-medical-listeners    # the exchanges in these videos, recorded again</code></pre>
<p>Examples from the recording, as sent and as answered:</p>
<pre><code>POST /fhir/DeviceDefinition/$validate        (a DeviceDefinition without modelNumber; first issue shown)
HTTP/1.1 200 OK
{{"resourceType": "OperationOutcome", "issue": [{{"severity": "error", "code": "required",
  "details": {{"text": "The model number is required."}},
  "expression": ["DeviceDefinition.modelNumber"]}}]}}</code></pre>
<pre><code>MSH|^~\\&amp;|LAB1|HOSP|NEXUS|ICU|20261212101520||ORU^R01|DEMO-R1|P|2.5.1
PID|1||SYN-0001^^^HOSP^MR||Example^Synthetic||19800102|F
OBR|1|PL1|FL1|24331-1^Lipid panel^LN
OBX|1|NM|2093-3^Cholesterol^LN||182|mg/dL|&lt;200||||F

MSA|AA|DEMO-R1|Message accepted</code></pre>
<pre><code>C-FIND-RQ  level STUDY, PatientID = DEMO-0001
  pending 0xFF00  PatientID=DEMO-0001  PatientName=DEMO^SYNTHETIC  StudyDate=20261212
  final   0x0000  (1 match)</code></pre>
<pre><code>device% medical ieee11073 measurements --by &lt;user&gt; &lt;password&gt; &lt;code&gt;
medical ieee11073 measurements: 2 record(s) from 1 agent(s)
       3 s ago  handle=1  diastolic (18950)  80 mmHg
       3 s ago  handle=1  systolic (18949)  120 mmHg</code></pre>
<pre><code>import hl7
r = hl7.parse(message)                 # the listener's own parser
for rep in r['reports']:
    for x in rep['obx']:
        print(x['id_code'], x['id_text'], '=', x['value'], x['units'])
# 2093-3 Cholesterol = 182 mg/dL</code></pre>
<p>How to use the listeners and the Python functions: <a href="{R}docs/development/medical-listeners.md">medical listeners guide</a>.</p>
<p>The recording script is <a href="{R}tools/site/record_medical_listeners.py">tools/site/record_medical_listeners.py</a>; the test clients are in <a href="{R}tools/medical_test_env/README.md">tools/medical_test_env</a>.</p>
</section>

<section>
<h2>Compliance program</h2>
<p>The repository carries a Unified Control Framework mapped to SOC 2, ISO 27001, ISO 27701, ISO 13485, IEC 62304, ISO 14971, IEC 81001-5-1, HIPAA and FDA premarket guidance. This is documentation, traceability and process, built to support a manufacturer's certification work.</p>
<p><a href="{R}docs/compliance/UCF.md">Unified Control Framework</a> · <a href="{R}docs/security/PRODUCTION_GATE_CHECKLIST.md">Production gate checklist</a></p>
</section>

<section>
<h2>Before you deploy</h2>
<p>Read <a href="status.html">Release status</a> for what is verified.</p>
</section>
"""

status = f"""
<h1>Release status</h1>
<p class="lead">This page lists what is verified and what remains before production deployments. It summarizes the public release gate. The gate itself is the source of truth and changes: <a href="{R}docs/PRODUCTION_READINESS.md">docs/PRODUCTION_READINESS.md</a>.</p>

<section>
<h2>What remains before production deployments</h2>
<ul>
<li><strong>No external audit</strong> of the custom TLS and crypto implementation. The threat model treats this as blocking.</li>
<li><strong>Development provisioning:</strong> the checked-in configuration is a development one. A per-device tool generates the certificate, SSH host key and storage seed, and the host key is stable once either is provisioned; production still needs a manufacturing CA and a root secret kept off the boot medium.</li>
<li><strong>Hardware trust story</strong> per target: secure boot, key storage, rollback protection. IOMMU isolation for the NPU runs on the Orange Pi 5B (the deliberate-fault test is still to come), and the monotonic counter can be simulated.</li>
<li><strong>Board evidence missing:</strong> watchdog reset, fault response, trusted time, soak and recovery are largely QEMU-verified only.</li>
<li><strong>OTA is not yet rehearsed on a board:</strong> delivery, boot control and the boot-confirmation health gate work on the SD boot medium in code and pass in QEMU, but no update has been staged, confirmed or rolled back on real hardware. The download is plain HTTP (the signed artifact is verified, the transport is not authenticated), and the first stage does not yet fall back when a slot fails to load.</li>
<li><strong>Outbound TLS</strong> validates server certificate chains for hosts the operator gave a trust anchor and refuses unconfigured hosts by default; there is no built-in CA list and no CRL or OCSP lookup (only an operator-kept list of revoked certificate fingerprints), and this path is tested on the host and in QEMU, not on a board.</li>
<li><strong>Filesystem encryption is confidentiality-only:</strong> data extents carry no integrity tag, and the default key is ephemeral per boot.</li>
<li><strong>Release process:</strong> signed artifacts, dependency review and SBOM are documented as requirements for a production release.</li>
<li><strong>Narrow medical protocols,</strong> not validated against external interoperability suites.</li>
<li><strong>Networking:</strong> IPv4 only; Wi-Fi, cellular and Bluetooth have no data path yet.</li>
</ul>
</section>

<section>
<h2>What works today</h2>
<ul>
<li>Signed OTA flow with rollback guard and replay protection, in QEMU.</li>
<li>Key-only SSH with throttling and a hash-chained audit log.</li>
<li>A large host and QEMU test suite, fuzzing in CI, SBOM and provenance generation.</li>
<li>One board (Orange Pi 5B) boots on silicon.</li>
</ul>
</section>

<section>
<p>Roadmap: <a href="{R}ROADMAP.md">ROADMAP.md</a> · Vulnerabilities: <a href="{R}SECURITY.md">private advisory process</a></p>
</section>
"""

legal = f"""
<h1>Terms and notices</h1>
<p class="lead">The terms that apply to NexusAI OS and to this website. The files in the repository are the authority; this page summarises them.</p>

<section>
<h2>License</h2>
<p>NexusAI OS is copyright (C) AI VOBIS LLC and Okyaz Eminaga and is free software under the <a href="{R}LICENSE">GNU General Public License, version 2 only</a> (SPDX: GPL-2.0-only). You may use, study, change and share it under that license. If you distribute it, changed or not, the license requires you to make the corresponding source available under the same terms.</p>
</section>

<section>
<h2>No warranty</h2>
<p>NexusAI OS is provided without any warranty, including the implied warranties of merchantability and fitness for a particular purpose, as stated in sections 11 and 12 of the license. There is no service-level agreement and no commercial support offering at this time; see <a href="{R}SUPPORT.md">Getting help</a>.</p>
</section>

<section>
<h2>Regulatory status</h2>
<p>NexusAI OS is a general-purpose operating system. It is pre-production software and has not been certified against any medical-device or privacy standard. The compliance documents in the repository describe the controls the project is building toward; they are not a certification. <a href="{R}docs/PRODUCTION_READINESS.md">PRODUCTION_READINESS.md</a> lists the open release blockers, and <a href="status.html">Release status</a> shows what is verified on which board.</p>
<p>Anyone who builds a product on NexusAI OS is responsible for that product&rsquo;s safety, clinical validation and regulatory status. Demonstration screens, simulated vital signs and on-device AI answers are not clinical advice.</p>
</section>

<section>
<h2>Programs you run on a device</h2>
<p>The copyright holder&rsquo;s intent, in the spirit of the Linux kernel&rsquo;s syscall note, is that Python scripts, skills, agent manifests, model files and data loaded onto or run on a NexusAI OS device through its documented interfaces are not, merely by doing so, derivative works of the kernel. This statement is in the <a href="{R}NOTICE">NOTICE</a> file and has not yet been reviewed by counsel.</p>
</section>

<section>
<h2>Third-party components</h2>
<p>Third-party code, firmware, models and media keep their own licenses and are not relicensed under GPL-2.0-only. <a href="{R}THIRD_PARTY.md">THIRD_PARTY.md</a> lists them.</p>
</section>

<section>
<h2>Security</h2>
<p>Please report vulnerabilities privately, as described in <a href="{R}SECURITY.md">SECURITY.md</a>, not in public issues.</p>
</section>

<section>
<h2>This website</h2>
<p>This site is a set of static pages. It loads no external scripts, sets no cookies and includes no analytics; the home page uses a small inline script for its tabs and video list. Links to GitHub take you to a service with its own terms and privacy policy.</p>
</section>

<section>
<h2>Contributions</h2>
<p>Contributions are accepted under the project license with a Developer Certificate of Origin sign-off; see <a href="{R}CONTRIBUTING.md">CONTRIBUTING.md</a> and the <a href="{R}CODE_OF_CONDUCT.md">code of conduct</a>.</p>
</section>
"""

contribute = f"""
<h1>Community</h1>
<p class="lead">NexusAI OS is open source under GPL-2.0-only and stewarded by AI VOBIS LLC and Okyaz Eminaga. We want people who work on embedded systems, edge AI and medical-device software.</p>

<section>
<h2>Start here</h2>
<div class="grid">
{card("Build and run", "Get a QEMU boot and the host tests running.", R + "CONTRIBUTING.md", "CONTRIBUTING.md")}
{card("Feature requests", "Larger ideas start as a feature-request issue or a Discussions Ideas thread so scope is agreed before code.", GH + "/issues/new/choose", "Open a feature request")}
{card("Pull requests", "Small fixes go straight to a pull request. Sign your commits (DCO) and say whether you verified on a board or only in QEMU.", GH + "/pulls", "See open pull requests")}
{card("Hardware results", "Ran it on a board? A bring-up report is one of the most useful contributions.", GH + "/issues/new/choose", "Report a bring-up")}
</div>
</section>

<section>
<h2>Community</h2>
<ul>
<li><a href="{GH}/discussions">Discussions</a> for questions and ideas</li>
<li><a href="{R}CODE_OF_CONDUCT.md">Code of conduct</a></li>
<li><a href="{R}GOVERNANCE.md">Governance</a> and <a href="{R}MAINTAINERS">maintainers</a></li>
<li><a href="{R}SUPPORT.md">Getting help</a> (community support, no SLA)</li>
<li><a href="{R}SECURITY.md">Report a vulnerability</a> privately, never in a public issue</li>
</ul>
</section>

<section id="cite">
<h2>Cite NexusAI OS</h2>
<p>If you build a product or a derived system on NexusAI OS, please say so, for example &ldquo;Based on NexusAI OS&rdquo; with a link to the repository, in its documentation or its about screen. This is a request, not a license condition; the license itself keeps the copyright notices in place.</p>
<p>If you use NexusAI OS in academic work or in an industry product, please cite it. The repository includes a <a href="{R}CITATION.cff">CITATION.cff</a> file that GitHub and reference managers read.</p>
<pre><code>@software{{nexusai_os,
  author  = {{Eminaga, Okyaz}},
  title   = {{{{NexusAI OS}}}},
  year    = {{2026}},
  url     = {{https://github.com/oeminaga/nexusai-os}},
  license = {{GPL-2.0-only}}
}}</code></pre>
</section>

<section>
<h2>Licensing</h2>
<p>Code is GPL-2.0-only. Bundled assets and vendored code keep their own terms: <a href="{R}THIRD_PARTY.md">THIRD_PARTY.md</a>.</p>
</section>
"""


get_started = f"""
<h1>Get started</h1>
<p class="lead">Build an image, write it to an SD card with a graphical imager or the command line, and boot a board. The Orange Pi 5B is the one board verified on silicon.</p>
{FIG_FLOW}

<section id="dev-tools">
<h2>Optional: set up your editor and AI assistants</h2>
<p>The development installer sets up the VS Code extension and shared NexusAI skills for Claude Code, Codex and Kimi Code. Its built-in preflight reports missing requirements before changing files. Make is optional for installation, although OS builds still use the repository's documented toolchain.</p>
<pre><code># Windows CMD
tools\\install_dev_tools.cmd

# Windows PowerShell
powershell -ExecutionPolicy Bypass -File .\\tools\\install_dev_tools.ps1

# macOS
./tools/install_dev_tools.command

# Linux
./tools/install_dev_tools.sh

# Any platform with Python 3
python3 tools/install_dev_tools.py</code></pre>
<p>Use <code>--check</code> for the installation preflight, <code>--dry-run</code> to preview changes, and <code>--uninstall</code> to remove only tools owned by the installer. The <a href="{R}docs/development/ai-coding-assistants.md">development-environment guide</a> covers kernel builds, C and Rust drivers, assistant invocation and deployment safety.</p>
<h3>Open the tools after installation</h3>
<ul>
<li><strong>VS Code:</strong> Open the OS repository and select <strong>NexusAI OS</strong> in the Activity Bar, or find its commands in the Command Palette.</li>
<li><strong>Claude Code:</strong> <code>/nexusai-os-dev &lt;request&gt;</code></li>
<li><strong>Codex:</strong> <code>$nexusai-os-dev &lt;request&gt;</code> or select the skill through <code>/skills</code>.</li>
<li><strong>Kimi Code:</strong> <code>/skill:nexusai-os-dev &lt;request&gt;</code>; optional plugin commands begin with <code>/nexusai-os:</code>.</li>
</ul>
</section>

{NEW_APP}

<section id="images">
<h2>1. Pick your board and download an image</h2>
<p>We are preparing a ready-to-write image for each board. They will be listed on the <a href="images.html">Images page</a> with a SHA-256 checksum for every file, and you can verify before writing. Until then, each board builds from source. <code>make flash</code> in step 2 builds the image and writes the card in one go; the build targets below are for building an image without writing it. Built images land in <code>.state/board-images/&lt;board&gt;/disk.img</code>, and the Orange Pi 5B's in <code>.state/rk3588-boot/</code>.</p>
<table>
<thead><tr><th>Board</th><th>Status</th><th>Download</th><th>Build from source</th></tr></thead>
<tbody>
<tr><td>Orange Pi 5B (RK3588S)</td><td>Boots on silicon</td><td>Coming soon</td><td><code>make image-orangepi-5b-nomodels</code><br>LLM appliance: <code>make image-orangepi-5b-full</code></td></tr>
<tr><td>Orange Pi 5 Plus</td><td>Board profile; not verified on silicon</td><td>Coming soon</td><td><code>make image-orangepi-5-plus</code></td></tr>
<tr><td>Orange Pi 5 Ultra</td><td>Board profile; not verified on silicon</td><td>Coming soon</td><td><code>make image-orangepi-5-ultra</code></td></tr>
<tr><td>Orange Pi AI Station</td><td>Board profile; not verified on silicon</td><td>Coming soon</td><td><code>make image-orangepi-ai-station</code></td></tr>
<tr><td>Raspberry Pi</td><td>Scaffold</td><td>Coming soon</td><td><code>make image-raspberry-pi</code> (needs Raspberry Pi boot files)</td></tr>
<tr><td>Arduino Ventuno Q</td><td>Scaffold</td><td>Coming soon</td><td><code>make image-arduino-ventuno-q</code></td></tr>
<tr><td>TI AM62x</td><td>Scaffold</td><td>Coming soon</td><td><code>make image-ti-am62x</code></td></tr>
<tr><td>QEMU <code>virt</code> (no hardware)</td><td>Reference platform</td><td>Not needed</td><td><code>make run-8s</code></td></tr>
</tbody>
</table>
<p>Once an image is downloaded, the graphical imager in step 2 can write it directly. Check it first with <code>shasum -a 256 &lt;file&gt;</code> against the published checksum.</p>
<p>The Orange Pi 5B boots through the skeleton bootloader and TF-A BL31; its image needs no U-Boot. Per-board details and flashing options are in <a href="{R}docs/deployment/FLASHING.md">the flashing runbook</a>. Maturity tags come from the <a href="{R}README.md">README</a>.</p>
</section>

<section>
<h2>2. Write the card</h2>
<h3>Graphical: NexusAI Imager</h3>
<p>A guided flow: choose a board from the library, choose the image and the target device, then write with live output and verification. It refuses system disks.</p>
<pre><code>make imager        # desktop window (Electron: macOS, Windows, Ubuntu)
make imager-web    # same UI in your browser</code></pre>
<h3>Graphical: media wizard</h3>
<pre><code>make board-media-gui</code></pre>
<h3>Command line: <code>make flash</code></h3>
<p>This is the command we use ourselves. It builds the image for the board, finds the card, asks before it writes, verifies the write and ejects the card.</p>
<pre><code>make flash BOARD=orangepi-5b DEV=1            # full image: kernel, models, prompt seed
make flash BOARD=orangepi-5b DEV=1 MODELS=0   # kernel only, for driver and board work
make flash                                    # asks for the board and the card</code></pre>
<ul>
<li><strong>The card.</strong> With one SD card inserted it is selected for you and shown in the final prompt. With none or several, the disks are listed and you choose. <code>DEVICE=/dev/disk4</code> names it yourself.</li>
<li><strong>Bench or production.</strong> <code>DEV=1</code> writes a bench image with no per-device identity. Without it, the other boards expect <code>SERIAL=</code>, <code>HOSTNAME_ARG=</code>, <code>CA_CERT=</code> and <code>CA_KEY=</code> and inject a device identity after the write. The Orange Pi 5B image has no boot partition to inject into, so it is always flashed with <code>DEV=1</code>.</li>
<li><strong>Save your choices.</strong> <code>make flash-config BOARD=orangepi-5b DEV=1</code> stores them, and afterwards plain <code>make flash</code> is enough.</li>
<li><strong>The built image is deleted</strong> after a successful write, because the card has it and a full 5B image is about 13 GiB. <code>KEEP_IMAGE=1</code> keeps it.</li>
<li><strong>First full 5B build.</strong> It needs the model packs on your machine, and it prepares the prompt seed when that is missing or out of date, which takes about 25 minutes.</li>
<li><strong>Data on the card.</strong> Recordings, users and the audit log on a card that already ran NexusAI OS are kept. <code>WIPE_FS_VOLUME=1</code> erases them and asks for a typed confirmation.</li>
</ul>
<h3>Command line: write an image you already have</h3>
<pre><code>make flash-list    # find your card; never pick a SYSTEM disk
make flash-image IMAGE=&lt;path to the image&gt; DEVICE=/dev/disk4 FLASH_CONFIRM=1</code></pre>
<div class="note"><strong>Writing a disk erases it.</strong> The flasher refuses internal and system disks, devices over 1 TiB and devices under 64 MiB, then verifies the write with a SHA-256 readback and records an audit entry. Always check <code>make flash-list</code> before you confirm.</div>
<p>Full runbook, per-device identity injection and checksum options: <a href="{R}docs/deployment/FLASHING.md">FLASHING.md</a>.</p>
</section>

<section>
<h2>3. Boot and connect</h2>
<ul>
<li>Insert the card, power the board, and attach a USB serial adapter. Console: <code>screen /dev/cu.usbserial-0001 1500000</code> (baud rate <strong>1500000</strong>; use the <code>cu.*</code> node on macOS).</li>
<li>Details, wiring and troubleshooting: <a href="{R}docs/ORANGEPI_5B_BOARD.md">Orange Pi 5B board guide</a> and the <a href="{R}HANDBOOK.md">handbook</a>.</li>
<li>No board? <code>make run</code> boots the same kernel in QEMU.</li>
</ul>
<p>Before you deploy, read <a href="status.html">Status</a> for what is verified on which board.</p>
</section>
"""

import html as _html
import json as _json

BOARD_NAMES = {"orangepi-5b": "Orange Pi 5B", "orangepi-5-plus": "Orange Pi 5 Plus",
               "orangepi-ai-station": "Orange Pi AI Station", "orangepi-5-ultra": "Orange Pi 5 Ultra",
               "raspberry-pi": "Raspberry Pi", "arduino-ventuno-q": "Arduino Ventuno Q", "ti-am62x": "TI AM62x"}
BOARD_MARKERS = {"orangepi-5b": "image-orangepi-5b-full", "orangepi-5-plus": "image-orangepi-5-plus",
                 "orangepi-ai-station": "image-orangepi-ai-station", "orangepi-5-ultra": "image-orangepi-5-ultra",
                 "raspberry-pi": "image-raspberry-pi", "arduino-ventuno-q": "image-arduino-ventuno-q",
                 "ti-am62x": "image-ti-am62x"}
BOARD_STATUS = {"orangepi-5b": "Boots on silicon", "orangepi-5-plus": "Board profile; not verified on silicon",
                "orangepi-ai-station": "Board profile; not verified on silicon",
                "orangepi-5-ultra": "Board profile; not verified on silicon", "raspberry-pi": "Scaffold",
                "arduino-ventuno-q": "Scaffold", "ti-am62x": "Scaffold"}
TIER_LABELS = {"official": "Official", "verified": "Verified community", "unverified": "Unverified community"}


import importlib.util as _ilu

_spec = _ilu.spec_from_file_location("check_images", HERE.parents[0] / "ci" / "check_images.py")
_check_images = _ilu.module_from_spec(_spec)
_spec.loader.exec_module(_check_images)


def load_manifests(repo):
    """Only manifests that pass tools/ci/check_images.py are rendered (https-only
    URLs, plain GitHub handles) and only images hosted by the project are listed;
    a bad or not-yet-mirrored manifest never reaches a link."""
    out = []
    for f in sorted((repo / "images").glob("*/*.json")):
        try:
            m = _json.loads(f.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        rel = f.relative_to(repo).as_posix()
        if isinstance(m, dict) and not _check_images.validate_manifest(m, rel) and _check_images.is_hosted(m):
            out.append(m)
    return out


def _e(x):
    return _html.escape(str(x), quote=True)


def images_body(manifests):
    intro = (
        '<h1>Images</h1>\n<p class="lead">Ready-to-write NexusAI OS images, by board. Official images are built by the project '
        'from a release tag. Community images are submitted by users and developers, and every entry names its author and links its source.</p>\n'
        '<p class="note"><strong>Community images are the responsibility of their authors.</strong> '
        'Check the tier of an image before you use it.</p>\n'
        '<section>\n<h2>Check what you download</h2>\n<pre><code>shasum -a 256 &lt;file&gt;</code></pre>\n'
        '<p>Compare the result with the SHA-256 shown for the image.</p>\n</section>\n'
        '<section>\n<h2>Tiers</h2>\n<table>\n<thead><tr><th>Tier</th><th>Meaning</th></tr></thead>\n<tbody>\n'
        '<tr><td>Official</td><td>Built by project CI from a release tag</td></tr>\n'
        '<tr><td>Verified community</td><td>A maintainer rebuilt it from the author\'s recipe and the checksum matched, or the author has merged contributions to the project</td></tr>\n'
        '<tr><td>Unverified community</td><td>Passes the automated checks only</td></tr>\n</tbody>\n</table>\n</section>\n')
    if not manifests:
        return intro + ('<section>\n<p>No images have been published yet. See '
                        '<a href="{R}images/README.md">images/README.md</a> for how to submit an image.</p>\n</section>\n').replace("{R}", R)
    by_board = {}
    for m in manifests:
        by_board.setdefault(m["board"], []).append(m)
    parts = [intro]
    for slug in BOARD_NAMES:
        ms = by_board.get(slug)
        if not ms:
            continue
        ms.sort(key=lambda m: (not m.get("featured", False), ("official", "verified", "unverified").index(m["tier"]) if m["tier"] in ("official", "verified", "unverified") else 3, m["name"]))
        rows = []
        for m in ms:
            feat = ' <span class="tag t5b">Featured</span>' if m.get("featured") else ""
            gh = _e(m["author"]["github"]); an = _e(m["author"]["name"])
            rows.append(
                f'<tr><td><strong>{_e(m["name"])}</strong>{feat}<br>{_e(m["description"])}</td>'
                f'<td><span class="tag tier-{_e(m["tier"])}">{_e(TIER_LABELS.get(m["tier"], m["tier"]))}</span></td>'
                f'<td>{_e(m["base_version"])}</td>'
                f'<td>{an} (<a href="https://github.com/{gh}">@{gh}</a>)</td>'
                f'<td><code>{_e(m["sha256"])}</code></td>'
                f'<td><a href="{_e(m["download_url"])}">Image</a><br><a href="{_e(m["source_url"])}">Source</a></td></tr>')
        parts.append(f'<section id="{slug}">\n<h2>{_e(BOARD_NAMES[slug])}</h2>\n<p>Board status: {_e(BOARD_STATUS[slug])}.</p>\n<table>\n<thead><tr><th>Image</th><th>Tier</th><th>Version</th><th>Author</th><th>SHA-256</th><th>Download</th></tr></thead>\n<tbody>\n'
                     + "\n".join(rows) + '\n</tbody>\n</table>\n</section>\n')
    return "".join(parts)


_manifests = load_manifests(REPO_DIR)
images = images_body(_manifests)
for _slug in {m["board"] for m in _manifests}:
    _marker = BOARD_MARKERS.get(_slug)
    if not _marker:
        continue
    _lines = get_started.split("\n")
    for _i, _l in enumerate(_lines):
        if _marker in _l and "Coming soon" in _l:
            _lines[_i] = _l.replace("Coming soon", f'<a href="images.html#{_slug}">Download</a>', 1)
    get_started = "\n".join(_lines)


pages = {
 "index.html": ("NexusAI OS", "AI Operating System for Medical Devices and Edge AI. Open source.", index2),
 "features.html": ("Features - NexusAI OS", "Everything NexusAI OS does, with a maturity label on each feature.", features),
 "kernel.html": ("Kernel - NexusAI OS", "How the NexusAI OS kernel works and why it runs directly on the hardware.", kernel),
 "get-started.html": ("Get started - NexusAI OS", "Build, image and boot NexusAI OS on a board or in QEMU.", get_started),
 "medical.html": ("Medical protocols - NexusAI OS", "Security model, medical protocol listeners and their limits, compliance documentation.", medical),
 "roadmap.html": ("Roadmap - NexusAI OS", "What is still open, and how to request a feature.", roadmap),
 "images.html": ("Images - NexusAI OS", "NexusAI OS board images: official and community.", images),
 "status.html": ("Release status - NexusAI OS", "What is verified and what remains before production deployments.", status),
 "contribute.html": ("Community - NexusAI OS", "How to contribute to NexusAI OS.", contribute),
 "legal.html": ("Terms and notices - NexusAI OS", "License, warranty, regulatory status, third-party terms and how to report a vulnerability.", legal),
}
for f, (t, d, b) in pages.items():
    (OUT / f).write_text(tree_links(page(f, t, d, b)), encoding="utf-8")
print("wrote", len(pages))
