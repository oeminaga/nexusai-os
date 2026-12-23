#!/usr/bin/env python3
"""Build and verify the signed NexusAI driver library and its static page."""

from __future__ import annotations

import argparse
import hashlib
import html
import json
import pathlib
import shutil
import subprocess
import sys
import tempfile

import nxdrv


ROOT = pathlib.Path(__file__).resolve().parents[1]
SOURCE = ROOT / "drivers" / "catalog.json"
OUTPUT = ROOT / "docs" / "site" / "drivers"
PAGE = ROOT / "docs" / "site" / "drivers.html"
REPO = "https://github.com/oeminaga/nexusai-os"


def load_source(path: pathlib.Path = SOURCE) -> dict:
    document = json.loads(path.read_text(encoding="utf-8"), object_pairs_hook=nxdrv.no_duplicate_object)
    if set(document) != {"schema", "drivers"} or document["schema"] != "nexusai-driver-library/1":
        raise ValueError("unsupported driver catalog schema")
    if not isinstance(document["drivers"], list) or not document["drivers"]:
        raise ValueError("driver catalog must contain entries")
    names = [entry.get("id") for entry in document["drivers"]]
    if len(names) != len(set(names)):
        raise ValueError("driver catalog ids must be unique")
    return document


def build_sample(entry: dict, destination: pathlib.Path) -> pathlib.Path:
    example = ROOT / entry["example"]
    if not example.is_dir():
        raise ValueError(f"missing example directory: {entry['example']}")
    with tempfile.TemporaryDirectory(prefix="nxdrv-library-") as temporary:
        build = pathlib.Path(temporary)
        subprocess.run(
            [
                "make",
                "-B",
                "-C",
                str(example),
                "package",
                f"BUILD_DIR={build}",
                f"NAME={entry['id']}",
                f"SCRIPT_ID={entry['script_id']}",
                f"VERSION={entry['version']}",
            ],
            cwd=ROOT,
            check=True,
            capture_output=True,
            timeout=120,
        )
        shutil.copyfile(build / f"{entry['id']}.nxdrv", destination)
    return destination


def process_entry(entry: dict, build: bool) -> dict:
    required = {"id", "title", "summary", "status", "targets", "verification", "version"}
    if not required <= entry.keys():
        raise ValueError(f"catalog entry is missing fields: {entry.get('id')!r}")
    nxdrv.validate_name(entry["id"], "driver")
    if entry["status"] not in {"sample", "publisher-reviewed"}:
        raise ValueError(f"unsupported review status for {entry['id']}")
    OUTPUT.mkdir(parents=True, exist_ok=True)
    package_path = OUTPUT / f"{entry['id']}.nxdrv"
    review = entry.get("review")
    if review is None:
        if entry["status"] != "sample":
            raise ValueError(f"publisher-reviewed entry has no review: {entry['id']}")
        if build:
            build_sample(entry, package_path)
    else:
        if entry["status"] != "publisher-reviewed" or set(review) != {
            "package", "manifest", "certificate", "public_key"
        }:
            raise ValueError(f"invalid review paths for {entry['id']}")
        if build:
            shutil.copyfile(ROOT / review["package"], package_path)
            shutil.copyfile(ROOT / review["manifest"], OUTPUT / f"{entry['id']}.nsmf")
            shutil.copyfile(ROOT / review["certificate"], OUTPUT / f"{entry['id']}.review.json")
            shutil.copyfile(ROOT / review["public_key"], OUTPUT / f"{entry['id']}.publisher.pub.raw")
    package = package_path.read_bytes()
    desc = nxdrv.descriptor(package)
    if desc["name"] != entry["id"] or desc["script_id"] != entry["script_id"]:
        raise ValueError(f"package descriptor does not match catalog entry {entry['id']}")
    public = {
        "id": entry["id"],
        "title": entry["title"],
        "summary": entry["summary"],
        "status": entry["status"],
        "targets": entry["targets"],
        "verification": entry["verification"],
        "version": entry["version"],
        "descriptor": desc,
        "package": f"drivers/{entry['id']}.nxdrv",
        "package_sha256": hashlib.sha256(package).hexdigest(),
        "source": f"{REPO}/tree/main/{entry['example']}" if "example" in entry else None,
    }
    if review is not None:
        manifest = (OUTPUT / f"{entry['id']}.nsmf").read_bytes()
        certificate = (OUTPUT / f"{entry['id']}.review.json").read_bytes()
        public_key = (OUTPUT / f"{entry['id']}.publisher.pub.raw").read_bytes()
        payload = nxdrv.verify_certificate_bytes(public_key, certificate, package, manifest)
        if payload["version"] != entry["version"] or payload["targets"] != entry["targets"]:
            raise ValueError(f"review metadata does not match catalog entry {entry['id']}")
        public.update(
            {
                "manifest": f"drivers/{entry['id']}.nsmf",
                "certificate": f"drivers/{entry['id']}.review.json",
                "publisher_public_key": f"drivers/{entry['id']}.publisher.pub.raw",
                "review": payload,
            }
        )
    return public


