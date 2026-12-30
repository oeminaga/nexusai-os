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
VSX = "https://marketplace.visualstudio.com/items?itemName=nexusai.nexusai-os-dev"


def tree_links(html):
    """Repo links to folders use GitHub's /tree/ form; /blob/ is for files."""
    import re
    def fix(m):
        rel = m.group(1)
        return f'href="{RT}{rel}' if (REPO_DIR / rel.split("#")[0].rstrip("/")).is_dir() else m.group(0)
    return re.sub(r'href="' + re.escape(R) + r'([^"#?]*)', fix, html)
NAV = [("features.html", "Features"), ("kernel.html", "Kernel"), ("get-started.html", "Get started"), ("drivers.html", "Drivers"), ("images.html", "Images"), ("vendors.html", "Vendors"), ("medical.html", "Medical protocols"), ("roadmap.html", "Roadmap"), ("status.html", "Status"), ("contribute.html", "Community")]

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
<li><a href="vendors.html">Vendor images</a></li>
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
<p class="fine">Copyright (C) AI VOBIS LLC and Okyaz Eminaga. NexusAI OS is free software under GPL-2.0-only, provided without warranty. It is not certified as a medical device; integrators are responsible for the safety and regulatory status of products built on it. <a href="legal.html">Terms and notices</a>.</p>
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
<p class="lead">Connect your app to hospital systems and medical devices. NexusAI OS handles FHIR, HL7 v2, DICOM and ISO/IEEE 11073; your Python app works with the patients, orders, images and measurements.</p>

<section id="listener-apps">
<h2>What your app can do</h2>
<table>
<thead><tr><th>Your app can</th><th>In Python</th><th>Protocol</th></tr></thead>
<tbody>
<tr><td>Look up patients, stays, results and orders on a hospital&rsquo;s server</td><td><code>fhir.remote_search()</code><br><code>hl7.remote_patients()</code></td><td>FHIR R4, HL7 v2</td></tr>
<tr><td>React when a patient record on the device changes</td><td><code>fhir.open()</code><br><code>fhir.kept()</code></td><td>FHIR R4</td></tr>
<tr><td>Receive admissions, orders and results</td><td><code>mllp.open()</code><br><code>hl7.parse()</code></td><td>HL7 v2</td></tr>
<tr><td>Open the images and reports a scanner sends</td><td><code>dicom.open()</code><br><code>dicom.find()</code></td><td>DICOM</td></tr>
<tr><td>Read blood pressure, glucose and other measurements</td><td><code>ieee11073.open()</code><br><code>ieee11073.measurements()</code></td><td>ISO/IEEE 11073</td></tr>
</tbody>
</table>
<p>This app prints each new or updated result as it arrives:</p>
<pre><code>import fhir

with fhir.open() as ch:
    while True:
        for c in ch.recv():
            if c['event'] != 'removed' and c['resourceType'] == 'Observation':
                r = fhir.kept('Observation', c['id'])
                if r:
                    print(r.get('valueQuantity'))</code></pre>
<p>The operating system keeps the connection, the encryption and the replies. One app at a time can use each channel, once an administrator has switched it on.</p>
<ul>
<li><strong>HL7 senders wait for your app.</strong> The device acknowledges a message when your app takes it. After 5 seconds the sender gets AE &ldquo;Receiver busy&rdquo;; a message over 4 MiB gets AR &ldquo;Message too large&rdquo;.</li>
<li><strong>Choose one way to read HL7.</strong> While an app holds <code>mllp.open()</code>, the device keeps no HL7 records itself, so <code>fhir.open()</code> has nothing to report about them.</li>
<li><strong>Your app decides what to show and when to alert.</strong> The built-in processing will never raise an alarm or put received values on the built-in monitor screens.</li>
</ul>
<p>Start with the <a href="{R}docs/development/medical-listeners.md">medical listeners guide</a>, or see the <a href="{R}docs/medical-protocols.md">medical protocol guide</a>.</p>
</section>

<section>
<h2>Protocol listeners and their limits</h2>
<p>Hospital systems and medical devices connect to these four listeners. You choose which ones your image contains.</p>
<table>
<thead><tr><th>Listener</th><th>Port</th><th>What it is for</th></tr></thead>
<tbody>
<tr><td><a href="#listener-fhir">FHIR R4 (HTTPS)</a></td><td>8443</td><td>Other systems read the patients, stays, orders and results on the device.</td></tr>
<tr><td><a href="#listener-hl7">HL7 v2 over MLLP</a></td><td>2575</td><td>A hospital system sends admissions, orders and results.</td></tr>
<tr><td><a href="#listener-dicom">DICOM SCP</a></td><td>11112</td><td>Imaging devices store images, reports and waveforms, and get them back.</td></tr>
<tr><td><a href="#listener-11073">ISO/IEEE 11073-20601</a></td><td>11073</td><td>Patient devices send measurements such as blood pressure and glucose.</td></tr>
</tbody>
</table>
<p>Only known clients get in: every connection uses TLS 1.3, and a client without a trusted certificate is refused.</p>
<p><strong>Tested in QEMU, not yet on a board</strong> or with another vendor&rsquo;s device. Each listener below lists what was checked. This describes what is implemented; it is not a conformance claim.</p>

<h3 id="listener-switches">What an administrator switches on</h3>
<p>Every switch is off by default and is changed by an administrator at the device console. Searching stored DICOM objects has no switch: the client&rsquo;s certificate needs the query grant.</p>
<table>
<thead><tr><th>Switch</th><th>What it changes</th></tr></thead>
<tbody>
<tr><td>App access<br><code>mllp</code>, <code>dicom</code>, <code>ieee11073</code></td><td>One Python app at a time receives what arrives on that listener.</td></tr>
<tr><td>Remote reads<br><code>fhir</code></td><td>Clients read patient data over FHIR and query the DICOM worklist. Their certificate needs the patient-data grant, and for the worklist also the query grant.</td></tr>
<tr><td>Image retrieval<br><code>dicom-get</code></td><td>Clients fetch stored DICOM objects with C-GET. Their certificate needs both grants.</td></tr>
<tr><td>Hospital sign-in<br><code>smart</code>, <code>smart-only</code></td><td>FHIR clients must also present an access token from the hospital&rsquo;s own SMART server. <code>smart</code> covers the apps named in a signed settings file; <code>smart-only</code> refuses all others.</td></tr>
<tr><td>Worklist clean-up<br><code>hide-done-exams</code></td><td>Exams reported as completed leave the worklist.</td></tr>
</tbody>
</table>

<h3 id="listener-fhir">FHIR R4</h3>
<div class="spec">
<div class="row"><div>What it does</div><div><ul>
<li>Serves <code>Patient</code>, <code>Encounter</code>, <code>Observation</code> and <code>ServiceRequest</code>, shaped to US Core 6.1.0, with the related <code>Practitioner</code>, <code>Organization</code>, <code>Location</code>, <code>Specimen</code> and <code>Provenance</code>.</li>
<li>Describes the device with a capability statement and a <code>DeviceDefinition</code>, which GraphQL can query too.</li>
<li>Checks a posted resource with <code>$validate</code>.</li>
<li>Can require an access token from the hospital&rsquo;s SMART server, checked on every request.</li>
</ul></div></div>
<div class="row"><div>Limits</div><div><ul>
<li>It is read-only: no create, update or delete.</li>
<li>The hospital&rsquo;s server signs people in and issues tokens, not the device. A token cannot be limited to one patient.</li>
<li>An incomplete record is served without the US Core profile claim.</li>
<li>Searches take a short, fixed list of parameters; any other is refused.</li>
<li>Remote clients get no notifications (FHIR Subscriptions).</li>
</ul></div></div>
<div class="row"><div>Tested so far</div><div><ul>
<li>The HL7 validator finds no errors in the patient resources against US Core 6.1.0.</li>
<li>57 required tests pass in nine groups of the Inferno US Core tests. The 4 that do not are <a href="{R}tools/fhir_check/inferno_known.json">listed with reasons</a>. Both checks use synthetic data on a development computer.</li>
<li>Access tokens and change notices ran in QEMU. Tokens from a Keycloak server were checked on a development computer, not yet with a hospital&rsquo;s server.</li>
<li>Paging, sorting and <code>_include</code> are host-tested only.</li>
<li>The capability statement declares a US Core 6.1.0 server. That is our own declaration, not a certification.</li>
</ul></div></div>
</div>

<h3 id="listener-hl7">HL7 v2 over MLLP</h3>
<div class="spec">
<div class="row"><div>What it does</div><div><ul>
<li>Processes admissions and transfers (ADT A01&ndash;A04, A06&ndash;A08, A11&ndash;A13), orders (ORM, OML, OMG, OMI) and results (ORU), and answers AA, AE or AR.</li>
<li>Keeps a bed census and the recent orders and results. A signed-in clinician can read them on the device console.</li>
<li>Keeps a repeated message only once, and answers back-to-back messages in order.</li>
<li>Hands messages of any type to your app with <code>mllp.open()</code>.</li>
</ul></div></div>
<div class="row"><div>Limits</div><div><ul>
<li>Without an app attached, any other message type is answered AA with the text &ldquo;Message type not processed&rdquo; and is not kept.</li>
<li>It holds 256 census places, 256 orders and 1024 results in memory. A full list drops its oldest entry, and a restart clears everything.</li>
<li>A message over 4 MB, or with more than 256 result values or 64 orders, is refused with AR.</li>
<li>Nothing is forwarded to other systems. They can read the kept records over FHIR or the worklist when remote reads are on.</li>
</ul></div></div>
<div class="row"><div>Tested so far</div><div><p>Every message type listed above ran in QEMU.</p></div></div>
</div>

<h3 id="listener-dicom">DICOM</h3>
<div class="spec">
<div class="row"><div>What it does</div><div><ul>
<li>Stores 81 object classes with C-STORE, as Part 10 files: images (CT, MR, ultrasound, X-ray, mammography, PET, endoscopy, whole-slide microscopy and more), structured reports, PDF and CDA documents, waveforms such as ECG, and radiotherapy objects. C-ECHO is answered too.</li>
<li>Accepts uncompressed, JPEG Baseline, lossless JPEG, RLE, JPEG-LS and JPEG 2000 objects.</li>
<li>Lets clients search with Study Root C-FIND and fetch objects with C-GET, exactly as they arrived.</li>
<li>Answers Modality Worklist queries from the HL7 orders it holds.</li>
<li>Shows next to the order whether an exam was started, completed or discontinued (MPPS).</li>
<li>Tells your app about each stored object with <code>dicom.open()</code>; the app can then open the file.</li>
</ul></div></div>
<div class="row"><div>Limits</div><div><ul>
<li>No video, presentation states or segmentations.</li>
<li>Reports, waveforms and radiotherapy objects are kept and returned; your app reads the file. JPEG-LS and JPEG 2000 images are not decoded.</li>
<li>No C-MOVE and no format conversion: an object is sent only in the format it was stored in.</li>
<li>A client with the query grant can search everything stored, not only its own objects.</li>
<li>Free space limits the size of an object, and 1/16 of the volume always stays free. The number of matches is not limited.</li>
<li>An order that names no modality or station never matches a worklist query that filters on one.</li>
<li>Exam reports never change the order, and are gone after a restart.</li>
</ul></div></div>
<div class="row"><div>Tested so far</div><div><ul>
<li>C-ECHO, C-STORE, C-FIND, C-GET, the worklist and exam reports ran in QEMU against the pynetdicom toolkit. The largest object stored was 2.1 GiB.</li>
<li>Image decoding is host-tested only.</li>
<li>It has not met a modality or a PACS yet.</li>
</ul></div></div>
</div>

<h3 id="listener-11073">ISO/IEEE 11073-20601</h3>
<div class="spec">
<div class="row"><div>What it does</div><div><ul>
<li>Acts as the manager: association, configuration, event reports and release.</li>
<li>Decodes the standard pulse oximeter, blood pressure, thermometer, scale and glucose configurations, and extended configurations a device describes itself.</li>
<li>Keeps the most recent measurements for your app and for a signed-in clinician.</li>
<li>Hands incoming messages to your app with <code>ieee11073.open()</code>.</li>
</ul></div></div>
<div class="row"><div>Limits</div><div><ul>
<li>It runs over TLS on TCP, which is not a standard 11073 transport, so a device needs a TLS bridge. There is no Bluetooth HDP and no USB PHDC data path.</li>
<li>An extended configuration is kept only for the connection that reported it, and only when every numeric object in it can be decoded.</li>
<li>It holds 32 measurements for each of 8 devices, for 24 hours. A restart clears them.</li>
</ul></div></div>
<div class="row"><div>Tested so far</div><div><p>The project&rsquo;s own compact report ran in QEMU. The standard and extended report formats are host-tested only. Not yet tried with a real device.</p></div></div>
</div>
</section>