def footer() -> str:
    return """<footer><div class="wrap">
<div class="fcols">
<div class="fbrand"><a class="brand" href="index.html"><img src="logo-mark.svg" alt="" width="24" height="24"> NexusAI OS</a>
<p>An open-source operating system for medical devices and edge AI.</p>
<p><a href="https://github.com/oeminaga/nexusai-os">GitHub</a></p></div>
<nav aria-label="Project"><h2>Project</h2><ul>
<li><a href="features.html">Features</a></li><li><a href="drivers.html">Driver library</a></li>
<li><a href="roadmap.html">Roadmap</a></li><li><a href="status.html">Release status</a></li>
<li><a href="https://github.com/oeminaga/nexusai-os">Source code</a></li>
</ul></nav>
<nav aria-label="Community"><h2>Community</h2><ul>
<li><a href="contribute.html">Contribute</a></li>
<li><a href="https://github.com/oeminaga/nexusai-os/discussions">Discussions</a></li>
<li><a href="https://github.com/oeminaga/nexusai-os/blob/main/SUPPORT.md">Getting help</a></li>
<li><a href="https://github.com/oeminaga/nexusai-os/blob/main/GOVERNANCE.md">Governance</a></li>
</ul></nav>
<nav aria-label="Legal"><h2>Legal</h2><ul>
<li><a href="legal.html">Terms and notices</a></li>
<li><a href="https://github.com/oeminaga/nexusai-os/blob/main/LICENSE">License (GPL-2.0-only)</a></li>
<li><a href="https://github.com/oeminaga/nexusai-os/blob/main/THIRD_PARTY.md">Third-party licenses</a></li>
<li><a href="https://github.com/oeminaga/nexusai-os/blob/main/SECURITY.md">Report a vulnerability</a></li>
</ul></nav>
</div>
<p class="fine">Copyright (C) AI VOBIS LLC and Okyaz Eminaga. NexusAI OS is free software under GPL-2.0-only, provided without warranty. It is not certified as a medical device; integrators are responsible for the safety and regulatory status of products built on it. <a href="legal.html">Terms and notices</a>.</p>
</div></footer>"""