<section>
<h2>Working with a hospital&rsquo;s servers</h2>
<h3 id="hospital-servers">Look up patient records</h3>
<p>Once an administrator approved it for the server, your signed app can search a hospital&rsquo;s FHIR R4 server for patients, encounters, observations and orders, or find a patient on an HL7 v2 server (IHE PDQ):</p>
<pre><code>import fhir, hl7
found = fhir.remote_search("ehr", "Patient", {{"family": "Smith", "birthdate": "1980-01-01"}})
who = found["entry"][0]["resource"]["id"]
page = fhir.remote_search("ehr", "Observation", {{"patient": who}})
patients, more = hl7.remote_patients("mpi", family="SMITH", birth="19800101")</code></pre>
<p>An app looks up one patient at a time, by id or by family name and full birth date, and never gets a list of patients. The administrator sets how many different patients it may read in one hour.</p>
<p>Clinicians can ask in free text at the device: &ldquo;What is the last potassium of the patient Miller?&rdquo; The device finds the records and, where possible, answers in one sentence.</p>
<ul>
<li><strong>Checked answers:</strong> a sentence from the model appears only if it passes the device&rsquo;s checks against the records. Otherwise the device writes one itself where it can, marked <code>device:</code>.</li>
<li><strong>Reference ranges:</strong> the laboratory&rsquo;s own, or a general adult range with its source. A clinician has not reviewed the general ranges yet.</li>
<li><strong>Private:</strong> only a model on the device is used, it looks up only the people you name, and questions and answers are not stored.</li>
<li><strong>Controlled access:</strong> an administrator adds each server and turns free-text requests on. A clinician then signs in and opens a session of up to an hour with <code>medical remote session start 15</code>.</li>
</ul>
<p>Looking up is read-only and off by default. An answer that contains another patient is refused whole, and every request leaves an audit row without names or values. The connection uses TLS 1.3 and the SMART Backend Services sign-in for FHIR, or mutual TLS for HL7 v2. It offers the post-quantum key exchange first and accepts classical certificates and key exchange, because most hospital servers have nothing else. Servers that offer only TLS 1.2, or accept only client certificates they issued themselves, do not work yet.</p>
<p>Tested on the host and in QEMU against test servers from the repository, not yet against a hospital system or on a board. <a href="{R}docs/development/medical-remote.md">How to set up a server</a></p>
<h3 id="app-access">Ask and send from your app</h3>
<p>Your Python app can put a question about a patient to the hospital&rsquo;s records, and send a device&rsquo;s readings back to the patient&rsquo;s record:</p>
<pre><code>import records, results
r = records.ask("Last potassium of Miller, patient=p1, born 1980-01-31?", server="ehr")
show(r.answer, r.records, r.notes)      # show() is your app&rsquo;s own window

d = results.offered("ehr-main")[0]      # the first connected device; the list can be empty
out = results.send("ehr-main", patient="p1", family="Miller", birth="1980-01-31",
                   device=d.device, readings=[x.n for x in d.readings])
# out.outcome: "accepted", "refused", "not-sent" or
# "unknown" (may have arrived: do not send again)</code></pre>
<ul>
<li><strong>You sign the app, the hospital allows it.</strong> An administrator approves each app for one server: <code>medical app allow ward-round ask server=ehr --by &hellip;</code>. Whoever can use the app can then ask, without a sign-in. Raw records (<code>fhir.remote_search()</code>, <code>hl7.remote_patients()</code>) are a separate approval, <code>search</code>. A changed app needs a new approval, and one command takes it back.</li>
<li><strong>A clinician confirms each send</strong> on the device&rsquo;s own panel, with patient and values in view. Your app gets the outcome, never the password.</li>
<li><strong>Sending on its own</strong> is a separate approval, <code>send-unattended</code>. The message then marks the values as not checked by a person, and your app answers for who wears the sensor.</li>
<li><strong>The agent can ask and send too</strong> once it is approved, for requests typed at the device: &ldquo;Send the readings of patient p1, Miller, born 1980-01-31, from Oximeter-4 to ehr-main&rdquo;.</li>
</ul>
<p>Experimental. Asking needs an image built with <code>MEDICAL_REMOTE=1</code>; sending is not in any board image yet. Tested in QEMU with test servers, made-up patients and scripted model replies, not on a board or with a real EHR. <a href="{R}docs/development/app-medical-access.md">Guide: sign, approve and run</a> &middot; <a href="{R}examples/nxtools/ward-round/main.py">Example app</a></p>
<h3 id="try-hospital">Try the look-ups on a board</h3>
<p>You need an Orange Pi 5B or 5 Plus, a microSD card, a USB serial adapter and a Mac or Linux computer on the same network. The computer plays the hospital, with made-up patients. Allow about an hour, plus the time to build the image.</p>
<ol class="steps">
<li>Write a lab card. <code>MEDICAL_REMOTE=1</code> adds the look-ups, which the ready-made images do not have.
<pre><code># use BOARD=orangepi-5b for the 5B
make flash BOARD=orangepi-5-plus DEV=1 MEDICAL_REMOTE=1 LAB_NO_MFA=1</code></pre></li>
<li>Start the hospital on the computer. It prints the lines to type on the board.
<pre><code>make lab-hospital</code></pre></li>
<li>Follow the <a href="{R}docs/evidence/board/2026-12-24-medical-remote-agent-g1.md">test sheet</a>: 28 steps, each with the answer to expect.</li>
<li>Tell us how it went, <a href="{GH}/issues/new?template=hardware-bringup.md">as a board report</a>.</li>
</ol>
<p><code>LAB_NO_MFA=1</code> lets any six digits pass as the sign-in code. Use that card for made-up data only, never with a real hospital server.</p>
<p><strong>Test the SSH protection too:</strong> with two more build settings, one card also checks that the device blocks a computer that guesses logins and still lets others in. You need a second computer and about 20 more minutes. <a href="{R}docs/evidence/board/2026-12-27-lab-card.md">One lab card for both tests</a></p>
<h3 id="send-results">Send results to an EHR</h3>
<p>A clinician can send readings from an IEEE 11073 device to the hospital&rsquo;s EHR with <code>medical send</code>. This is experimental: off by default, not in the ready-made images, and {MED_SEND_TESTED}.</p>
<ul>
<li><strong>The clinician releases the set.</strong> They pick the patient, the device and the readings, check them together and type <code>yes</code>. Nothing is retried automatically. Apps and the agent need <a href="#app-access">an approval of their own</a>.</li>
<li><strong>The patient is confirmed first</strong> by {MED_SEND_PATIENT}. Only readings received in the last 15 minutes are offered.</li>
<li><strong>The console says what happened:</strong> accepted, refused or not known. An unconfirmed send is brought up again until a restart clears it; after that, check the EHR.</li>
<li><strong>Test mode comes first.</strong> Production mode stays closed until a clinical reviewer has signed the table of measurement codes; an HL7 destination also needs the hospital&rsquo;s patient query.</li>
</ul>
<p>{MED_SEND_WIRE} Sending has its own settings and keys, so permission to read from a server does not permit writing to it. The connection follows the same rules as the look-ups above.</p>
<p>Not yet tried with a real EHR, a real 11073 device or on a board. <a href="{R}docs/development/medical-send.md">Guide to sending results</a></p>
</section>

<section id="listener-examples">
<h2>See the listeners run</h2>
<p>Watch real exchanges with each listener: what was sent, what the device answered and what its console printed. The recordings were made in QEMU with made-up patients, not on a board or with another vendor&rsquo;s system. They use a lab build that does not check the sign-in code; a normal build does. Lines starting with <code>#</code> are notes added by the recording script.</p>
<div class="videos">
<figure><video controls preload="metadata" poster="media/nexusai-fhir-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-fhir-qemu.mp4" type="video/mp4"></video><figcaption>FHIR R4: the capability statement, the device&rsquo;s own DeviceDefinition, <code>$validate</code> accepting that resource and reporting the errors in a broken copy, and a client without a certificate answered 401.</figcaption></figure>
<figure><video controls preload="metadata" poster="media/nexusai-hl7-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-hl7-qemu.mp4" type="video/mp4"></video><figcaption>HL7 v2 over MLLP: an admission, an order and a result are acknowledged AA; the repeated result is acknowledged but kept once; a result without its OBR segment is answered AE. The console views then show the census, the order and the two results after a sign-in.</figcaption></figure>
<figure><video controls preload="metadata" poster="media/nexusai-dicom-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-dicom-qemu.mp4" type="video/mp4"></video><figcaption>DICOM: C-ECHO, two Secondary Capture images stored with C-STORE, a data set whose UIDs do not match its command refused with 0xA900, and C-FIND at study and image level. The stored Part 10 files are listed on the device.</figcaption></figure>
<figure><video controls preload="metadata" poster="media/nexusai-ieee11073-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-ieee11073-qemu.mp4" type="video/mp4"></video><figcaption>ISO/IEEE 11073-20601: association, a confirmed blood-pressure report and its confirmation, release, an agent with an unknown configuration, and the two measurements the manager kept, read on the console after a sign-in.</figcaption></figure>
<figure><video controls preload="metadata" poster="media/nexusai-medpy-qemu-poster.jpg" width="1280" height="720"><source src="media/nexusai-medpy-qemu.mp4" type="video/mp4"></video><figcaption>Python on the device: <code>fhir.validate</code>, <code>hl7.parse</code>, <code>dicom.find</code> and <code>ieee11073.decode_report</code> call the same code as the listeners. Reading the stored DICOM objects and the kept census, results and measurements is refused until an administrator switches script access on.</figcaption></figure>
</div>
<h3>Run the same exchanges</h3>
<p>Each command creates test certificates, builds the kernel, boots it in QEMU and talks to it from your computer:</p>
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
<p>The recording script is <a href="{R}tools/site/record_medical_listeners.py">tools/site/record_medical_listeners.py</a>; the test clients are in <a href="{R}tools/medical_test_env/README.md">tools/medical_test_env</a>.</p>
</section>

<section>
<h2>Security</h2>
<ul>
<li><strong>Connections:</strong> TLS 1.3 only, with hybrid post-quantum key agreement (<code>X25519MLKEM768</code>) and ML-DSA-65 identities by default. Classical identities need a migration build, apart from the hospital servers an administrator enters. The TLS stack is our own and has <strong>not</strong> been externally audited.</li>
<li><strong>SSH:</strong> the <code>mlkem768x25519-sha256</code> hybrid and ML-DSA-65 host and user authentication by default; classical compatibility is migration-only.</li>
<li><strong>Storage:</strong> files are encrypted at rest. This protects confidentiality only: data extents carry no integrity tag, and the default key changes at every boot.</li>
<li><strong>Updates:</strong> signed A/B updates with rollback protection.</li>
<li><strong>Outgoing connections:</strong> the device trusts a server by a pinned certificate, or by a chain up to a trust anchor the operator sets per host. There is no built-in CA list and no CRL or OCSP lookup; the operator can revoke a certificate by its fingerprint. Tested on the host and in QEMU, not on a board.</li>
<li><strong>Audit log:</strong> hash-chained, with a verifier on the device.</li>
</ul>
<p><a href="{R}SECURITY.md">SECURITY.md</a> · <a href="{R}docs/security/THREAT_MODEL_REFRESH.md">Threat model</a></p>
</section>

<section>
<h2>Compliance program</h2>
<p>The repository carries a Unified Control Framework mapped to SOC 2, ISO 27001, ISO 27701, ISO 13485, IEC 62304, ISO 14971, IEC 81001-5-1, HIPAA and FDA premarket guidance. This is documentation, traceability and process, built to support a manufacturer's certification work. The regulatory status of a product built on NexusAI OS belongs to its manufacturer.</p>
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
<h2>What works today</h2>
<ul>
<li><strong>Two boards boot on real hardware:</strong> the Orange Pi 5B, and the Orange Pi 5 Plus from an SD card. On the 5B, a language model answers at about 19 tokens per second using the board's own chip.</li>
<li><strong>On the Orange Pi 5 Plus:</strong> language models, among them Qwen3-4B at about 7 tokens per second, Wi-Fi, real-time streaming of the HDMI input, and AI screening of the live frames.</li>
<li><strong>Verified on a host or in QEMU:</strong> the network stack, TLS 1.3 and SSH with post-quantum key exchange, the encrypted filesystem, signed updates with rollback guard and replay protection, the four medical listeners over mutual TLS, the GUI and the Python environment.</li>
<li><strong>Tests run in public:</strong> host tests, QEMU scenarios, a feature-build matrix, dependency and secret scanning on every commit, fuzzing nightly, and SBOM generation.</li>
</ul>
</section>