def render_page(entries: list[dict]) -> str:
    cards = []
    for entry in entries:
        desc = entry["descriptor"]
        reviewed = entry["status"] == "publisher-reviewed"
        badge = "Publisher-signed review" if reviewed else "QEMU sample"
        tag = "t5b" if reviewed else "tq"
        scope = "Native EL1, fully privileged" if desc["native_el1"] else "Isolated EL0, scoped I2C"
        lifecycle = []
        if desc["resident"]:
            lifecycle.append("resident")
        if desc["irq"]:
            lifecycle.append("IRQ")
        detail = f"{scope}; bus {desc['bus']}, address {desc['address']}"
        if lifecycle:
            detail += "; " + ", ".join(lifecycle)
        downloads = [f'<a class="btn" href="{entry["package"]}" download>Download package</a>']
        if entry["source"]:
            source = html.escape(entry["source"], quote=True)
            downloads.append(f'<a class="btn ghost" href="{source}">Source</a>')
        if reviewed:
            downloads.append(f'<a href="{entry["manifest"]}" download>NSMF manifest</a>')
            downloads.append(f'<a href="{entry["certificate"]}" download>Review certificate</a>')
        review_text = (
            "The package, manifest and signed review record can be verified offline with the published publisher key."
            if reviewed
            else "Unsigned development sample. Sign it with the key provisioned on your destination device; no publisher approval is asserted."
        )
        cards.append(
            f"""<article class="driver">
<div class="driver-head"><div><h2>{html.escape(entry['title'])}</h2><p class="fine"><code>{html.escape(entry['id'])}</code> version {entry['version']}</p></div><span class="tag {tag}">{badge}</span></div>
<p>{html.escape(entry['summary'])}</p>
<p>{html.escape(detail)}.</p>
<p><strong>Verification:</strong> <code>{html.escape(entry['verification'])}</code><br><strong>Targets:</strong> {html.escape(', '.join(entry['targets']))}</p>
<p>{review_text}</p>
<p class="cta">{''.join(downloads)}</p>
<details><summary>SHA-256 and installation</summary>
<p><code>{entry['package_sha256']}</code></p>
<pre><code>python3 tools/nxdrv.py sign --priv &lt;your-key.pem&gt; \\
  --package {entry['id']}.nxdrv --script-id {desc['script_id']} \\
  --version {entry['version']} --out {entry['id']}.nsmf
nxdev driver push {entry['id']} {entry['id']}.nxdrv \\
  --manifest {entry['id']}.nsmf
nxdev driver pnp status</code></pre>
</details>
</article>"""
        )
    return f"""<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Driver library - NexusAI OS</title>
<meta name="description" content="Download scoped NexusAI OS drivers, verify publisher reviews, and deploy over Ethernet without rebuilding the kernel.">
<meta name="color-scheme" content="light dark">
<link rel="icon" href="logo-mark.svg" type="image/svg+xml">
<link rel="stylesheet" href="site.css?v=13d5029a76">
</head>
<body>
<a class="skip" href="#main">Skip to content</a>
<header class="top"><div class="wrap">
<a class="brand" href="index.html"><img src="logo-mark.svg" alt="" width="28" height="28"> NexusAI OS</a>
<nav aria-label="Main"><a href="features.html">Features</a><a href="kernel.html">Kernel</a><a href="get-started.html">Get started</a><a href="drivers.html" aria-current="page">Drivers</a><a href="images.html">Images</a><a href="vendors.html">Vendors</a><a href="medical.html">Medical protocols</a><a href="roadmap.html">Roadmap</a><a href="status.html">Status</a><a href="contribute.html">Community</a></nav>
</div></header>
<main class="wrap" id="main">
<h1>Driver library</h1>
<p class="lead">Download static AArch64 driver packages, inspect their scope and evidence, sign them for your device, and deploy over Ethernet without rebuilding the OS.</p>
<p class="cta"><a class="btn ghost" href="drivers/catalog.json" download>Download catalog JSON</a> <a class="btn ghost" href="{REPO}/blob/main/docs/development/loadable-drivers.md">Driver developer guide</a></p>
<div class="note status"><strong>Read the trust label before installing.</strong> A QEMU sample is not publisher reviewed. A publisher-signed review binds the exact package and test evidence to a key; it is not regulatory or production approval. Native EL1 modules are fully privileged and can corrupt or stop the kernel. Physical-board verification is pending for both examples.</div>
{''.join(cards)}
<h2>Plug and play by default</h2>
<p>For signed EL0 I²C packages, installation and boot restoration automatically probe the descriptor's exact bus and address. The main loop checks signed candidate addresses every two seconds, launches once on a connection and rearms after a disconnect; continuous presence does not relaunch the probe. Use <code>nxdev driver pnp status</code> to inspect it, or <code>driver pnp off</code> on the device for a RAM-only opt-out. No unsigned package is run or downloaded automatically.</p>
<p>PnP does not bypass bus enablement or prove device identity: the driver must check the device ID before use. Automatic hotplug currently covers signed EL0 I²C probes. Native EL1 modules start at installation; USB, PCI, storage, HDMI and NXSS sensors keep their own enumeration or confirmation flows. See the <a href="{REPO}/blob/main/docs/development/loadable-drivers.md">NXDRV/NSMF protocol and installation guide</a>.</p>
<h2>Verify before deployment</h2>
<p>Check the displayed SHA-256 with <code>shasum -a 256 &lt;package&gt;</code>. For a reviewed entry, use <code>python3 tools/nxdrv.py verify-cert</code> with its publisher public key, certificate, package and manifest. The device independently checks the NSMF signature when you run <code>driver push</code>.</p>
<p>The review format and publication procedure are in the <a href="{REPO}/blob/main/docs/development/driver-certification.md">publisher review guide</a>. Catalog entries and generated downloads are checked together by <code>make test-driver-library</code>.</p>
</main>
{footer()}
</body>
</html>
"""


def generate(build: bool) -> tuple[bytes, bytes, list[dict]]:
    source = load_source()
    entries = [process_entry(entry, build) for entry in source["drivers"]]
    public = {"schema": "nexusai-driver-catalog/1", "drivers": entries}
    catalog = json.dumps(public, indent=2, sort_keys=True).encode("utf-8") + b"\n"
    page = render_page(entries).encode("utf-8")
    if build:
        (OUTPUT / "catalog.json").write_bytes(catalog)
        PAGE.write_bytes(page)
    return catalog, page, entries


def check() -> list[str]:
    expected_catalog, expected_page, _ = generate(build=False)
    errors = []
    for path, expected in ((OUTPUT / "catalog.json", expected_catalog), (PAGE, expected_page)):
        if not path.is_file() or path.read_bytes() != expected:
            errors.append(f"out of date: {path}; run python3 tools/driver_catalog.py build")
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("build", "check"))
    args = parser.parse_args(argv)
    try:
        if args.command == "build":
            generate(build=True)
            print(f"driver library: built {PAGE.relative_to(ROOT)}")
            return 0
        errors = check()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"driver library: {error}", file=sys.stderr)
        return 1
    for error in errors:
        print(error, file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    raise SystemExit(main())