<section>
<h2>What remains before production deployments</h2>
<ul>
<li><strong>No external audit</strong> of the project's own TLS and cryptography. The threat model treats this as blocking.</li>
<li><strong>Board evidence:</strong> watchdog reset, fault response, trusted time, soak and recovery are verified in QEMU only. Most features added recently have not yet run on a board.</li>
<li><strong>Updates not rehearsed on a board:</strong> no update has been staged, confirmed or rolled back on real hardware. The download itself is plain HTTP (the signed artifact is verified, the transport is not), and the first stage does not yet fall back when a slot fails to load.</li>
<li><strong>Provisioning:</strong> the checked-in configuration is for development. A per-device tool generates the certificate, SSH host key and storage seed; production still needs a manufacturing CA and a root secret kept off the boot medium.</li>
<li><strong>Hardware trust per board:</strong> secure boot, key storage and rollback protection. NPU memory isolation runs on the Orange Pi 5B; its deliberate-fault test is still to come.</li>
<li><strong>Storage:</strong> file encryption protects confidentiality only (file data carries no integrity tag), and the default key is new at every boot.</li>
<li><strong>Outbound TLS:</strong> server certificates are validated only for hosts the operator configured; there is no built-in CA list and no CRL or OCSP lookup. Not yet tested on a board.</li>
<li><strong>Medical protocols:</strong> a deliberately narrow surface, apart from FHIR checks with the HL7 validator and parts of Inferno, not validated against external interoperability suites or real peer devices.</li>
<li><strong>Networking:</strong> IPv4 only; cellular has no data path yet, and Bluetooth pairing and enterprise Wi-Fi have not run on a board.</li>
<li><strong>Release process:</strong> <a href="images.html">ready-to-write images</a> with checksums and signatures are published as a pre-release (v0.1.2). A production release, with its dependency review and SBOM, is still to come.</li>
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
<p>NexusAI OS is a general-purpose operating system. It has not been certified against any medical-device or privacy standard. The compliance documents in the repository describe the controls the project is building toward; they are not a certification. <a href="{R}docs/PRODUCTION_READINESS.md">PRODUCTION_READINESS.md</a> lists the open release blockers, and <a href="status.html">Release status</a> shows what is verified on which board.</p>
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
<p class="lead">Build an image, write it to an SD card with a graphical imager or the command line, and boot a board. The Orange Pi 5B and the Orange Pi 5 Plus run on hardware today; the <a href="#orangepi-5-plus">5 Plus steps</a> are below.</p>
{FIG_FLOW}

<section id="dev-tools">
<h2>Optional: set up your editor and AI assistants</h2>
<h3 id="vscode">The VS Code extension</h3>
<p>The extension is on the <a href="{VSX}">Visual Studio Marketplace</a>. Search for <strong>NexusAI OS</strong> in the Extensions view, or type:</p>
<pre><code>code --install-extension nexusai.nexusai-os-dev</code></pre>
<p>It builds and runs the OS, creates apps and drivers, and sends them to a device. It uses the tools in the repository, so clone that first and open its root folder in VS Code.</p>
<h3>The extension and your AI assistants together</h3>
<p>The development installer sets up the same extension and shared NexusAI skills for Claude Code, Codex, Kimi Code and Google Antigravity. Run it from the repository root. Its built-in preflight reports missing requirements before changing files. Make is optional for installation, although OS builds still use the repository's documented toolchain.</p>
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
<li><strong>Antigravity app and CLI:</strong> <code>/nexusai-os-dev &lt;request&gt;</code>. In the Antigravity IDE, describe the task and the agent picks the skill. <a href="index.html#antigravity">Antigravity steps</a>.</li>
</ul>
</section>

{NEW_APP}

{BLUETOOTH}

{RATTLE}

<section id="images">
<h2>1. Pick your board</h2>
<p>One command builds the image for your board and writes it to an SD card: <code>make flash</code>. Step 2 explains its options. Ready-to-write images for the Orange Pi 5B and the Orange Pi 5 Plus are on the <a href="images.html">Images page</a>, with a SHA-256 checksum and a signature for every file. Each board has a small image without AI models and a large one with them. In both, models run on the CPU; <code>make flash</code> builds your own.</p>
<table>
<thead><tr><th>Board</th><th>Status</th><th>Build and write the card</th><th>Ready-made image</th></tr></thead>
<tbody>
<tr><td>Orange Pi 5B (RK3588S)</td><td>Boots on silicon</td><td><code>make flash BOARD=orangepi-5b DEV=1</code><br>Kernel only, no models: add <code>MODELS=0</code></td><td>Coming soon</td></tr>
<tr><td>Orange Pi 5 Plus (RK3588)</td><td>Boots on silicon from the SD card</td><td><code>make flash BOARD=orangepi-5-plus DEV=1</code><br>Kernel only, no models: add <code>MODELS=0</code></td><td>Coming soon</td></tr>
<tr><td>Orange Pi 5 Ultra</td><td>Board profile; not verified on silicon</td><td><code>make flash BOARD=orangepi-5-ultra DEV=1</code></td><td>Coming soon</td></tr>
<tr><td>Orange Pi AI Station</td><td>Board profile; not verified on silicon</td><td><code>make flash BOARD=orangepi-ai-station DEV=1</code></td><td>Coming soon</td></tr>
<tr><td>Raspberry Pi</td><td>Pending</td><td><code>make flash BOARD=raspberry-pi DEV=1</code> (needs Raspberry Pi boot files)</td><td>Coming soon</td></tr>
<tr><td>Arduino Ventuno Q</td><td>Pending</td><td><code>make flash BOARD=arduino-ventuno-q DEV=1</code></td><td>Coming soon</td></tr>
<tr><td>TI AM62x</td><td>Pending</td><td><code>make flash BOARD=ti-am62x DEV=1</code></td><td>Coming soon</td></tr>
<tr><td>QEMU <code>virt</code> (no hardware)</td><td>Reference platform</td><td>No card needed: <code>make run-8s</code></td><td>Not needed</td></tr>
</tbody>
</table>
<p>To build an image without writing it, use <code>make image-&lt;board&gt;</code> (for the Orange Pi 5B: <code>make image-orangepi-5b-full</code> or <code>make image-orangepi-5b-nomodels</code>; for the Orange Pi 5 Plus: <code>make image-orangepi-5-plus-full</code> or <code>make image-orangepi-5-plus-fit</code>).</p>
<p>The Orange Pi 5B boots through the skeleton bootloader and TF-A BL31; its image needs no U-Boot. The Orange Pi 5 Plus card is loaded by the loader already in the board&rsquo;s SPI flash, so the system on its eMMC stays in place. Per-board details and flashing options are in <a href="{R}docs/deployment/FLASHING.md">the flashing runbook</a>. Maturity tags come from the <a href="{R}docs/REFERENCE.md">reference</a>.</p>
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
make flash BOARD=orangepi-5-plus DEV=1        # Orange Pi 5 Plus: dual-boot card, same models
make flash                                    # asks for the board and the card</code></pre>
<ul>
<li><strong>The card.</strong> With one SD card inserted it is selected for you and shown in the final prompt. With none or several, the disks are listed and you choose. <code>DEVICE=/dev/disk4</code> names it yourself.</li>
<li><strong>Bench or production.</strong> <code>DEV=1</code> writes a bench image with no per-device identity. Without it, the other boards expect <code>SERIAL=</code>, <code>HOSTNAME_ARG=</code>, <code>CA_CERT=</code> and <code>CA_KEY=</code> and inject a device identity after the write. The Orange Pi 5B and 5 Plus images have no boot partition to inject into, so they are always flashed with <code>DEV=1</code>.</li>
<li><strong>A key of its own for each card.</strong> By default the image carries your build's file-system key, so every card you write from it shares that key. <code>DEVICE_SEED=1</code> puts no key in the image: each card makes its own at first boot and keeps it on the card. <code>make flash-config DEVICE_SEED=1</code> makes it the default. On the device, <code>fs key</code> shows which key the card uses, and <code>fs key reset CONFIRM</code> (local console only) gives the card a new key at the next reboot, which erases everything stored on it.</li>
<li><strong>Save your choices.</strong> <code>make flash-config BOARD=orangepi-5b DEV=1</code> stores them, and afterwards plain <code>make flash</code> is enough.</li>
<li><strong>The built image is deleted</strong> after a successful write, because the card has it and a full image is about 13 GiB or more. <code>KEEP_IMAGE=1</code> keeps it.</li>
<li><strong>First full build.</strong> It needs the model packs on your machine, and it prepares the prompt seed when that is missing or out of date, which takes about 25 minutes.</li>
<li><strong>Data on the card.</strong> Recordings, users and the audit log on a card that already ran NexusAI OS are kept. <code>WIPE_FS_VOLUME=1</code> erases them and asks for a typed confirmation.</li>
</ul>
<h3>Command line: write an image you already have</h3>
<pre><code>make flash-list    # find your card; never pick a SYSTEM disk
make flash-image IMAGE=&lt;path to the image&gt; DEVICE=/dev/disk4 FLASH_CONFIRM=1</code></pre>
<div class="note"><strong>Writing a disk erases it.</strong> The flasher refuses internal and system disks, devices over 1 TiB and devices under 64 MiB, then verifies the write with a SHA-256 readback and records an audit entry. Always check <code>make flash-list</code> before you confirm.</div>
<p>Full runbook, per-device identity injection and checksum options: <a href="{R}docs/deployment/FLASHING.md">FLASHING.md</a>.</p>
</section>

<section id="orangepi-5-plus">
<h2>Write a card for the Orange Pi 5 Plus</h2>
<p>The Orange Pi 5 Plus starts NexusAI OS from a microSD card and keeps what it already has. The loader in the board&rsquo;s SPI flash looks at the card first: with the card in, it starts NexusAI OS; with the card out, the board starts the system on its eMMC as before. Writing the card changes nothing on the board itself.</p>
<h3>What you need</h3>
<ul>
<li>An Orange Pi 5 Plus with Orange Pi&rsquo;s own loader in its SPI flash.</li>
<li>A microSD card of 32 GB or more for the full image, and a card reader.</li>
<li>A PC or Mac with the repository cloned and its toolchain installed (<code>make deps-macos</code> checks a Mac).</li>
<li>A 3.3 V USB serial adapter for the console, and, if you want a screen, an HDMI monitor.</li>
</ul>
<h3>Steps</h3>
<ol class="steps">
<li>Put the card in the reader. Leave other removable disks unplugged, so the card is the only candidate.</li>
<li>Run the flash command from the repository root:
<pre><code>make flash BOARD=orangepi-5-plus DEV=1            # kernel and models
make flash BOARD=orangepi-5-plus DEV=1 MODELS=0   # kernel only: small and quick to build</code></pre>
It builds the image, finds the card, shows the disk it chose and waits for your yes. Then it writes, reads the card back to verify it and ejects it. <code>DEVICE=/dev/disk4</code> names the card yourself; check it with <code>make flash-list</code> first.</li>
<li>Power the board off, insert the card and connect the serial adapter to the debug UART (UART2, <strong>1500000</strong> baud): <code>screen /dev/cu.usbserial-0001 1500000</code>.</li>
<li>Power on. The vendor loader prints <code>Trying to boot from MMC1</code>, then the NexusAI OS banner and the console prompt appear on the serial port.</li>
<li>To return to the system on the eMMC, power off and take the card out.</li>
</ol>
<h3>What the full card holds</h3>
<p>The same models at the same places as the Orange Pi 5B card: the Qwen2.5 1.5B console model, the 0.5B planner, the code model, the OLMoE packs, Whisper and the voice. The first full build needs the model packs on your machine and prepares the prompt seed, which takes about 25 minutes when it is missing or out of date. If you have built the Qwen3-4B pack (<code>make download-qwen3-4b pack-qwen3-4b</code>), the card carries it as model slot 5; pick it on the board with <code>llm unload</code>, <code>llm model select 5</code> and <code>llm open selected</code>. BitNet 2B (<code>make download-bitnet-2b pack-bitnet-2b</code>) is slot 6 in the same way. Adding either pack moves the card&rsquo;s data volume, so files already on the card are not kept.</p>
<h3 id="orangepi-5-plus-wifi">Connect to Wi-Fi</h3>
<p>The board&rsquo;s own Wi-Fi card joins a network with a password, with WPA3 where the access point offers it. On the console:</p>
<pre><code>wifi scan
wifi connect &lt;network name&gt; &lt;password&gt;
wifi status</code></pre>
<p><code>wifi status</code> shows <code>state=connected</code> when the link is up, and <code>net status</code> shows the address the network gave the board. The board saves the network once it has joined it and joins it again after every restart; <code>wifi forget</code> removes it. The join after a restart has not been checked on a board yet. To have a new card join at its first boot, give the network to the flash command; the first line of the file is the password:</p>
<pre><code>make flash BOARD=orangepi-5-plus WIFI_SSID=&lt;network name&gt; WIFI_PASSWORD_FILE=~/wifi-password.txt</code></pre>
<p>The password is stored in the image on the card, so treat that card like the password itself. Joining a network and transferring data over it have run on the board. The <a href="https://github.com/oeminaga/nexusai-os/blob/main/docs/development/wifi-5-plus.md">Wi-Fi guide</a> has every command and what to check when a join does not work.</p>
<h3>Choices you can bake into the card</h3>
<table>
<thead><tr><th>Add to <code>make flash</code></th><th>What it does</th></tr></thead>
<tbody>
<tr><td><code>HDMI_MODE=auto|max|preferred|&lt;W&gt;x&lt;H&gt;[@&lt;Hz&gt;]</code></td><td>The HDMI output mode at boot. The default, <code>auto</code>, is 3840x2160 when the monitor and the link offer it, else the monitor&rsquo;s preferred mode.</td></tr>
<tr><td><code>CAMERA_FOLLOW=0</code></td><td>The screen keeps its own mode and does not follow the HDMI input&rsquo;s.</td></tr>
<tr><td><code>NET_STATIC=192.168.50.2/24</code></td><td>A fixed network address, up at boot.</td></tr>
<tr><td><code>STARTUP_APP=&lt;name&gt;</code></td><td>One app that runs by itself after boot. With <code>STARTUP_KEEP=1</code> it starts again whenever it ends.</td></tr>
<tr><td><code>DEVICE_ID=&lt;id&gt;</code></td><td>The name of this device for <a href="{R}docs/development/mdm.md">device management</a>.</td></tr>
<tr><td><code>BT=1</code></td><td>Bluetooth switched on at boot (<code>BT=0</code> leaves the Bluetooth transport out of the build).</td></tr>
<tr><td><code>QWEN3_PRIMARY=1</code></td><td>Qwen3-4B as the console model, when its pack is on the card.</td></tr>
<tr><td><code>KEEP_IMAGE=1</code></td><td>Keeps the built image on your machine after the write.</td></tr>
<tr><td><code>WIPE_FS_VOLUME=1</code></td><td>Erases the data volume of a card that already ran NexusAI OS. It asks for a typed confirmation.</td></tr>
</tbody>
</table>
<h3>First commands on the board</h3>
<pre><code>hdmi status            # the screen mode in use
camera hdmi            # open the HDMI input as a camera
camera stream          # show the input on the HDMI output
detect status          # whether a vision model is screening the frames
llm status             # the loaded models
net status             # both Ethernet ports</code></pre>
<p>This card is a development image: <code>DEV=1</code> only, with no verified boot and no A/B update slots on this boot path. What has run on the 5 Plus and what has not is on the <a href="features.html#boards">Features</a> page; the build details are in <a href="{R}docs/deployment/FLASHING.md">the flashing runbook</a>.</p>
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
# The text that identifies a board's row in the Get started table.
BOARD_MARKERS = {b: f"make flash BOARD={b} DEV=1" for b in (
    "orangepi-5b", "orangepi-5-plus", "orangepi-ai-station", "orangepi-5-ultra",
    "raspberry-pi", "arduino-ventuno-q", "ti-am62x")}
BOARD_STATUS = {"orangepi-5b": "Boots on silicon", "orangepi-5-plus": "Boots on silicon from the SD card",
                "orangepi-ai-station": "Board profile; not verified on silicon",
                "orangepi-5-ultra": "Board profile; not verified on silicon", "raspberry-pi": "Pending",
                "arduino-ventuno-q": "Pending", "ti-am62x": "Pending"}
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


def _image_links(m):
    """One link, or one per part for an image split at GitHub's file limit."""
    if m.get("parts"):
        return "<br>".join(f'<a href="{_e(u)}">Part {i}</a>' for i, u in enumerate(m["parts"], 1))
    return f'<a href="{_e(m["download_url"])}">Image</a>'


def images_body(manifests):
    intro = (
        '<h1>Images</h1>\n<p class="lead">Ready-to-write NexusAI OS images, by board. Official images are built by the project '
        'from a release tag. Community images are submitted by users and developers, and every entry names its author and links its source.</p>\n'
        '<p class="note"><strong>Community images are the responsibility of their authors.</strong> '
        'Check the tier of an image before you use it.</p>\n'
        '<section id="download">\n<h2>Download with one command</h2>\n<p>The script needs Python 3 and nothing else. It fetches all parts into one file, continues after an interruption and checks the result:</p>\n'
        '<pre><code>curl -O https://oeminaga.github.io/nexusai-os/get_image.py\npython3 get_image.py orangepi-5b --models        # or orangepi-5-plus; leave out --models for the small image</code></pre>\n'
        '<p>On Windows, type <code>py</code> in place of <code>python3</code>. You can <a href="get_image.py">read the script</a> first.</p>\n</section>\n'
        '<section>\n<h2>Check what you download</h2>\n<pre><code>shasum -a 256 &lt;file&gt;</code></pre>\n'
        '<p>Compare the result with the SHA-256 shown for the image.</p>\n</section>\n'
        '<section>\n<h2>Write the card</h2>\n<p>balenaEtcher and Raspberry Pi Imager take the <code>.img.xz</code> file as it is. On the command line:</p>\n'
        '<pre><code>xz -dc &lt;file&gt;.img.xz | sudo dd of=/dev/&lt;card&gt; bs=4M conv=fsync</code></pre>\n'
        '<p>By hand: GitHub limits a file to 2 GiB, so an image with the AI models comes in parts. Download every part into one folder and join them first:</p>\n'
        '<pre><code>cat &lt;file&gt;.img.xz.part-* &gt; &lt;file&gt;.img.xz        # macOS, Linux\ncopy /b &lt;file&gt;.img.xz.part-* &lt;file&gt;.img.xz       # Windows Command Prompt</code></pre>\n'
        '<p>The SHA-256 on this page is that of the joined <code>.img.xz</code> file.</p>\n'
        '<p>The published images leave out the NPU command files, which the project does not distribute, so the AI models run on the CPU and answer more slowly than the figures on the home page.</p>\n'
        '<p>The published images carry no file-system key: each card creates its own at first boot and keeps it on the card. Writing an image again gives the card a new key, so what was stored on it can no longer be read. On the console, <code>fs key</code> shows the card\'s key status and <code>fs key reset CONFIRM</code> starts the card over with a new key at the next reboot, erasing what it stored.</p>\n</section>\n'
        '<section>\n<h2>Tiers</h2>\n<table>\n<thead><tr><th>Tier</th><th>Meaning</th></tr></thead>\n<tbody>\n'
        '<tr><td>Official</td><td>Built by the project from a release tag, by CI or by a maintainer</td></tr>\n'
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
                f'<td>{_image_links(m)}<br><a href="{_e(m["source_url"])}">Source</a></td></tr>')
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


vendors = f"""
<h1>Put your product on NexusAI OS</h1>
<p class="lead">Your name, your logo, your app, your choice of AI models. One file describes the image; one command builds it for the Orange Pi 5B or the Orange Pi 5 Plus.</p>

<section>
<h2>What you can make your own</h2>
<table>
<thead><tr><th>Part</th><th>What you choose</th></tr></thead>
<tbody>
<tr><td>Name and logo</td><td>What people see at boot, in the console, over SSH and in the browser</td></tr>
<tr><td>Startup app</td><td>Your own Python app, built into the image, opens by itself after boot</td></tr>
<tr><td>AI models</td><td>None for a small image, the project's models, or your own model packs</td></tr>
<tr><td>Network</td><td>Automatic or fixed address; Wi-Fi on the Orange Pi 5 Plus</td></tr>
</tbody>
</table>
</section>

<section>
<h2>One file</h2>
<pre><code>vendor: acme
version: "1.0.0"
board: orangepi-5b
brand:
  name: Acme Station
  company: Acme GmbH
  logo: logo.png
apps: apps
startup_app: acme-welcome
models: [chat, planner, speech]
network:
  address: 192.168.50.2/24</code></pre>
</section>

<section id="your-app">
<h2>Develop your own app</h2>
<p>Your app is a Python file, <code>main.py</code>, with its own window, buttons, forms and files. Write it by hand or with an AI coding assistant, try it without a board, then build it into your image.</p>
<ol>
<li><strong>Start.</strong> In VS Code, <a href="get-started.html#new-app">New App</a> creates a project from a screen template, with a brief for your coding assistant. Or edit the <a href="{R}examples/vendor-image/apps/acme-welcome/main.py">example app</a>.</li>
<li><strong>Try it.</strong> <code>make run</code> starts NexusAI OS in QEMU on your computer. After a <a href="{R}docs/development/remote-developer-tool.md">one-time SSH key setup</a>, send the app to it, or to a board, without building an image:
<pre><code>python3 tools/nxdev.py tool push my-app my-product/apps/my-app/ --run</code></pre></li>
<li><strong>Say how it recovers.</strong> A small file beside it, <a href="{R}docs/development/app-profile.md"><code>app.profile</code></a>, tells the device to start your app again after a crash or a hang, and how much of its state to keep.</li>
<li><strong>Ship it.</strong> Keep the app in your <code>apps</code> folder, name it as <code>startup_app</code> and build the image.</li>
<li><strong>Look after it in the field.</strong> <a href="{R}docs/development/mdm.md">Device management</a> sets the app, locks the console and restarts devices with signed files.</li>
</ol>
<p>Apps run in a sandbox and keep their files in their own folder. The <a href="{R}docs/development/APP_DEVELOPMENT.md">app guide</a> covers the available modules, and the <a href="{R}docs/python_api/README.md">Python reference</a> every function. Your app's source stays in your own folder; you do not have to add it to this project.</p>
</section>

<section>
<h2>Two ways to get your image</h2>
<h3>Build it yourself</h3>
<pre><code>make vendor-new VENDOR=my-product                  # start from a working example
make vendor-check VENDOR=my-product/vendor.yaml    # find mistakes before building
make vendor-image VENDOR=my-product/vendor.yaml    # build the image</code></pre>
<p>Set up the tools with <a href="get-started.html">Get started</a>, then follow the <a href="{R}docs/deployment/VENDOR_IMAGES.md">vendor image guide</a>. The <a href="{R}examples/vendor-image/vendor.yaml">example file</a> explains every setting.</p>
<h3>Ask us to build it</h3>
<p>Prefer not to run a build? <a href="https://github.com/oeminaga/nexusai-os/issues/new?title=Vendor%20image%20request">Open a request</a> with your board and what you want to change, and we will discuss it with you. Requests are public: leave out passwords, private files and anything confidential.</p>
</section>

<section>
<h2>Before you ship</h2>
<ul>
<li><strong>Try it on your board.</strong> The example has been built for the Orange Pi 5B and its settings checked in QEMU. No vendor image has been started on a board yet.</li>
<li><strong>Every card makes its own file-system key</strong> at first boot. A Wi-Fi password you put in the file is readable in the image, so keep that image private.</li>
<li><strong>Open source.</strong> NexusAI OS is GPL-2.0-only: when you pass on an image or a device, offer the matching source with it. Each build records the exact version it came from.</li>
<li><strong>Your product, your approval.</strong> You decide what you use NexusAI OS for, and you are responsible for the safety and approval of what you build on it. It is not certified as a medical device. See <a href="status.html">Release status</a>.</li>
</ul>
</section>
"""

pages = {
 "index.html": ("NexusAI OS", "AI Operating System for Medical Devices and Edge AI. Open source.", index2),
 "features.html": ("Features - NexusAI OS", "Everything NexusAI OS does, with a maturity label on each feature.", features),
 "kernel.html": ("Kernel - NexusAI OS", "How the NexusAI OS kernel works and why it runs directly on the hardware.", kernel),
 "get-started.html": ("Get started - NexusAI OS", "Build, image and boot NexusAI OS on a board or in QEMU.", get_started),
 "medical.html": ("Medical protocols - NexusAI OS", "Security model, medical protocol listeners and their limits, compliance documentation.", medical),
 "roadmap.html": ("Roadmap - NexusAI OS", "What is still open, and how to request a feature.", roadmap),
 "images.html": ("Images - NexusAI OS", "NexusAI OS board images: official and community.", images),
 "vendors.html": ("Vendor images - NexusAI OS", "Build a NexusAI OS image with your own name, logo, app, models and network settings.", vendors),
 "status.html": ("Release status - NexusAI OS", "What is verified and what remains before production deployments.", status),
 "contribute.html": ("Community - NexusAI OS", "How to contribute to NexusAI OS.", contribute),
 "legal.html": ("Terms and notices - NexusAI OS", "License, warranty, regulatory status, third-party terms and how to report a vulnerability.", legal),
}
for f, (t, d, b) in pages.items():
    (OUT / f).write_text(tree_links(page(f, t, d, b)), encoding="utf-8")
# What tools/get_image.py reads, and the script itself, served beside the page.
(OUT / "images.json").write_text(_json.dumps([
    {"board": m["board"], "tier": m["tier"], "models": bool(m.get("parts")), "version": m["base_version"],
     "created": m["created"], "size": m["size"], "sha256": m["sha256"],
     "urls": m.get("parts") or [m["download_url"]]} for m in _manifests], indent=1) + "\n", encoding="utf-8")
(OUT / "get_image.py").write_bytes((HERE.parents[1] / "tools/get_image.py").read_bytes())
print("wrote", len(pages))
