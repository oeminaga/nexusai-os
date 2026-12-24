# Extra page bodies (features, roadmap, new index). Exec'd by gen_site.py; uses R, GH, card, FIG_ARCH.
REQ = GH + "/issues/new?template=feature.yml"
REQ_LIST = GH + "/issues?q=is%3Aissue+label%3Aenhancement"
HW = GH + "/issues/new?template=hardware-bringup.yml"
GFI = GH + "/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22"
IDEAS = GH + "/discussions/categories/ideas"

TAGS = {
    "5b": ("Verified on RK3588", "t5b"),
    "qemu": ("QEMU-verified", "tq"),
    "impl": ("Implemented", "ti"),
    "unv": ("Unverified", "tu"),
    "scaf": ("Pending", "ts"),
}

def L(path, text):
    return '<a href="' + R + path + '">' + text + "</a>"

def LL(path, text):
    return '<a href="' + path + '">' + text + "</a>"

def tag(k):
    label, cls = TAGS[k]
    return f'<span class="tag {cls}">{label}</span>'


def _code_lines():
    # Counted from tracked files at generation time so the landing-page
    # numbers never go stale; vendored third_party/ code is excluded.
    import subprocess
    root = HERE.parent.parent
    files = subprocess.run(["git", "ls-files", "-z"], cwd=root, capture_output=True, check=True).stdout.decode().split("\0")
    kernel = total = src_rs = tests = docs = 0
    for f in files:
        if f.endswith(".md") and not f.startswith("third_party/"):
            try:
                docs += (root / f).read_bytes().count(b"\n")
            except OSError:
                pass
            continue
        if not f or f.startswith("third_party/") or not f.endswith((".rs", ".S", ".c", ".h", ".py")):
            continue
        try:
            n = (root / f).read_bytes().count(b"\n")
        except OSError:
            continue
        total += n
        if f.startswith(("src/", "crates/")) and f.endswith((".rs", ".S")):
            kernel += n
        if f.startswith("src/") and f.endswith(".rs"):
            src_rs += n
        if f.startswith("tests/"):
            tests += n
    return kernel, total, src_rs, tests, docs

_KLOC, _TLOC, _SRC_RS, _TESTLOC, _DOCLOC = _code_lines()
_SRC_TXT = f"{round(_SRC_RS, -4):,}"

def _k(n):
    return f"{round(n / 1000):,}k"

_COUNTS = {k: 0 for k in TAGS}

def items(rows):
    for _n, _d, k in rows:
        _COUNTS[k] += 1
    return "<ul class=\"feat\">" + "".join(
        f"<li><div><strong>{n}</strong> {d}</div>{tag(k)}</li>" for n, d, k in rows) + "</ul>"

# >>> MEDICAL SEND STATUS (2026-12-23): the ONE place on the site that says how
# far `medical send` is tested and which protocols it speaks. Change it only for
# what exists in the code: after `make test-medical-send` passes, MED_SEND_TESTED
# = "tested in QEMU against test servers only" and MED_SEND_TAG = "qemu".
MED_SEND_TESTED = "tested in QEMU against test servers only"
MED_SEND_TAG = "qemu"
MED_SEND_PROTO = "FHIR R4 or HL7 v2"
MED_SEND_PATIENT = "the FHIR server itself, or for HL7 the admission list or the hospital&rsquo;s patient query"
MED_SEND_WIRE = "To a FHIR R4 server they go as one transaction of <code>Observation</code> resources after a SMART Backend Services sign-in; to an HL7 destination as an HL7 v2.5.1 <code>ORU^R01</code> message over MLLP with mutual TLS."
# <<< MEDICAL SEND STATUS

def fsec(anchor, title, intro, rows):
    return f'<section id="{anchor}">\n<h2>{title}</h2>\n<p>{intro}</p>\n{items(rows)}\n</section>\n'

MEANING = {
    "5b": "ran on the board",
    "qemu": "ran under QEMU only",
    "impl": "code exists, maturity not yet recorded",
    "unv": "never ran on the named hardware",
    "scaf": "stub or register map only",
}

def maturity_chart():
    """One stacked bar of the feature list by maturity tag.  The counts come
    from the rows on the page, so the picture cannot drift from the list.
    The key under it is real text: it is the legend and the table view."""
    total = sum(_COUNTS.values())
    segs = "".join(
        f'<span class="seg m-{k}" style="flex-grow:{n}" title="{TAGS[k][0]}: {n} of {total}"></span>'
        for k, n in _COUNTS.items() if n)
    key = "".join(
        f'<li><span class="sw m-{k}"></span><strong>{n}</strong> {TAGS[k][0]} <span class="why">{MEANING[k]}</span></li>'
        for k, n in _COUNTS.items() if n)
    summary = ", ".join(f"{n} {TAGS[k][0]}" for k, n in _COUNTS.items() if n)
    return (f'<figure class="maturity"><div class="mbar" role="img" aria-label="{total} features by maturity: {summary}">{segs}</div>'
            f'<ul class="mkey">{key}</ul>'
            f'<figcaption>{total} features on this page, by how far each has been tested.</figcaption></figure>')

features = f"""
<h1>Features</h1>
<p class="lead">Everything NexusAI OS includes, by area. Each item shows how far it has been tested.</p>
@@MATURITY@@
<p><a class="btn" href="{REQ}">Request a feature</a> <a class="btn ghost" href="roadmap.html">See what is still open</a></p>
<nav class="toc" aria-label="On this page"><a href="#console">Console</a> <a href="#llm">LLM in the console</a> <a href="#models">Supported models</a> <a href="#agent">Agent</a> <a href="#security">Security</a> <a href="#network">Networking</a> <a href="#storage">Storage and updates</a> <a href="#ai">AI hardware</a> <a href="#gui">Graphics and GUI</a> <a href="#python">Python and apps</a> <a href="#medical">Medical protocols</a> <a href="#boards">Boards</a> <a href="#tooling">Tooling</a> <a href="#compliance">Compliance</a></nav>

{fsec("console", "Console", "The operator interface over the serial port and SSH. See the " + L("docs/ondevice_handbook/console.md", "console guide") + ".", [
 ("UART and SSH console", "with command families for system, files, network, AI, scripting and media.", "5b"),
 ("Editor, pager and history", "a nano-style editor (<code>edit</code>) with Ask AI on ^T: the model writes or fixes code at the cursor, you review the change line by line and accept or reject it, and ^Z undoes it in one step; a pager for long output, command history that never records secret-bearing commands such as <code>wifi configure</code>.", "5b"),
 ("Markdown rendering", "of model output (<code>md on|off</code>), UTF-8 input and 12 interface languages (<code>language</code>).", "5b"),
 ("Built-in handbook", "<code>handbook list|show|search|ask</code>, compiled into the image and indexed for retrieval.", "5b"),
 ("Scripting helpers", "<code>script run</code>, <code>watch</code>, <code>htop</code>, <code>dag</code> task graphs, and a Python REPL with tab completion.", "5b"),
 ("System monitoring", "<code>mem</code> and <code>free</code> show RAM use, the model memory pool, free contiguous memory and memory pressure; <code>htop</code> shows CPU load, memory, uptime and each kernel service&rsquo;s CPU, memory and restarts, and can be piped, for example <code>htop | head -16</code>.", "5b"),
 ("Every command is audited", "in a hash-chained log you can verify on the device with <code>audit verify</code>.", "5b"),
 ("Console log", "everything the console prints is also written to <code>/var/log/console.log</code> with secrets redacted, and <code>log show|stats</code> reads it back.", "qemu"),
 ("Per-path file ACL", "<code>fs acl set|check|list</code> decides where operators and scripts may write.", "5b"),
 ("Startup app", "<code>startup set &lt;app&gt;</code> names one app that the device runs once per boot, at the first idle prompt of the local console, after a five-second window in which any key cancels it. A change needs an Admin sign-in at the local console, is refused for the agent and is audited. <code>make flash STARTUP_APP=&lt;name&gt;</code> bakes the choice into an image; the baked path and the board are untested.", "qemu"),
])}
{fsec("llm", "Talking to the LLM in the console", "Type a sentence and the console answers it with a language model, local or remote. Typed commands still run as commands. See the " + L("docs/architecture/llm-runtime.md", "LLM runtime notes") + ".", [
 ("Plain-English chat", "non-command, sentence-like input goes to the model; the last four turns are kept and <code>agent chat reset</code> clears them.", "5b"),
 ("Local models", "<code>llm open</code>, model slots (<code>llm model register|select</code>), a primary model, a planner and a code model; Llama-family packs (TinyLlama, Llama 3.2, Gemma 2, Phi-3.5, Qwen2.5) and a GGUF reader.", "5b"),
 ("NPU matrix-vector offload", "the language model runs on the RK3588&rsquo;s AI accelerator (NPU) and CPU together, splitting every layer between them: Qwen2.5 1.5B writes about 19 tokens per second on the Orange Pi 5B. Technically: INT8 weights on the three NPU cores plus the CPU cores.", "5b"),
 ("Batched prompt reading", "the NPU reads a prompt in batches of tokens: about 290 tokens per second on the Orange Pi 5B with Qwen2.5 1.5B (288 measured at 92 tokens, 293 at 178, 218 at 694). It is checked bit for bit against the reference each time a model loads and switches itself off on a mismatch; <code>npu prefill-batch</code> controls it. See the " + L("docs/npu/BATCHED_PREFILL_GEMM.md", "batched prefill notes") + ".", "5b"),
 ("Remote endpoints", "<code>llm remote</code> for OpenAI-compatible hosts, Anthropic, Gemini and Azure OpenAI with certificate pinning. Keys are entered at runtime and never baked into an image; local and remote can fall back to each other (<code>llm priority</code>). <strong>Setup for public cloud services:</strong> a default image accepts only post-quantum (ML-DSA-65) server certificates, and public services normally present RSA or ECDSA ones. Build with <code>make flash NEXUSAI_ALLOW_CLASSICAL=1 SERVER_ANCHORS=\"api.openai.com\"</code>, naming the host of your provider, and set the device clock. The first setting allows classical cryptography in the whole image, not only for this connection; the second stores the certificate authority the device trusts for that host. This setup has not been verified on a board. Then enter your key, for OpenAI with <code>llm remote key &lt;api_key&gt;</code>. See the " + L("docs/security/OUTBOUND_TLS_SERVER_AUTH.md", "outbound TLS guide") + ".", "5b"),
 ("Tuning", "sampling (<code>llm sampling</code>), context and output limits, memory budget, quantization mode, and prompt switching with <code>llm prompt</code>.", "5b"),
 ("Model integrity", "every pack carries a CRC32; the resident model is checked when the console comes up and reloaded if damaged, and <code>llm verify disk</code> compares it with a fresh read of the card.", "5b"),
 ("Caches", "an exact-match prompt cache, a KV prefix store, and KV snapshots that survive reboot, so repeated prompts skip prefill.", "5b"),
 ("Retrieval", "<code>rag build|query|answer</code> over the handbook and your own files.", "5b"),
 ("Did-you-mean and confidence warning", "before a chat turn the console offers a correction for a likely misspelled word and waits for yes or no; after a local answer it warns when the model&rsquo;s own token probabilities were low (<code>LLM answer_conf</code> in <code>llm status</code>). The warning thresholds are design values that have not been calibrated yet.", "impl"),
])}
{fsec("models", "Supported models", "Language models run from 4-bit packs built with <code>tools/pack_llm_v2.py</code> (<code>make stage-*</code>) or from raw GGUF files. See the " + L("docs/architecture/llm-runtime.md", "runtime notes") + ".", [
 ("Qwen 2.5", "0.5B and 1.5B packs; the default family and the on-device planner. A Coder 1.5B pack is the code model on the 5B image; a Coder 3B pack can also be built.", "5b"),
 ("Llama 3.2", "1B and 3B.", "5b"),
 ("Gemma 2", "2B.", "5b"),
 ("Phi-3.5", "mini.", "5b"),
 ("TinyLlama", "1.1B demo pack.", "5b"),
 ("MedGemma", "4B with a vision projector. Experimental.", "5b"),
 ("Qwen3-4B", "the Qwen3-4B-Instruct dense model as an extra model slot on the Orange Pi 5 Plus card (<code>llm model select 5</code>). It loads and answers under QEMU with the real pack; it has not run on the board yet.", "qemu"),
 ("BitNet b1.58 2B4T", "a model trained with weights of -1, 0 and +1, from an 860 MiB pack you build with <code>make download-bitnet-2b pack-bitnet-2b</code>. CPU only; it matches the reference text under QEMU and has not run on a board.", "qemu"),
 ("OLMoE-1B-7B", "mixture of experts, from 2-bit (Q2S) and 3-bit (Q3S) expert packs, with experts batched across the CPU cores.", "5b"),
 ("Dense Q8 packs", "8-bit dense packs (Qwen2.5 0.5B) for higher fidelity, on the CPU and the NPU int8 path.", "5b"),
 ("Raw GGUF", "load a GGUF file directly with <code>llm open gguf-blob:&lt;LBA&gt;</code>. Llama-family architectures with F32, Q4_0, Q4_1 and Q6_K tensors; other families go through the packer.", "5b"),
 ("Remote models", "OpenAI-compatible hosts, Anthropic, Gemini and Azure OpenAI, with keys entered at runtime.", "5b"),
])}
{fsec("agent", "Agent", "A control plane that can watch the device and act, within limits you set. See " + L("docs/architecture/agent-skills-and-routing.md", "agent skills and routing") + ".", [
 ("Autonomy modes", "<code>off</code>, <code>advisory</code> (journal only), <code>staged</code> (targeted lockdown) and <code>full</code>; first boot defaults to <code>staged</code>.", "5b"),
 ("Workflows", "<code>agent workflow run log|firewall|scan|triage|all</code>, a heuristic threat scan (not an antivirus) and an integrity baseline.", "5b"),
 ("Planner", "turns a natural-language request into a plan of at most six steps. The on-device model writes the plan under constrained decoding, and a strict parser checks it. <code>agent plan bench</code> measures plan quality.", "5b"),
 ("Planner safeguards", "a keyword planner takes over if the model fails, and a plan never gains authority beyond the current autonomy mode.", "5b"),
 ("Tools and skills as data", "tool manifests, <code>SKILL.md</code> skills and planner prompts live as editable files under <code>.agents/nexusai/</code>, routed by BM25 search. Add or edit them live with <code>agent tool</code> and <code>agent skill</code>; every change is audited.", "5b"),
 ("Firewall control", "<code>fw</code> rules apply to new and existing connections, and the agent can add lockdown rules.", "5b"),
 ("GUI from a sentence", "<code>gui &lt;request&gt;</code> renders one of a gallery of tested templates (counter, form, status board and more) before falling back to model-written code.", "5b"),
 ("Python access", "the <code>agent_os</code> module exposes answers, tool lists and generation to scripts.", "5b"),
 ("Agent loop", "the agent works one step per model call and goes on past a step that keeps failing, or plans the rest again after a failure, within budgets for rounds, steps and time (<code>agent loop mode</code>). A new changing step waits for a typed yes unless autonomy is <code>full</code>. One step at a time is the default; <code>agent loop bench</code> and <code>make agent-eval</code> measure it with a real model. See the " + L("docs/development/agent-harness.md", "agent harness guide") + ".", "qemu"),
 ("Questions about the device", "a typed question about the device&rsquo;s own state is answered by the read-only tool that knows, without a model; the agent can also read the state and counts of the medical listeners and sensors, never the patient data they hold.", "qemu"),
 ("Playbooks and channels", "a packaged agent can carry a playbook of ordered plays that steer which tool or skill it picks, the agent can draft a playbook from an instruction for the operator to review and save, and agents exchange short one-line messages over named channels. Playbooks steer and never add authority.", "qemu"),
 ("Workflow files and packages", "deploy an agent workflow as one JSON file (<code>agent workflow install</code>, or <code>nxdev workflow push</code> from a PC), or a whole package of tools, skills, workflows, prompts and policies installed and removed together. A workflow gains no authority of its own, and policies can only tighten what the agent may do. See the " + L("docs/development/workflows.md", "workflow guide") + " and the " + L("docs/development/packages.md", "package guide") + ".", "qemu"),
])}
{fsec("security", "Security", "See " + L("SECURITY.md", "SECURITY.md") + " for the threat model.", [
 ("TLS 1.3 only", "with hybrid post-quantum key agreement (<code>X25519MLKEM768</code>).", "5b"),
 ("SSH", "key-only by default, with the <code>mlkem768x25519-sha256</code> hybrid key exchange, throttling, SFTP and SCP.", "5b"),
 ("Post-quantum signatures by default", "TLS 1.3 CertificateVerify and SSH host and user authentication use ML-DSA-65; updates, verified boot images, signed configuration, pins, policy and sandbox manifests and attestation require their ML-DSA-65 part. Classical-only operation is an explicit migration build. See the " + L("docs/compliance/CRYPTO_MODULE_STATEMENT.md", "cryptography statement") + ".", "qemu"),
 ("Outbound server authentication", "when the device calls a server it accepts a certificate the operator pinned for that host, or validates the chain up to a trust anchor the operator set for that host (<code>server-pin add-ca</code>). Hosts with neither are refused by default. There is no built-in CA list and no CRL or OCSP lookup; the operator keeps a deny list of certificate fingerprints (<code>server-pin revoke-cert</code>) that wins over a pin. See " + L("docs/security/OUTBOUND_TLS_SERVER_AUTH.md", "how servers are authenticated") + ".", "qemu"),
 ("Roles and MFA", "Admin, Clinician, Patient and Auditor roles, TOTP, step-up authentication and zero-trust scopes.", "5b"),
 ("Zero-trust client policy", "which client certificates may connect is decided by the certificate service and signed into the trust bundle the device already syncs. The HTTPS, gRPC, FHIR, HL7 (MLLP), DICOM and IEEE 11073 listeners check the client&rsquo;s certificate fingerprint and a per-client permission mask, close the live sessions of a revoked client, and refuse everything if the policy cannot be read. An operator can tighten the policy locally (<code>zt rev-add</code>, <code>zt scope-drop</code>) but never widen it without signing in as an Admin on the local console. Details: <code>docs/security/ZERO_TRUST_USAGE.md</code>.", "qemu"),
 ("Device users", "persisted named accounts with password and authenticator app (<code>user add|confirm|list|remove|reset-password|reset-mfa</code>); single-use codes, audited changes, and a damaged store refuses changes instead of resetting.", "5b"),
 ("Interaction log", "every exchange with a language model or the outside world (network connections, USB, agent steps, console commands) is one metadata row in a self-verifying log, <code>log io</code>; prompts, answers and file names are never written into it. A vendor can opt in to text capture, sealed on the device to the vendor&rsquo;s own public key and never readable on the device. See the " + L("docs/security/INTERACTION_LOG.md", "interaction log notes") + ".", "qemu"),
 ("Encrypted filesystem", "encryption at rest, with integrity-tagged metadata.", "5b"),
 ("Signed updates", "A/B OTA with rollback protection and hybrid Ed25519 + ML-DSA-65 signatures required by default; classical artifacts need an explicit migration override.", "qemu"),
 ("Hardware randomness", "a CSPRNG seeded from the RK3588 TRNG that fails closed.", "unv"),
 ("Python capability sandbox", "an optional capability sandbox for scripts, off by default.", "5b"),
 ("IOMMU isolation for the NPU", "NPU DMA is confined to its own address space on RK3588 and faults are audited. Runs isolated on the Orange Pi 5B; the deliberate-fault test is still to come.", "5b"),
 ("Certificate trust bundles", "signed bundles of recipient certificates, verified on the device against an offline root before they are stored (<code>cert status</code>); a rollback or a bad signature is refused and audited. See " + L("docs/architecture/cert-sync.md", "certificate sync") + ".", "qemu"),
])}
{fsec("network", "Networking", "IPv4 only for now. See the " + L("docs/architecture/ipv4-networking.md", "networking notes") + ".", [
 ("Wired Ethernet", "gigabit Ethernet (DWMAC) on the Orange Pi 5B, DHCP, DNS, ping and the <code>net</code> commands.", "5b"),
 ("Servers and clients", "HTTPS on 8443, gRPC client and server, HTTP/2, an HTTP/3 client, outbound HTTPS with certificate pinning, and cloud mounts for GCS, S3 and OneDrive.", "5b"),
 ("Redundancy group", "two or more devices on one Ethernet network elect one leader with a Raft-style protocol over authenticated messages; only the leader owns the service address, the medical listeners and the screen, and a standby takes over when the leader stops answering. Vendor boards with dual hardware can add a reset line and an alive line so the takeover does not wait for the old leader&rsquo;s lease. Two boards cannot be told apart if they start at the same instant with the same member number. See the " + L("docs/development/redundancy-group.md", "redundancy guide") + ".", "qemu"),
 ("Two 2.5 Gb Ethernet ports on the Orange Pi 5 Plus", "both RTL8125B ports are started and the link fails over from one to the other; <code>net status</code> shows both. Built into the 5 Plus image and not yet verified on the board.", "unv"),
 ("Wi-Fi on the Orange Pi 5 Plus", "a station driver for the board&rsquo;s RTL8852BE card with WPA3-Personal, Enhanced Open, protected management frames, downgrade protection and WPA2/3-Enterprise (EAP-TLS and PEAP). It prefers a 5 GHz access point, and a network given to the flash command is joined at every boot. Joining a network and transferring data have run on the board; the Enterprise modes are tested on the host. See the " + L("docs/development/wifi-5-plus.md", "Wi-Fi guide") + " and the " + L("docs/development/wifi-enterprise.md", "enterprise Wi-Fi guide") + ".", "5b"),
 ("Bluetooth Low Energy", "the device acts as a BLE central with a GATT client: scan, connect, pair with LE Secure Connections only, read, write and subscribe, from the <code>bt</code> command and the Python <code>bluetooth</code> module. Off at boot until an Admin switches it on; a script can never pair. Tested against a simulated controller; the USB transport for the 5 Plus is written and has not run on a board. See the " + L("docs/development/bluetooth.md", "Bluetooth guide") + ".", "qemu"),
 ("Cellular and eSIM", "drivers and register maps exist but there is no data path yet.", "scaf"),
])}
{fsec("storage", "Storage and updates", "", [
 ("EFS2 filesystem", "log-structured, whole-device, with metadata integrity tags, unlimited file size and, once the clock is set, a date on each file; the SD card works on the 5B.", "5b"),
 ("Block drivers", "virtio-blk, DWMMC SD, eMMC and an NVMe inventory.", "5b"),
 ("A/B OTA state machine", "signed artifacts, rollback guard, replay protection and a health gate before an update is confirmed. Written for the SD boot medium too, but not yet rehearsed on a board.", "qemu"),
 ("Filesystem check and repair", "<code>fs check</code> reads back and authenticates the superblock and every committed log record and checks the tables against themselves; <code>fs repair CONFIRM</code> corrects the tables without deleting a file and never writes to a volume that did not mount. See the " + L("docs/architecture/efs2-format-v6.md", "EFS2 format reference") + ".", "qemu"),
 ("Recordings", "<code>rec</code> commands for append-only capture files.", "5b"),
 ("Screenshots and screen recording", "<code>shot screen|console</code> saves a PNG and <code>rec screen|console</code> records in the background while the console stays usable; Python scripts can call <code>gui.screenshot()</code>. A screen recording stores a frame only when the picture changes and can stop by itself after a set time (<code>rec screen start auto 5m</code>). A host tool turns it into MP4.", "qemu"),
 ("USB recording export", "<code>rec export</code> releases a recording and <code>usb share</code> serves it to a PC as a read-only USB drive (MTP is selectable), as an AES-256 zip by default, behind a sign-in with idle and total timeouts; every file is audited. Verified with loopbacks in QEMU; the USB-C transport is built into the 5B images and its board checks are pending.", "qemu"),
])}
{fsec("ai", "AI hardware and media", "", [
 ("RK3588 NPU", "INT8 matrix-vector kernels and convolution command streams driven from the kernel.", "5b"),
 ("NXGraph: standard models", "a flat deployment format for MLP, Vision Transformer and CNN models, including multi-token ViTs with attention and ResNet-style CNNs. The repo carries shape manifests for SigLIP-So400m, ResNet-18 and MLP-Mixer-S/16, and tiny golden models run in the QEMU self-test (<code>ai nxgraph selftest</code>). Matrix multiplies and convolutions run INT8 on the NPU; LayerNorm, Softmax, GELU and pooling run on the CPU.", "5b"),
 ("NXGraph: your own models", "export any model to ONNX and compile it on the host with <code>tools/onnx_to_nxgraph.py</code>. The compiler quantizes to INT8, checks the result against an f32 reference (it fails above 2% error) and emits the NPU shapes to stage. Run it with <code>ai nxgraph run &lt;path&gt;</code>. Limits today: single-sample inference, no grouped or dilated convolution, no dynamic weights, and a new model needs its NPU blobs regenerated and the kernel rebuilt. See the " + L("docs/npu/nxgraph.md", "specification") + ".", "5b"),
 ("Pathology models", "Prov-GigaPath, Prov-GigaPath-Flash and GigaTIME-Flash export to ONNX and run end to end through NXGraph on the host, with int8-versus-float checks.", "impl"),
 ("Other NPUs", "Hailo, Ethos-U, NVIDIA and TI TIDL have register maps only.", "scaf"),
 ("Camera and capture", "USB cameras are supported: plug in a webcam or an HDMI capture dongle (USB Video Class) and <code>camera stream</code> shows the live picture. <code>camera modes</code> lists what the camera offers and <code>camera usb &lt;WxH&gt; [fps]</code> picks the resolution and frame rate. MJPEG frames are decoded by the RK3588 hardware JPEG decoder and scaled by RGA. Scripts read frames with <code>import camera</code>, and NXUI windows show them in the <code>camera</code> widget.", "5b"),
 ("HDMI input on the Orange Pi 5 Plus", "the board&rsquo;s HDMI input is a camera source up to 3840x2160 at 60 Hz: <code>camera hdmi</code> opens it and <code>camera stream</code> shows it on the HDMI output, and the screen follows the input&rsquo;s mode (<code>camera follow</code>). Python reads it with <code>import camera</code>.", "5b"),
 ("Drawing over the live picture", "an NXUI <code>camera src=live</code> widget or a whole-screen <code>gui.LiveView</code> shows the open camera, and a script draws rectangles, lines and text over it with <code>app.overlay()</code>. The <code>hdmi-overlay</code> and <code>hdmi-detect-gui</code> examples show it; <code>detect on source=view</code> analyses the frames the app is showing, with the models on a worker core. Runs on RK3588 with a real HDMI input; the QEMU test uses a test pattern.", "5b"),
 ("Audio output", "a headphone-jack driver for the board's codec (ES8388 on the Orange Pi 5B, ES8316 on the other RK3588 boards); <code>say probe</code> checks the codec and <code>say tone</code> plays a 440 Hz test tone.", "impl"),
 ("Text-to-speech", "<code>say &lt;text&gt;</code> speaks through the headphone jack with an on-device neural voice (a Piper/VITS voice converted to an <code>.nxtts</code> pack), with no cloud call. The 5B full image stages the voice pack when one is built; board verification is pending.", "impl"),
 ("Speech-to-text and voice turns", "local Whisper-tiny English transcription with <code>listen</code> and <code>audio.listen()</code>; <code>audio.talk()</code> connects listening, the selected LLM and on-device speech. WAV and in-memory PCM are accepted, and remote model use requires an explicit opt-in. See the " + L("docs/python_api/audio.md", "audio API") + ". Board verification is pending.", "impl"),
 ("Audio from Python", "the <code>audio</code> module plays and records PCM (48 kHz, 16 or 24 bit) for scripts.", "impl"),
 ("Spoken conversation", "<code>listen talk</code> holds a conversation at the console: it records a turn, prints the transcript, answers with the local model and speaks the answer phrase by phrase while it is still being written. A spoken request that names an action is read back and runs only after a spoken yes, with the same limits as a typed request; a policy approval is never given by voice. It is not always-on listening. The text rules are tested on the host; the spoken loop has not run on a board, and the first microphone test on the Orange Pi 5B captured no samples (a fix is in the tree, unverified).", "unv"),
 ("Voice from Python", "the <code>voice</code> module gives scripts <code>say</code>, <code>listen</code>, <code>ask</code> and <code>chat</code>, and <code>voice.chat(tools=...)</code> can call the app&rsquo;s own functions after a confirmation. The QEMU test covers the module surface and its refusals, with no sound. See the " + L("docs/python_api/voice.md", "voice API") + ".", "qemu"),
 ("Video playback", "MJPEG and raw video on the console display (<code>video mjpeg|raw</code>), and MP3 stream inspection (<code>video mp3</code>).", "5b"),
])}
{fsec("gui", "Graphics and GUI", "", [
 ("Display", "RK3588 VOP2 and HDMI output with EDID mode setting and hotplug.", "5b"),
 ("4K output by default", "the HDMI output takes 3840x2160 when the monitor and the link offer it, else the monitor&rsquo;s preferred mode; <code>hdmi modes</code> lists what the monitor offers and <code>hdmi mode</code> or <code>make flash HDMI_MODE=</code> picks one.", "impl"),
 ("Second screen on the Orange Pi 5 Plus", "<code>hdmi1 mirror|extend</code> drives the second HDMI output, as a copy of the first or as a picture of its own that an app draws (<code>display.second()</code>, <code>gui.App(display=1)</code>). Not yet verified on the board.", "unv"),
 ("Window manager and widgets", "a Python GUI toolkit, screensaver, boot splash, Unicode with Arabic right-to-left text.", "5b"),
 ("NXUI", "a compact GUI language (52% fewer tokens than JSON) that the kernel parses, validates and lays out; all 26 built-in templates are NXUI data. See the " + L("docs/gui/nxui.md", "NXUI reference") + ".", "5b"),
 ("Interactive 3D widgets", "the NXUI <code>view3d</code> software rasterizer draws built-in meshes or script-supplied geometry with depth buffering, drag, zoom, spin and wireframe controls without taking over the display. Two textured examples are generated in code: <code>model=bladder</code>, an organ seen from outside with a tissue surface (mucosa, vessels and a wet highlight), and <code>model=colon</code>, a view from inside the colon along its folded lining, lit like an endoscope. Both are illustrations, not anatomical references. The <code>viewer3d</code> and <code>form3d</code> templates use it. See the " + L("docs/gui/nxui.md", "NXUI 3D reference") + ".", "qemu"),
 ("Font library", "add font packs to the device (<code>font install|list|default</code>); Inter is the default UI font when embedded, and windows with medical widgets always use the built-in font.", "qemu"),
 ("Medical monitoring screens", "48 monitoring layouts, 22 ultrasound and video views and 30 forms, driven by a built-in simulator for up to 8 beds, with 24-hour trends, audited settings and record export. See the " + L("docs/medical-gui.md", "medical GUI guide") + ".", "qemu"),
 ("Barcodes", "QR, Code 128, EAN-13, UPC-A and Data Matrix as an NXUI widget, from Python (<code>import barcode</code>) and from the console.", "impl"),
 ("Demo video stream", "a scripted endoscopy picture as a 1080p, 2K or 4K stream at 30 or 60 frames per second in the <code>video</code> widget, tagged with its measured rate.", "qemu"),
 ("Safety link for bedside monitors", "the host side of a link to a separate safety microcontroller that decides the alarms; for those signals the screen draws the microcontroller's own text. See " + L("docs/architecture/safety-host-link.md", "safety host link") + ".", "qemu"),
 ("Safety MCU alarm core", "the hardware-independent alarm logic for the safety microcontroller (limits, stale signals, asystole, apnea, audio pause), in its own crate with no allocation and no unsafe code, plus an emulator that drives it from the vitals simulator. Clinical values are unsigned design values.", "impl"),
 ("Sensors", "an operator-connected sensor describes itself over a serial port (NXSS 1, text or binary) and is used only after the operator confirms it; a wizard walks through wiring and binding. Readings are marked unverified and never raise alarms. Sensor makers get an MIT-licensed kit with a C header and a conformance checker. <code>monitor &lt;template&gt; sources</code> lists the inputs a screen needs and what feeds each one.", "qemu"),
 ("GLES2", "a software rasterizer and shader compiler, with virtio-gpu in QEMU.", "qemu"),
 ("Raspberry Pi and TI AM62x display", "register maps only.", "scaf"),
])}
{fsec("python", "Python and apps", "A MicroPython VM with frozen device shims. API reference: " + L("docs/python_api", "docs/python_api") + ".", [
 ("MicroPython", "with shims for <code>os</code>, <code>socket</code>, <code>camera</code>, <code>cv2</code>, <code>gl</code>, <code>grpc</code>, <code>gui</code>, <code>agent_os</code>, <code>numpy</code>, <code>pandas</code> and more; <code>pip</code> installs single-file packages locally.", "5b"),
 ("Python standard modules", "<code>math</code>, <code>re</code>, <code>random</code>, <code>collections</code>, <code>binascii</code>, <code>hashlib</code> (SHA-256), <code>base64</code> and more, under their usual names. See " + L("docs/python_api/stdlib.md", "what each module holds") + ".", "qemu"),
 ("Vision models from Python", "<code>nn.NxModel</code> runs a compiled <code>.nxgraph</code> from the filesystem, ViTs and dense-output decoders included.", "5b"),
 ("asyncio", "<code>async</code> and <code>await</code> with a single-thread scheduler under the CPython names, and voice, model and camera calls that give other tasks a turn (<code>voice.aio</code>, <code>agent_os.aio</code>, <code>read_async()</code>).", "qemu"),
 ("I2C and SPI", "<code>machine.I2C</code> and <code>machine.SPI</code> over buses enabled one at a time, with role checks and audit.", "unv"),
 ("Rust apps", "ordinary Rust crates built for <code>wasm32-wasip1</code> run in a metered WebAssembly sandbox (<code>app run</code>) with memory and time limits and signed capability grants.", "qemu"),
 ("Rattle apps", "experimental: programs in Anthropic&rsquo;s Rattle language, compiled on a PC, run in the same sandbox with console, arguments, clocks and files in the app&rsquo;s own folder. You can check the proofs of an app&rsquo;s source on the PC; the module on the device is not covered. See the " + LL("get-started.html#rattle", "steps to write one") + " and the " + L("docs/development/rattle-apps.md", "Rattle apps guide") + ".", "qemu"),
 ("EL0 applications and RTOS ABI", "static AArch64 ELFs launch with separate address spaces and 64 KiB non-executable stacks through <code>rtos exec</code>. The freestanding C ABI provides arguments, exit/wait, sleeping, bounded queues, notifications, recursive priority-inheritance mutexes, semaphores and timers. Optional EL0 timer pre-emption is a separate default-off feature; EL1 services stay cooperative. See the " + L("docs/development/rtos-api.md", "RTOS ABI guide") + ".", "qemu"),
 ("Real-time detection", "<code>detect on</code> screens live camera frames with a vision model while the picture keeps playing, and scripts read the results with <code>cv2.detections()</code> and <code>cv2.segmentation()</code>. With <code>source=view</code> it screens the frames on the screen, such as the HDMI input of the Orange Pi 5 Plus, where it has run on the board. The NXUI <code>video</code> pane with <code>src=live</code>, which shows each analysed frame with the boxes found in it, and the caption layer are tested in QEMU. Results older than half a second are withdrawn. A detection aid, never a diagnosis.", "5b"),
 ("Source image integrity", "camera pixels are never changed: boxes, labels and orientation go into a display copy or an overlay track. <code>rec source</code> records camera frames unmodified with a SHA-256 per frame, a hash chain and a signature by a per-device recording key; screen captures are labelled as composites.", "qemu"),
 ("Frame processing", "<code>cv2</code> resize, crop, colour conversion, blur, threshold, difference and histogram run in the kernel, split across the CPU cores; two USB cameras can be read at once (<code>usb0</code>, <code>usb1</code>).", "qemu"),
 ("Classical ML from Python", "the <code>sklearn</code> shim provides fitted pipelines, ColumnTransformer, imputation, one-hot encoding, cross-validation, grid search and NXSK persistence. A PC/Mac exporter converts fitted scikit-learn models to NXSK JSON with numerical-parity checks: linear and regularized models, kernel SVMs (including precomputed Gram matrices), decision trees, random forests, ExtraTrees, GradientBoosting, AdaBoost, HistGradientBoosting, KNN, Naive Bayes, IsolationForest and Gaussian processes. It also covers multiclass and multi-output targets, PCA whitening, sparse output, named and boolean columns, and categorical histogram splits. Signed host models are prediction-only; arbitrary Python callable kernels remain outside the safe declarative format. See the " + L("docs/python_api/sklearn.md", "scikit-learn API and support matrix") + ".", "qemu"),
])}
{fsec("medical", "Medical protocols", "Four mutual-TLS listeners with a deliberately narrow surface; the limits are on the " + LL("medical.html", "Medical protocols") + " page. The FHIR patient data is checked with the HL7 validator and Inferno; the other three have not been run against an external interoperability suite.", [
 ("FHIR R4", "read-only metadata, DeviceDefinition with its own profile, $validate and GraphQL on 8443.", "qemu"),
 ("HL7 v2 over MLLP", "ADT, order and result messages parsed into an in-memory census and recent lists on 2575.", "qemu"),
 ("DICOM", "C-ECHO, C-STORE of images such as CT, MR, ultrasound and X-ray, reports, waveforms and radiotherapy objects as Part 10 files, and Study Root C-FIND and C-GET on 11112. Large objects go to disk as they arrive; 2.1 GiB was stored in QEMU. Checked in QEMU with the pynetdicom toolkit; it has not met a modality.", "qemu"),
 ("IEEE 11073-20601", "association, event reports and decoded recent measurements on 11073.", "qemu"),
 ("Patient data over FHIR", "once an Admin switches remote reads on at the local console (off by default), a client whose certificate holds the patient-data grant can read and search what the HL7 listener keeps, as Patient, Encounter, Observation and ServiceRequest resources, with the providers, specimens, locations and the sender of each record. The HL7 validator finds no errors in them against US Core 6.1.0 (synthetic data, checked on a development computer). Nine groups of the Inferno US Core tests are run too: 57 required tests pass, and the 4 that do not are listed in the repository. The device declares itself a US Core 6.1.0 server; that is our own declaration, not a certification.", "qemu"),
 ("Access tokens from the hospital&rsquo;s SMART server", "the FHIR patient reads can require a token from the hospital&rsquo;s own SMART authorization server besides the client certificate, so people sign in where they already do and each app reads only the record types it was granted. The device checks the signature, the times, the app and the scopes on every request. Off until an Admin loads a signed settings file. Tested in QEMU, and with tokens from a Keycloak server on a development computer, not yet with a hospital&rsquo;s server. See the " + L("docs/development/medical-listeners.md", "medical listeners guide") + ".", "qemu"),
 ("DICOM Modality Worklist", "a worklist query is answered from the HL7 orders the device holds in memory, behind the same switch and two grants on the client certificate. Checked in QEMU with the pynetdicom toolkit; it has not been run against a modality.", "qemu"),
 ("DICOM exam reports (MPPS)", "a modality reports an exam as started, completed or discontinued, and the device shows it next to the HL7 order, in memory only. It never changes the order; an Admin can have completed exams taken off the worklist (off by default). Checked in QEMU with the pynetdicom toolkit; it has not been run against a modality.", "qemu"),
 ("Python message channels", "when an Admin switches script access on (<code>medstream enable</code>, off by default), a device script takes whole messages with <code>mllp.open()</code>, <code>dicom.open()</code> and <code>ieee11073.open()</code> while the kernel keeps the listener, the mutual TLS, the framing and the replies; <code>fhir.open()</code> says which kept FHIR resources changed. The agent is always refused. See the " + L("docs/development/medical-listeners.md", "medical listeners guide") + ".", "qemu"),
 ("Reading from a hospital&rsquo;s servers", "the other direction, read-only and off by default. An Admin enters each server at the device with its certificate or its CA. The device signs in to a FHIR server with SMART Backend Services and its own key and reads patients, encounters, observations and orders; an HL7 v2 server is asked for patients over mutual TLS. An answer that contains another patient is refused whole. Once an Admin allows it, a clinician can open a session of up to an hour and ask the on-device agent in plain words, for example for the last potassium of a patient they name; it looks up only the people named, shows the records it read, and keeps nothing. Laboratory values come with a reference range: the laboratory&rsquo;s own, or a general adult range with its source. Tested in QEMU against test servers from this repository, not yet against a hospital system. See the " + L("docs/development/medical-remote.md", "guide") + ".", "qemu"),
 ("Sending results to an EHR", "a clinician at the local console picks an IEEE 11073 device and its readings, checks patient and values, and releases them to a hospital&rsquo;s EHR over " + MED_SEND_PROTO + " (<code>medical send</code>). Experimental: off by default, not in the ready-made images, " + MED_SEND_TESTED + ". See the " + L("docs/development/medical-send.md", "guide") + ".", MED_SEND_TAG),
 ("SMART on FHIR and OMOP", "a JWT builder and OMOP CDM export helpers.", "qemu"),
])}
{fsec("boards", "Boards and drivers", "See the board table on " + LL("get-started.html", "Get started") + ".", [
 ("Orange Pi 5B", "boots on silicon.", "5b"),
 ("Orange Pi 5 Plus", "boots on silicon from an SD card, beside the system on its eMMC; Wi-Fi, HDMI input, real-time video streaming and AI screening of the live frames work. " + LL("get-started.html#orangepi-5-plus", "How to write the card") + ".", "5b"),
 ("Orange Pi 5 Ultra, AI Station", "board profiles for the same SoC family.", "unv"),
 ("Per-board pin tables", "each Orange Pi board&rsquo;s pins and supplies are generated from its mainline device tree, so a driver reads a table and not a hard-coded pin. See the " + L("docs/development/board-tables.md", "board tables guide") + ".", "impl"),
 ("Raspberry Pi, Arduino Ventuno Q, TI AM62x", "profiles that do not yet run.", "scaf"),
 ("Drivers", "UART, GIC, timer, PCIe, GPIO, I2C, SPI, USB (xHCI, DWC3, HID, UVC), audio codecs, Mali G610, RGA, video decoders, RTC, PMIC, watchdog and TRNG.", "5b"),
 ("Loadable signed drivers and PnP", "Freestanding C and <code>no_std</code> Rust modules share the NXDRV package protocol and deploy without an OS rebuild. Signed EL0 I²C probes run in separate address spaces; native EL1 modules support resident polling, IRQs and clean removal but are fully privileged. PnP is on by default: installation, boot restoration and connection edges probe only signed addresses, with disconnect/reconnect tracking and an operator opt-out. The " + LL("drivers.html", "driver library") + " and " + L("docs/development/loadable-drivers.md", "protocol and installation guide") + " cover packaging, signing and use. Board verification is pending.", "qemu"),
])}
{fsec("tooling", "Tooling", "", [
 ("Vendor images", "one <code>vendor.yaml</code> sets name, logo, apps, startup app, AI models and network, and <code>make vendor-image</code> builds the image. The example boots in QEMU. See " + LL("vendors.html", "how to make one") + ".", "qemu"),
 ("Your name and logo", "a vendor sets the product name, long name, boot logo (ASCII art on the console, a 128&times;128 BMP on screen), boot wordmark and company line, shell prompt, SSH banner, HTTP <code>Server</code> header, log prefix and screensaver in one file, <code>branding.yaml</code>, at build time. The console prompt and boot banner on the Orange Pi 5B already carry the vendor name.", "5b"),
 ("Unique device identity (UDI)", "<code>branding.yaml</code> also holds the device ID (a UDI-DI string for FDA 21 CFR 830 and EU MDR), serial number, model, manufacturer and firmware version. These appear in the boot console and are used in TLS certificates, gRPC <code>DeviceStatus</code>, OTA checks and audit logs. The release gate <code>gate branding-identity</code> refuses an image whose per-device identity fields are empty.", "impl"),
 ("Per-device keys and provisioning", "<code>make provision</code> creates, for each unit, a TLS certificate signed by the vendor&rsquo;s own CA (or a signing request for a commercial CA, <code>provision-csr</code> and <code>provision-merge</code>), an Ed25519 SSH host key and a 32-byte filesystem-encryption seed, writes their SHA-256 fingerprints to a manifest, and points <code>branding.yaml</code> at the new files. Keys are compiled into that unit&rsquo;s image; there is no built-in fallback certificate. Production provisioning is still listed as open on the roadmap.", "impl"),
 ("Screen and screensaver choice", "the vendor picks the display resolution policy and preferred tiers (HD up to 8K) and the screensaver style (bouncing logo, starfield, clock or blank) and timeout in <code>branding.yaml</code>.", "5b"),
 ("Imaging and flashing", "a graphical imager, a command-line flasher with safety checks and readback verification, and per-device provisioning.", "impl"),
 ("Management profiles", "one signed text file (<code>nxmdm 1</code>) sets the startup app, lists the apps a device must have and carries one-time commands (<code>reboot</code>, <code>run-app</code>). The device finds the file by itself and applies it on the signature alone, only when its sequence number is higher than the one applied, and writes a report. <code>tools/nxmdm.py</code> writes, checks and signs profiles on a PC. There is no server, no network check-in and no enrollment in a third-party MDM. See the " + L("docs/development/mdm.md", "management profile guide") + ".", "qemu"),
 ("Mac recordings app", "a native macOS app that copies recordings released over USB and unlocks them on the Mac.", "impl"),
 ("Model packers", "host tools that convert GGUF and Llama weights and ONNX graphs to the on-device formats.", "impl"),
 ("Developer tools", "a VS Code extension on the <a href=\"" + VSX + "\">Visual Studio Marketplace</a>, and one installer that sets up the extension and ten development skills (apps, drivers, models, workflows, sensors and more) for Claude Code, Codex, Kimi Code and Antigravity, with a preflight that checks the toolchain first; <code>nxdev</code> pushes apps and signed drivers to a running device. See the " + L("docs/development/ai-coding-assistants.md", "development-environment guide") + ".", "impl"),
 ("Apps written by your AI coder", "the VS Code extension has a <strong>New App</strong> command: say what the app should do, pick a GUI template, the Python libraries it may import and the agent skills to check the device with, and it creates a project with a brief and rules for Claude Code or another coding agent, which then writes the code. The parts are read from the repository, so a new template, library or skill is offered without an extension update. See " + LL("get-started.html#new-app", "how to use it") + " and the " + L("tools/vscode-nexusai/README.md", "extension guide") + ".", "impl"),
 ("Test suites", "host unit tests, QEMU scenario suites and fuzzers for the DICOM, DICOM-file, FHIR, HL7, webhook, MTP, safety-link, certificate-bundle, X.509, font-pack, redundancy-group frame and TLS hello-extension parsers.", "impl"),
])}
{fsec("compliance", "Compliance documentation", "Documentation and process built to support a manufacturer's own certification work.", [
 ("Control framework", "a Unified Control Framework mapped to SOC 2, ISO 27001, ISO 27701, ISO 13485, IEC 62304, ISO 14971, IEC 81001-5-1, HIPAA and FDA premarket guidance, with a risk register.", "impl"),
 ("Supply chain", "SBOM generation (SPDX and CycloneDX), dependency and license gates in CI, and a release workflow with signed artifacts and provenance.", "impl"),
])}
"""

features = features.replace("@@MATURITY@@", maturity_chart())

roadmap = f"""
<h1>Roadmap and open features</h1>
<p class="lead">What is still open, grouped as Now, Next and Later. The release gate, <a href="{R}docs/PRODUCTION_READINESS.md">PRODUCTION_READINESS.md</a>, is the authority; this page is the readable summary.</p>
<p><a class="btn" href="{REQ}">Request a feature</a> <a class="btn ghost" href="{REQ_LIST}">Browse requested features</a> <a class="btn ghost" href="{IDEAS}">Discuss an idea</a></p>

<div class="lanes">
<section class="lane now">
<h2>Now: closing the release blockers</h2>
<ul>
<li>External audit of the project's own TLS and cryptography.</li>
<li>A green public CI run on every commit, and a documented, signed release process.</li>
<li>Ready-to-write images with checksums for each board.</li>
<li>Board evidence on the Orange Pi 5B for the watchdog, fault reset, trusted time, soak and recovery.</li>
<li>An OTA rehearsal on a board: stage, confirm, roll back, authenticated download, and a fallback when a slot fails to load.</li>
<li>Production provisioning: device certificates, a persistent SSH host key and a provisioned filesystem key.</li>
<li>Hardware trust per board: secure boot, key storage, rollback protection, and IOMMU isolation beyond the NPU.</li>
<li>A scan for code copied from other projects, with anything that conflicts with the license removed or replaced.</li>
</ul>
</section>

<section class="lane">
<h2>Next: breadth and depth</h2>
<ul>
<li><strong>Board verification:</strong> much of the newest work has run only on a host or in QEMU. Each of these needs its board run: speech-to-text, text-to-speech and the microphone; signed loadable drivers and plug and play; the read-only USB drive and MTP export; signed agent packages and approvals; the client access policy from the signed certificate bundle; real-time detection and the live video pane; the redundancy group; signed management profiles; Python <code>asyncio</code> during a model answer.</li>
<li><strong>Networking:</strong> IPv6; board verification of Bluetooth and enterprise Wi-Fi on the Orange Pi 5 Plus; a cellular data path; egress controls.</li>
<li><strong>Storage:</strong> an integrity tag on file data, a board run of the filesystem checker, stronger audit-log durability.</li>
<li><strong>Medical protocols:</strong> runs against external interoperability suites and real peer devices; DICOM C-MOVE; a board run of the hospital look-ups and the agent&rsquo;s session, and a run against a hospital's test server; 11073 over USB and Bluetooth.</li>
<li><strong>Device management:</strong> a server and network check-in for management profiles, which today arrive as signed files.</li>
<li><strong>Hardware:</strong> on the Orange Pi 5 Plus, board runs of model loading, both Ethernet ports, the second HDMI output and the display planes; more boards verified on silicon; NPU coverage and speed; runtime device-tree discovery; NPU power management; a thermal governor.</li>
<li><strong>AI:</strong> faster reading of long prompts, a faster first token at the console, and better answers from the small on-device models. NXGraph: models loaded at runtime, batched inference and wider ONNX operator coverage.</li>
</ul>
</section>

<section class="lane">
<h2>Later</h2>
<ul>
<li>Board verification of timer pre-emption for user-level tasks; interrupt-driven built-in drivers; stronger isolation between kernel components.</li>
<li>Memory hardening: write-xor-execute, PAN, BTI, pointer authentication and stack guards.</li>
<li>Operations: break-glass access, kiosk mode, a USB device allowlist, certificate-expiry monitoring, enterprise identity (LDAP, OIDC, SAML), time zones, support bundles and crash dumps, a remote attestation verifier, an on-screen keyboard.</li>
</ul>
</section>
</div>

<section>
<h2>Request a feature</h2>
<p>Anyone can propose a feature: users, integrators and developers.</p>
<ol class="steps">
<li>Search <a href="{REQ_LIST}">requested features</a> first. If it is there, add your use case to that issue.</li>
<li>If it is new, <a href="{REQ}">open a feature request</a>. Tell us the problem, your target (QEMU or a board) and whether you can build it.</li>
<li>Not sure yet? Start a thread in <a href="{IDEAS}">Discussions, Ideas</a>.</li>
<li>Larger features are agreed in the issue before code is written. Pull requests are welcome after that: see <a href="{R}CONTRIBUTING.md">CONTRIBUTING.md</a>.</li>
</ol>
<p>Security problems are not feature requests: use the <a href="{R}SECURITY.md">private advisory process</a>.</p>
</section>
"""


import math
def _ecg(x0, x1, yb):
    pts=[]; x=x0
    while x < x1:
        for dx,dy in [(0,0),(30,0),(36,-5),(42,0),(54,0),(58,5),(63,-38),(69,14),(74,0),(88,0),(96,-9),(106,-9),(114,0),(120,0)]:
            pts.append((x+dx, yb+dy))
        x += 120
    return "M" + " L".join(f"{a:.0f} {b:.0f}" for a,b in pts if a <= x1)
def _wave(x0, x1, yb, amp, period, sharp):
    pts=[]; x=x0
    while x <= x1:
        t=(x-x0)/period*2*math.pi
        v=max(0,math.sin(t))**sharp + 0.18*max(0,math.sin(2*t-0.9))**2
        pts.append((x, yb-amp*v)); x+=4
    return "M" + " L".join(f"{a:.0f} {b:.1f}" for a,b in pts)
ECG=_ecg(20, 520, 74); PLETH=_wave(20,520,170,30,120,1.4); RESP=_wave(20,520,228,14,250,1.0)

DISPLAY = f"""<figure class="display">
<svg viewBox="0 0 540 380" role="img" aria-label="Illustration of a device display showing three waveform traces above the NexusAI OS console">
<rect class="scr" width="540" height="380"/>
<g class="grid"><path d="M0 34h540M0 118h540M0 202h540M0 262h540"/></g>
<text class="lab" x="20" y="26">ECG</text><text class="lab" x="20" y="124">SpO2</text><text class="lab" x="20" y="210">Resp</text>
<path class="trace ecg" pathLength="1" d="{ECG}"/>
<path class="trace spo2" pathLength="1" d="{PLETH}"/>
<path class="trace resp" pathLength="1" d="{RESP}"/>
<text class="lab" x="20" y="286">NexusAI OS console</text>
<text class="con" x="20" y="312"><tspan class="prompt">&gt; </tspan>llm status</text>
<text class="con" x="20" y="334"><tspan class="prompt">&gt; </tspan>monitor pacu demo</text>
<text class="con" x="20" y="356"><tspan class="prompt">&gt; </tspan>audit verify</text>
<rect class="cursor" x="135" y="345" width="8" height="14"/>
</svg>
<figcaption>Illustration of a device display and the NexusAI OS console. The traces are decorative, not patient data.</figcaption>
</figure>"""

def row(title, body, href=None, cta=None):
    more = f'<a class="more" href="{href}">{cta}</a>' if href else ""
    return f'<div class="row"><div>{title}</div><div><p>{body}</p>{more}</div></div>'

VIDEO_LIST = [
 ("anesthesia", "nexusai-anesthesia-qemu.mp4", "nexusai-anesthesia-poster.jpg", "Anesthesia monitoring screen (<code>monitor anesthesia_or demo</code>): live waveforms and vitals, with SpO2 dipping to 86 and the low-SpO2 alarm. All data comes from the built-in simulator."),
 ("ctg", "nexusai-ctg-qemu.mp4", "nexusai-ctg-poster.jpg", "CTG screen (<code>monitor ctg_monitor demo</code>): fetal heart rate over uterine activity, with event markers. All data comes from the built-in simulator."),
 ("endoscopy", "nexusai-endoscopy-qemu.mp4", "nexusai-endoscopy-poster.jpg", "GI endoscopy screen (<code>monitor endoscopy_gi demo</code>): a generated scope video beside sedation vitals and a procedure log. The AI-style boxes are a scripted demonstration, not a detector."),
 ("icu", "nexusai-icu-qemu.mp4", "nexusai-icu-poster.jpg", "Intensive care bedside screen (<code>monitor icu_bedside demo</code>): arterial and central pressures, urine output and two running infusions. All data comes from the built-in simulator."),
 ("templates", "nexusai-templates-qemu.mp4", "nexusai-templates-poster.jpg", "GUI templates typed as sentences at the console, with no model loaded: a 3D viewer, a form beside a spinning 3D preview, a registration form, a calculator, a checklist, a stopwatch and a status board, all NXUI windows in the Inter UI font."),
 ("colon3d", "nexusai-colon3d-qemu.mp4", "nexusai-colon3d-poster.jpg", "Inside a colon, in a window on the device (typed at the console as <code>write a gui 3d viewer app that shows a colon</code>): the view looks along the folded lining, lit like an endoscope, and is rolled, tilted and zoomed from the keyboard. The shape and the lining are generated in code as an illustration; this is not an endoscopy image, an anatomical reference or patient data."),
 ("organ3d", "nexusai-organ3d-qemu.mp4", "nexusai-organ3d-poster.jpg", "A textured 3D organ in a window (typed at the console as <code>write a gui 3d viewer app that shows a bladder</code>): a bladder with a generated tissue surface spins, stops, is turned and tilted with the arrow keys and zoomed. The shape and surface are generated in code as an illustration; it is not an anatomical reference or patient data."),
 ("console", "nexusai-console-qemu.mp4", "console-poster.jpg", "The console, security and agent features"),
 ("ai", "nexusai-ai-5b.mp4", "ai-poster.jpg", "AI on the RK3588, recorded from the serial console: Qwen2.5 1.5B answers at 19.2 tokens per second with no cloud call, then the on-device planner writes a plan and runs both steps. Long waits are shortened in the video; the times shown are real."),
    ("moe", "nexusai-moe-5b.mp4", "moe-poster.jpg", "A mixture-of-experts model on the RK3588, recorded from the serial console: OLMoE-1B-7B (2-bit expert pack, 2.1 GB resident) loads in about 35 seconds, passes a pooled-vs-serial check, and answers at 18.3 tokens per second. Long waits are shortened in the video; the times shown are real."),
    ("editor-ai", "nexusai-editor-ai-5b.mp4", "editor-ai-poster.jpg", "Ask AI in the editor on the RK3588, recorded from the serial console: ^T asks the on-device model for a function, the change is shown line by line before anything is written, accepted with y, saved, and the script runs. Long waits are shortened in the video; the times shown are real."),
    ("agents", "nexusai-agents-5b.mp4", "agents-poster.jpg", "The agent on the RK3588, recorded from the serial console: <code>agent route</code> ranks the tools and skills for a request, then a plain-English request is planned into two steps (firewall status, agent status), both run, and the model summarizes the result. Long waits are shortened in the video; the times shown are real."),
    ("monitor", "nexusai-monitor-5b.mp4", "monitor-poster.jpg", "Watching the system on the RK3588, recorded from the serial console: <code>mem</code> and <code>free</code> show RAM, the model memory pool and every service, a short local inference runs, and <code>htop</code> shows CPU load, memory and each kernel service&rsquo;s CPU, memory and restart count. Long waits are shortened in the video; the times shown are real."),
    ("workflows", "nexusai-workflows-qemu.mp4", "workflows-poster.jpg", "Agent workflows under QEMU: <code>agent workflow list</code> shows the built-in workflows, three are queued (log review, firewall audit, error triage) and start when the console is idle, and <code>agent status</code> and <code>agent journal</code> show the result. Recorded under QEMU, not on the board; waits are shortened."),
 ("python", "nexusai-python-qemu.mp4", "python-poster.jpg", "Python on the device: numpy, pandas and scripts"),
 ("gui", "nexusai-gui-4k.mp4", "gui-poster.jpg", "The graphical interface at 4K (3840 x 2160). The RK3588 supports up to 60 Hz."),
]
VIDEO_META = {
 "anesthesia": ("Anesthesia monitoring screen", "Medical screens"), "ctg": ("CTG screen", "Medical screens"),
 "endoscopy": ("GI endoscopy screen", "Medical screens"), "icu": ("Intensive care bedside screen", "Medical screens"),
 "templates": ("GUI templates from a sentence", "Graphics"), "colon3d": ("Inside a colon, in 3D", "Graphics"),
 "organ3d": ("A textured 3D organ", "Graphics"), "gui": ("The graphical interface at 4K", "Graphics"),
 "console": ("Console, security and agent", "Console and AI"), "ai": ("AI on the RK3588", "Console and AI"),
 "moe": ("A mixture-of-experts model", "Console and AI"), "editor-ai": ("Ask AI in the editor", "Console and AI"),
 "agents": ("The agent plans and runs", "Console and AI"), "monitor": ("Watching the system", "Console and AI"),
 "workflows": ("Agent workflows", "Console and AI"), "python": ("Python on the device", "Console and AI"),
}
# Without JavaScript the recordings are a plain list; the script at the end of
# the home page turns them into one player with a list to pick from.
VIDEOS = "".join(f'<figure id="v-{k}" data-title="{VIDEO_META[k][0]}" data-group="{VIDEO_META[k][1]}" data-where="{"the RK3588" if v.endswith("-5b.mp4") else "QEMU" if v.endswith("-qemu.mp4") else ""}"><video controls preload="none" poster="media/{p}" width="1280" height="720"><source src="media/{v}" type="video/mp4"></video><figcaption>{c}</figcaption></figure>' for k, v, p, c in sorted(VIDEO_LIST, key=lambda r: ["Medical screens", "Graphics", "Console and AI"].index(VIDEO_META[r[0]][1])))

# Shown on the home page and on Get started (the links point at the latter).
NEW_APP = f"""<section id="new-app">
<h2>Build an app with your AI coder</h2>
<p>The <a href="#vscode">VS Code extension</a> can assemble an app from a GUI template, Python libraries and agent skills, and hand it to the coding agent in your editor. The agent writes the code; you review it and deploy it.</p>
<ol>
<li>Open the NexusAI OS repository root in VS Code and select the <strong>NexusAI OS</strong> icon in the Activity Bar. Under <strong>Device and Apps</strong>, choose <strong>New App (template + libraries + skills)</strong>. The same command is in the Command Palette as <code>NexusAI OS: New App from Template, Libraries and Skills</code>.</li>
<li>Answer five questions: a name, what the app should do, the GUI template to start from (or none), the Python libraries the app may import, and the agent skills to check the device with.</li>
<li>The extension creates <code>examples/nxtools/&lt;name&gt;/</code> with <code>main.py</code> (the template with its default values, so it already opens a window), <code>APP_BRIEF.md</code> (the task and the chosen parts), <code>AGENTS.md</code> and <code>CLAUDE.md</code> (rules for the coding agent), then opens the brief and copies a one-line prompt.</li>
<li>Paste the prompt into Claude Code or another coding agent. It reads the brief and changes <code>main.py</code> to do the task.</li>
<li>Choose <strong>Check App Project</strong>. It refuses a leftover placeholder, a syntax error and an import the brief does not list.</li>
<li>Review the change. Then choose <strong>Deploy and Run MicroPython Tool</strong> on the folder, or run the command from the brief:</li>
</ol>
<pre><code>python3 tools/nxdev.py tool push &lt;name&gt; examples/nxtools/&lt;name&gt;/ --run</code></pre>
<p>Without the editor, the same steps are <code>list-app-parts</code>, <code>new-app</code> and <code>check-app</code> of <code>node tools/vscode-nexusai/src/cli.js</code>.</p>
<p>The device address comes from the extension settings; the defaults point at QEMU on <code>127.0.0.1</code>, port 2222. Templates live in <code>assets/gui_templates/</code>, library reference pages in <code>docs/python_api/</code> and skills in <code>.agents/nexusai/skills/</code>. <a class="more" href="{R}tools/vscode-nexusai/README.md">Read the extension guide</a>.</p>
</section>"""

RATTLE = f"""<section id="rattle">
<h2>Write an app in Rattle</h2>
<p>Rattle is Anthropic&rsquo;s new Rust-like language with dependent types, released as a research preview. You can compile a Rattle program on your PC and run it on the device in the same sandbox as Rust apps. This is an experiment, tested under QEMU; if you try it on a board, tell us how it went.</p>
<p>You need Docker, <code>zstd</code> and about 1.5 GB of disk. The first build downloads the compiler, about 1.1 GB; later builds take seconds.</p>
<ol>
<li><strong>Write it.</strong> An app is a folder with <code>src/main.rt</code>, and the folder&rsquo;s name is the app&rsquo;s name. Save this as <code>myapp/src/main.rt</code>:
<pre><code>#![dialect(Rust)]

fn main() {{
    let name = std::env::args().nth(1).unwrap_or(String::from("world"));
    println!("Hello, {{name}}, from Rattle");
}}</code></pre></li>
<li><strong>Build it.</strong> The result is <code>target/nxapps/myapp.wasm</code>.
<pre><code>make rattle-build APP=myapp</code></pre></li>
<li><strong>Send it to the device and run it.</strong> The current Orange Pi 5B and 5 Plus images already contain the sandbox. Do the <a href="{R}docs/development/remote-developer-tool.md">one-time SSH key setup</a>, then use your board&rsquo;s address:
<pre><code>python3 tools/nxdev.py --host 192.168.1.50 --port 22 --user admin \\
  --identity ~/.ssh/nexusai_admin --known-hosts ~/.ssh/nexusai_known_hosts \\
  app push myapp target/nxapps/myapp.wasm --run -- Ada</code></pre></li>
<li><strong>Run it again.</strong> Type <code>app run myapp Ada</code> on the device&rsquo;s console.</li>
</ol>
<p><strong>Try the examples.</strong> <code>make rattle-examples</code> builds them: <code>tally</code> takes arguments, <code>speed</code> times three small jobs, <code>guess</code> is a console game, <code>peak</code> has a proved contract, and <code>readings</code> and <code>notes</code> work with files. An app that uses files needs a signed manifest; the guide shows how to make one.</p>
<h3>State what your code must do, and check it</h3>
<p>Rattle lets you write a contract on a function and have the compiler check a proof of it. Start an app that already has one, then change it:</p>
<pre><code>make rattle-new APP=examples/rattleapps/myapp
make rattle-prove APP=examples/rattleapps/myapp</code></pre>
<p>The check needs 3 GB more disk and about 3 GB of memory in Docker. It covers your source code, not the module that runs on the device, where the sandbox confines the app. The VS Code extension has the same steps as commands, and the <code>nexusai-rattle</code> skill guides Claude Code, Codex and Kimi Code through them. <a class="more" href="{R}docs/development/rattle-apps.md">Read the Rattle apps guide</a> or <a href="{R}examples/rattleapps/README.md">browse the examples</a>.</p>
</section>"""

def news(title, body, k, href, cta, href2=None, cta2=None):
    more = f' · <a href="{href2}">{cta2}</a>' if href2 else ""
    return f'<article><h3>{title}</h3><p>{body}</p><p class="nfoot">{tag(k)} <a href="{href}">{cta}</a>{more}</p></article>'

_NEWS = [
 news("Ask for a patient&rsquo;s lab results in plain words", "Ask the device &ldquo;What is the last potassium of the patient Miller?&rdquo; and it looks up the answer on the hospital&rsquo;s servers. You see the lab records with reference ranges and, where possible, a one-sentence answer that matches them. It can only read, never change anything. An administrator must turn it on, and only a signed-in clinician can ask. Questions and answers are not stored. This is experimental: so far it has run only in QEMU with made-up patients. To try it on an Orange Pi 5B or 5 Plus, your own computer can play the hospital.", "qemu", "medical.html#try-hospital", "Try it on a board", R + "docs/development/medical-remote.md#ask-the-agent", "Guide"),
 news("Send readings to the hospital record", "Take readings from a medical device, such as a pulse oximeter, and file them in the hospital&rsquo;s patient record (EHR). A clinician picks the readings, checks that patient and values are right, and types <code>yes</code>. Nothing is sent without that. The device must speak IEEE 11073; the record system can use " + MED_SEND_PROTO + ". This is experimental: it is off by default, not in the ready-made images, and " + MED_SEND_TESTED + ".", MED_SEND_TAG, "medical.html#send-results", "How it works", R + "docs/development/medical-send.md", "Guide"),
 news("Use the hospital&rsquo;s own sign-in for patient data", "Apps that read patient data from the device over FHIR can now be required to sign in through the hospital&rsquo;s own SMART server. Staff keep the login they already have, and each app sees only the types of record it was given access to. The app still needs its client certificate as well. This is off until an administrator loads a signed settings file. Tested in QEMU, and with sign-ins from a Keycloak server on a development computer, but not yet with a hospital&rsquo;s server.", "qemu", "medical.html", "What each listener does", R + "docs/development/medical-listeners.md", "Set it up"),
 news("Your app hears when a patient record changes", "Your Python app is told when a patient record on the device changes, so it does not have to keep asking. The notice says which record was created, changed or removed, but holds no values; the app then reads the record itself. The changes come from HL7 messages and IEEE 11073 devices, and the functions are <code>fhir.open()</code> and <code>fhir.kept()</code>. An administrator turns it on for each source. Scripts started by the agent are refused.", "qemu", "medical.html", "What each listener does", R + "docs/development/medical-listeners.md", "Example app"),
 news("See how far an exam is", "See next to each order whether the exam has started, finished or been stopped. The scanner reports this itself, over DICOM MPPS. The report never changes the order. An administrator can choose to hide finished exams from the worklist; this is off by default. Tested in QEMU with the pynetdicom toolkit, not yet with a real scanner.", "qemu", "medical.html", "What each listener does", R + "docs/medical-protocols.md", "Protocol guide"),
 news("Run a model whose weights are only -1, 0 or +1", "Run BitNet b1.58 2B4T, a model with 2 billion parameters, from a file of only 860 MB. It is that small because its layer weights take just three values, and they are kept exactly as trained. In QEMU it writes the same text as the reference. It runs on the CPU only, reads long prompts slowly, and has not run on a board yet.", "qemu", R + "docs/architecture/llm-runtime.md", "How to build the pack"),
 news("Store CT, MR and other images, and get them back", "Send CT, MR, ultrasound, X-ray, endoscopy and other images to the device, and your app can read them. Structured reports, ECG and other waveforms, and radiotherapy objects are kept too. Permitted clients can fetch the images again, byte for byte as they arrived. An administrator must turn fetching on; it is off by default. The device speaks DICOM, including JPEG-LS and JPEG 2000 files and C-GET. Tested in QEMU with the independent pynetdicom toolkit.", "qemu", "medical.html", "What each listener does", R + "docs/medical-protocols.md", "Protocol guide"),
 news("Look up patients on a hospital&rsquo;s servers", "Look up patients, stays, observations and orders on a hospital&rsquo;s own servers, from the console or a Python app. The device only reads and never writes there. Every connection is recorded in its audit log. An administrator sets up each server with its certificate and turns reading on. It works with FHIR and HL7 servers. Tested in QEMU against test servers from the repository, with made-up data.", "qemu", "medical.html#hospital-servers", "How it works", R + "docs/python_api/fhir.md", "Python functions"),
 news("Let other systems read patient data over FHIR", "Other systems can ask the device for the patients, stays, results and orders it has received over HL7. Each record names who sent it. An administrator turns this on; it is off by default. We checked the answers with the standard tools: the HL7 validator finds no errors against US Core 6.1.0, and 57 required tests of the Inferno US Core suite pass. Both ran on a development computer with made-up data.", "qemu", "medical.html", "What each listener does", R + "docs/development/medical-listeners.md", "Try the listeners"),
 news("Ask the device about itself", "Type &ldquo;is the wifi connected&rdquo; or &ldquo;are any medical devices connected&rdquo; and get the answer at once, without waiting for a model. The console runs the read-only tool that knows. The agent can also see whether the medical connections and sensors are working, as status and counts. It cannot see the patient data they receive.", "qemu", R + "docs/development/agent-harness.md", "Agent harness guide"),
 news("Your own product image from one file", "Turn NexusAI OS into your own product. Put the name, logo, startup app, AI models and network into one <code>vendor.yaml</code>, and one command builds the image for the Orange Pi 5B or 5 Plus. The repository has an example that boots in QEMU.", "qemu", "vendors.html", "How it works"),
 news("Download a ready-made image", "Start without building anything. There are images for the Orange Pi 5B and 5 Plus, with or without the AI models. <code>python3 tools/get_image.py orangepi-5b</code> downloads one, joins its parts and checks it.", "impl", "images.html", "Choose an image"),
 news("Develop from VS Code", "Build the OS, run it in QEMU and send apps to a device without leaving your editor. Install <strong>NexusAI OS Development Tools</strong> from the Marketplace inside VS Code. It also creates Python apps, Rattle apps and signed drivers. To start, clone the repository and open it in VS Code.", "impl", VSX, "Get the extension", "get-started.html#vscode", "How to set it up"),
 news("Let AI watch live video", "Connect a video source to the Orange Pi 5 Plus, and a vision model checks its frames while the picture keeps playing. An app draws what the model found on top. Start it with <code>detect on source=view run=core</code> and read the results in Python with <code>cv2.detections()</code>. The example app comes with small stand-in models, ready to be replaced with yours.", "5b", "#live-video", "How it works", R + "examples/nxtools/hdmi-detect-gui", "The example app"),
 news("Wi-Fi works on the Orange Pi 5 Plus", "Use the Orange Pi 5 Plus without a network cable. Its own Wi-Fi card joins WPA2 and WPA3 networks. Type <code>wifi connect</code> on the console, or give the network to the flash command and the board joins when it starts.", "5b", "get-started.html#orangepi-5-plus-wifi", "Connect to Wi-Fi", R + "docs/development/wifi-5-plus.md", "Wi-Fi guide"),
 news("Write an app in Rattle", "Try Anthropic&rsquo;s new Rust-like language on the device. You compile a Rattle program on your PC and start it with <code>app run</code>, in the same sandbox as Rust apps. You can also state what a function must do and check the proof of your source on the PC. With a signed manifest the app can keep files in its own folder. This is an experiment.", "qemu", "get-started.html#rattle", "Write your first one", R + "examples/rattleapps/README.md", "The examples"),
 news("Runs on the Orange Pi 5 Plus", "Try NexusAI OS on an Orange Pi 5 Plus without touching what is installed on it. Put the SD card in and the board starts NexusAI OS; take it out and the system on the eMMC starts as before. One command builds and writes the card, with the same models as the Orange Pi 5B.", "5b", "get-started.html#orangepi-5-plus", "Write the card"),
 news("Show an HDMI source and draw on top of it", "Plug a camera or computer into the HDMI input of the Orange Pi 5 Plus and see it on the screen, up to 4K at 60 Hz. Type <code>camera stream</code>, and the screen follows the input&rsquo;s mode. Your own window or Python app can draw boxes, lines and text over the live picture.", "5b", R + "docs/gui/nxui.md", "NXUI reference"),
 news("An agent that tries again", "When a step fails, the agent looks for another way instead of giving up. By default it decides one step at a time, and you can have it plan the rest again instead. You set the limits, and before a new step that changes something it waits for you to type yes. A bench measures how well this works with a real model. Agents in a package can follow playbooks and pass messages to each other.", "qemu", R + "docs/development/agent-harness.md", "Agent harness guide"),
 news("Use more of Python&rsquo;s standard modules", "Your scripts can import <code>math</code>, <code>re</code>, <code>random</code>, <code>collections</code>, <code>hashlib</code> (SHA-256) and <code>base64</code> on the device, under their usual names. The reference page lists what each one holds.", "qemu", R + "docs/python_api/stdlib.md", "Standard modules"),
 news("Receive very large images and bursts of messages", "Send the device images of more than 2 GB. It writes them to disk while they arrive, so only free space sets the limit. DICOM objects of 1 GiB and 2.1 GiB were stored and compared after a restart. A sender can also send many HL7 messages back to back, and each one gets its answer.", "qemu", "medical.html", "What each listener does", R + "docs/medical-protocols.md", "Protocol guide"),
 news("Connect Bluetooth sensors and company Wi-Fi", "Find, pair and read Bluetooth Low Energy sensors from the console or from Python. Only the secure pairing method, LE Secure Connections, is accepted. The Orange Pi 5 Plus can also sign in to company Wi-Fi (WPA2/3-Enterprise). Bluetooth is tested in QEMU with a simulated radio, and the Wi-Fi sign-in on a computer; board runs are next.", "qemu", R + "docs/development/bluetooth.md", "Bluetooth guide", R + "docs/development/wifi-enterprise.md", "Enterprise Wi-Fi guide"),
 news("Check and repair the filesystem", "Check whether the device&rsquo;s storage is healthy, and repair it without deleting a file. <code>fs check</code> reads the filesystem&rsquo;s records back and verifies them. <code>fs repair</code> corrects its tables. It never writes to a volume that did not mount.", "qemu", R + "docs/architecture/efs2-format-v6.md", "EFS2 format reference"),
 news("Start an app at power-on, manage devices with a signed file", "Have your app start by itself when the device is switched on. <code>startup set &lt;app&gt;</code> chooses it, and you have five seconds to cancel at each start. For more devices, write one signed file that sets this app, lists the apps a device must have and can carry a one-time command. The device checks the signature, applies the file without a sign-in and writes a report. There is no management server.", "qemu", R + "docs/development/mdm.md", "Management profile guide"),
 news("Be sure which server the device talks to", "The device can check a server&rsquo;s whole certificate chain before it sends any data, up to an authority you choose for that server. If a certificate is no longer safe, block it with <code>server-pin revoke-cert</code>. It is then refused, even if you had pinned it before.", "qemu", R + "docs/security/OUTBOUND_TLS_SERVER_AUTH.md", "How servers are authenticated"),
 news("Watch the medical connections at work", "Four short recordings show the device talking to medical systems, in QEMU with made-up data. It keeps a list of beds, orders and results from HL7 messages. It stores DICOM images and answers searches for them. It keeps the measurements that IEEE 11073 devices send. Over FHIR it describes itself and checks such a description when you send it one.", "qemu", "medical.html#listener-examples", "Watch the recordings", R + "docs/medical-protocols.md", "Protocol guide"),
 news("See AI results on the exact frame they belong to", "Turn on <code>detect</code>, and boxes, masks and captions appear on the same frame the model looked at, never on a later one. If the results fall behind, the screen says so, and after half a second it removes them. Python apps read the same results with <code>cv2.detections()</code>. A ready-made template and a VS Code skill help you build such a screen.", "qemu", R + "docs/gui/nxui.md", "NXUI reference"),
 news("Prove that a recording was not altered", "Record the camera with <code>rec source</code>, and a reviewer can later check that nothing was changed. The frames are kept unmodified, each with its own SHA-256, chained together and signed with a key that belongs to the device. Boxes and other drawings go on a copy, never on the camera picture.", "qemu", "features.html", "All features"),
 news("Let a second device take over", "Connect several devices to one Ethernet network, and when the one in charge stops answering, a standby takes over. The group elects one leader, which alone runs the service address, the medical connections and the screen. The others stand by and say so on their screens. A leader that loses the group lets go of its outputs and closes its sessions.", "qemu", R + "docs/development/redundancy-group.md", "Redundancy guide"),
 news("See every exchange with the outside", "Look up when the device talked to a language model, the network, a USB device or the agent, and how much was exchanged. Type <code>log io</code>. The log never holds the prompt, the answer or a file name, and the device can check that no row was altered.", "qemu", R + "docs/security/INTERACTION_LOG.md", "Interaction log notes"),
 news("Deploy an agent workflow as a file", "Teach the agent a workflow by writing one file. Write it in JSON or YAML on your PC, check it and send it to a running device with <code>nxdev workflow push</code>. A package can hold several tools, skills, workflows and policies together. A policy can only narrow what the agent may do, never widen it.", "qemu", R + "docs/development/workflows.md", "Workflow guide", R + "docs/development/packages.md", "Package guide"),
 news("Build an app with your AI coder", "Describe an app and let your coding agent write it. A command in the VS Code extension picks the parts the OS already has: a screen template, Python libraries and agent skills. It then writes a brief for Claude Code or another coding agent. You review the result and send it to QEMU or a board.", "impl", "get-started.html#new-app", "How to use it", R + "tools/vscode-nexusai/README.md", "Extension guide"),
 news("Answers start sooner", "The first word of an answer arrives sooner, because the device now reads your prompt about nine times faster. On the RK3588, Qwen2.5 1.5B reads about 290 tokens per second (288 measured at 92 tokens, 293 at 178), up from about 32. Very long prompts are slower: about 218 tokens per second at 694 tokens. The AI accelerator now reads many tokens at once. Each time a model loads, the device checks this fast path bit for bit against its reference and turns it off if they differ.", "5b", R + "docs/npu/BATCHED_PREFILL_GEMM.md", "Batched prefill notes"),
 news("Add a driver without rebuilding the OS", "Write a driver in C or Rust, sign it on your PC and send it to a running device. The device finds the part when you plug it in and notices when you unplug it. It looks only at the bus addresses named in the signed package. Small I²C drivers run in their own address space. Native kernel modules work too, but they have full privileges. The driver library page lists packages to download.", "qemu", "drivers.html", "Driver library", R + "docs/development/loadable-drivers.md", "Driver guide"),
 news("Signatures made to resist quantum computers", "Remote logins, TLS connections, updates and signed settings now use signatures designed to withstand quantum computers. SSH and TLS 1.3 prove identity with ML-DSA-65, next to the hybrid post-quantum key exchange they already used. Updates, signed configuration, policies and attestation require it by default. The older algorithms alone work only in a special migration build, never as an automatic fallback.", "qemu", R + "docs/compliance/CRYPTO_MODULE_STATEMENT.md", "Cryptography statement"),
 news("Talk to the device", "Speak to the device in English and hear it answer. <code>listen</code> turns speech into text, <code>say</code> speaks a text, and <code>audio.talk()</code> joins both with the language model. It all runs on the device, with Whisper-tiny for listening, and nothing goes to a remote model unless you allow it. Scripts can use WAV files or audio held in memory.", "impl", R + "docs/python_api/audio.md", "Audio API"),
 news("Give urgent tasks priority", "Native tasks now have priorities, so the urgent ones run first and equal ones take turns. User processes can also be interrupted for a more urgent one; this is optional. Tasks can send each other messages, wait for notifications, share resources through mutexes and semaphores, and run on one-shot or repeating timers.", "qemu", R + "docs/architecture/interfaces.md", "Kernel and RTOS interfaces"),
 news("Run your own compiled programs", "Copy a compiled AArch64 program to the device and start it with <code>rtos exec &lt;path&gt;</code>. It runs in its own address space, and you are back at the console when it exits. The file must be a static ELF, and it gets a 64 KiB stack. A test in QEMU runs a real program and checks task switching, message order and the SIMD registers.", "qemu", R + "docs/architecture/interfaces.md", "ELF launch and process contract"),
 news("Decide exactly who may connect", "Only the clients you approved can connect to the medical services, each with its own permissions. Being on the same network is not enough. Remove a client, and its open sessions close. In the certificate service, two people must approve every new client or wider permission. If the policy is damaged, nobody gets in. On the device itself, operators can only make the rules stricter.", "qemu", R + "docs/security/ZERO_TRUST_USAGE.md", "Zero Trust usage guide"),
    news("Ask AI in the editor", "Press ^T in <code>edit</code> or <code>nano</code> and ask the on-device model to write or fix code. You see the change line by line, and the file stays as it is until you accept. ^Z takes the change back in one step.", "5b", R + "HANDBOOK.md", "Handbook"),
    news("Faster than the chip maker&rsquo;s own software", "On the RK3588, the Qwen2.5 1.5B model now writes about 19 tokens per second, roughly 14 words. That is about 15% faster than Rockchip&rsquo;s own software with the same full model. Ollama is faster (22.6), because it runs a smaller, 4-bit version of the model. The larger OLMoE model writes about 18 tokens per second.", "5b", R + "docs/architecture/llm-runtime.md", "LLM runtime notes"),
 news("Plug-and-play sensors", "Connect a sensor to a serial port, confirm it, and its readings appear on the monitoring screens. The sensor describes itself, so you need no driver. The readings are marked unverified and never raise alarms. For sensor makers there is an open-source kit (MIT) with a C header and a checker for the protocol, NXSS 1.", "qemu", R + "docs/architecture/nxss-sensor-protocol.md", "NXSS sensor protocol"),
 news("Train on the device, or bring your scikit-learn model", "Train a model on the device itself, fill in missing values, compare settings with cross-validation and grid search, and save it to the encrypted filesystem. Or train with scikit-learn on your PC or Mac and convert the finished model. The converter covers linear, kernel, tree and ensemble models, KNN, Naive Bayes, IsolationForest and Gaussian processes, and is checked to give matching numbers. Signed models from a PC can only predict, not train further.", "qemu", R + "tools/sklearn_export.py", "PC/Mac converter", R + "docs/python_api/sklearn.md", "Scikit-learn API and support matrix"),
 news("Your own fonts, and sharper numbers", "Add your own fonts to the device. Inter is now the default for windows and templates. Large numbers on the monitoring screens have smooth edges, so they stay crisp. They still use the built-in font.", "qemu", R + "docs/gui/fonts.md", "Font guide"),
 news("Show 3D models and read barcodes", "Put a rotating 3D model into any window, or read a barcode with the camera. The examples include a bladder seen from outside and the lining of a colon from inside. The scanner template reads QR, Code 128, EAN-13 and UPC-A codes. Both are widgets of NXUI, the GUI language: <code>view3d</code> and <code>camera</code>.", "qemu", R + "docs/gui/nxui.md", "NXUI reference"),
 news("Certificates you can trust", "Give the device a signed list of the certificates it may encrypt for. It accepts the list only after checking it against a root key that is kept offline. A bad signature or an older list is refused, and the accepted list survives a restart. A separate certificate service issues and signs these lists.", "qemu", R + "docs/architecture/cert-sync.md", "Certificate sync"),
 news("Safety link for bedside monitors", "In an intensive-care monitor, a separate safety chip decides the alarms, not the main system. NexusAI OS now talks to that chip and shows its values and alarm bar exactly as the chip words them. So far this has run only with an emulated chip in QEMU.", "qemu", R + "docs/architecture/safety-host-link.md", "Safety host link"),
 news("Connect to servers over HTTP/3", "The device can now call servers over HTTP/3 (QUIC), next to HTTP/2 and HTTPS. Certificate pinning works there too.", "5b", R + "docs/architecture/http3-client.md", "HTTP/3 client notes"),
 news("100 ready-made medical screens", "Open a finished screen instead of drawing one: 48 for patient monitoring, 22 for ultrasound and video, and 30 forms. Describe a change in a sentence with <code>monitor &lt;words&gt;</code>, and the on-device AI adapts the screen. A built-in simulator supplies the values. Alarm limits can only be made stricter, and every change is recorded.", "qemu", R + "docs/medical-gui.md", "Medical GUI guide"),
 news("Describe a window in a few lines", "Write a window as a short indented list, and the device checks it and lays it out. Because the text is short, even a small on-device model can write a screen quickly: it takes 52% fewer tokens than the same window in JSON. The language is called NXUI, and all 26 built-in templates use it.", "5b", R + "docs/gui/nxui.md", "NXUI reference"),
 news("Run a 7-billion-parameter model on the board", "OLMoE-1B-7B runs on the RK3588, although it is far larger than the usual on-device model. It is a mixture of experts: for each token only a few parts of the model do the work. Those parts are packed into 2 or 3 bits per weight and shared out across the CPU cores.", "5b", R + "docs/architecture/llm-runtime.md", "LLM runtime notes"),
 news("Run Rust apps safely", "Build an ordinary Rust program for <code>wasm32-wasip1</code> and start it with <code>app run</code>. It runs in a sandbox with limits on memory and time. By itself it can only compute and print; anything more needs a signed permission.", "qemu", R + "docs/development/rust-apps.md", "Rust apps guide"),
 news("Run modern vision models", "Bring a Vision Transformer or a ResNet-style network to the device. NXGraph, the format for vision models, now covers the operations they need, such as attention. Pathology models such as Prov-GigaPath can be converted. On a development computer their compact int8 version stays very close to the original, with a cosine similarity above 0.995.", "impl", R + "docs/npu/nxgraph.md", "NXGraph specification"),
 news("Copy recordings to a PC", "Plug the device into a PC and it appears as a USB drive with your recording on it. First an administrator or clinician releases the recording and signs in. The file is an encrypted zip (AES-256), and the device shows its passphrase once. The PC can only read, the session times out, and every file sent is recorded.", "qemu", R + "HANDBOOK.md", "Handbook"),
]
NEWS = "".join(_NEWS)
NEWS_TOP = "".join(_NEWS[:9])
NEWS_REST = "".join(_NEWS[9:])

def panel(name, lead, facts, href, cta):
    li = "".join(f"<li>{x}</li>" for x in facts)
    return f'<div class="panel" data-panel="{name}"><h3>{name}</h3><p>{lead}</p><ul>{li}</ul><p><a class="more" href="{href}">{cta}</a></p></div>'

INSIDE = "".join([
 panel("AI that runs on the device", "Language, vision and speech models run on the board&rsquo;s NPU and CPU, with no cloud call.", ["Qwen2.5 1.5B writes 19.2 tokens per second on the RK3588", "OLMoE-1B-7B, a 7-billion-parameter model, runs on an 8 GB board", "A general model, a planner and a code model stay loaded together", "Whisper speech-to-text and spoken answers", "Vision Transformers and CNNs through NXGraph"], "features.html#llm", "How the console LLM works"),
 panel("An agent with limits you set", "It turns a request into a checked plan and acts only as far as the autonomy mode you choose allows.", ["Four autonomy modes: <code>off</code>, <code>advisory</code>, <code>staged</code> and <code>full</code>", "Plans of at most six steps, checked by a strict parser before anything runs", "Tools and skills are files you can edit on a running device", "Deploy a workflow as one JSON or YAML file", "Every tool, skill or prompt change is a row in the audit log"], "features.html#agent", "The agent"),
 panel("Medical screens, ready made", "Monitoring screens, forms and tools that the operator or the on-device AI can open or change from a sentence.", ["100 screens: 48 patient-monitoring layouts, 22 ultrasound and video views and 30 forms", "A built-in simulator drives them", "Alarm-limit settings can only be tightened, with every change audited", "NXUI takes 52% fewer tokens than the same window in JSON", "3D views, live camera panes and a barcode reader"], "features.html#gui", "Graphics and GUI"),
 panel("Medical protocols built in", "Four listeners in the kernel, each requiring mutual TLS.", ["FHIR: patients, stays, results and orders, checked with the HL7 validator", "HL7 over MLLP: admissions, orders and results", "DICOM: stores CT, MR, ultrasound and other images, finds them and returns them", "An IEEE 11073 manager that keeps the measurements it decodes", "Python scripts can read whole messages from the listeners", "Read-only look-ups on a hospital's FHIR and HL7 servers", "Experimental: ask the on-device agent for a patient's results", "Experimental: a clinician sends device readings to an EHR"], "medical.html", "Medical protocols"),
 panel("Security on by default", "The default posture is a device that handles protected health information.", ["TLS 1.3 only, with X25519 + ML-KEM-768 key exchange and ML-DSA-65 signatures", "File contents and metadata encrypted at rest", "A hash-chained audit log the device checks with <code>audit verify</code>", "Named roles, password plus a one-time code, and key-only SSH", "Signed A/B updates with rollback and replay protection"], "#patient-data", "Protecting patient data"),
 panel("A platform to build on", "Write apps, drivers and screens on your PC and push them to a running device.", ["Python on the device, with numpy, pandas and scikit-learn modules", "Rust apps, and experimental Rattle apps, in a metered sandbox with signed grants", "Signed C or Rust drivers loaded without rebuilding the OS", "A VS Code extension and ten development skills for coding assistants", "Boots in QEMU, so no board is needed to start", "One command writes a card for the Orange Pi 5B or 5 Plus"], "get-started.html", "Get started"),
])

BOARDS = "".join([
 news("Rockchip RK3588 and RK3588S", "The chips the project is developed and measured on, with NPU, display, camera, USB and Ethernet drivers.", "5b", "get-started.html", "Build and write an image"),
 news("Orange Pi 5 Plus", "Boots from an SD card and leaves the system on its eMMC in place. Wi-Fi, HDMI input, real-time video streaming and AI screening of the live frames work.", "5b", "get-started.html#orangepi-5-plus", "Write the card", HW, "Send a bring-up report"),
 news("Orange Pi 5 Ultra, AI Station", "Board profiles exist. Run one and report what works.", "unv", HW, "Send a bring-up report"),
 news("Raspberry Pi", "Pending: the profile builds and is waiting for someone with the board.", "scaf", HW, "Send a bring-up report"),
 news("Arduino Ventuno Q", "Pending: the profile builds and is waiting for someone with the board.", "scaf", HW, "Send a bring-up report"),
 news("TI AM62x", "Pending: the profile builds and is waiting for someone with the board.", "scaf", HW, "Send a bring-up report"),
 news("QEMU <code>virt</code>", "The reference platform. Everything starts here, so no hardware is needed to contribute.", "qemu", "get-started.html", "Get started"),
])

# Progressive enhancement only: with scripts off, every panel and every
# recording is on the page in order.  No external resource is loaded.
HOME_JS = r"""<script>
(function () {
  function each(list, fn) { Array.prototype.forEach.call(list, fn); }
  each(document.querySelectorAll('[data-tabs]'), function (box, n) {
    var panels = box.querySelectorAll('[data-panel]'), btns = [];
    var bar = document.createElement('div');
    bar.className = 'tabbar'; bar.setAttribute('role', 'tablist'); bar.setAttribute('aria-label', box.getAttribute('data-tabs'));
    if (/\bside\b/.test(box.className)) bar.setAttribute('aria-orientation', 'vertical');
    function show(i, focus) {
      each(panels, function (p, j) { p.hidden = j !== i; btns[j].setAttribute('aria-selected', j === i ? 'true' : 'false'); btns[j].tabIndex = j === i ? 0 : -1; });
      if (focus) btns[i].focus();
    }
    each(panels, function (p, i) {
      var b = document.createElement('button');
      b.type = 'button'; b.id = 'tab-' + n + '-' + i; b.setAttribute('role', 'tab'); b.textContent = p.getAttribute('data-panel');
      if (!p.id) p.id = 'panel-' + n + '-' + i;
      p.setAttribute('role', 'tabpanel'); p.setAttribute('aria-labelledby', b.id); b.setAttribute('aria-controls', p.id);
      b.addEventListener('click', function () { show(i); });
      b.addEventListener('keydown', function (e) {
        var k = panels.length, to = { ArrowRight: i + 1, ArrowDown: i + 1, ArrowLeft: i - 1, ArrowUp: i - 1, Home: 0, End: k - 1 }[e.key];
        if (to !== undefined) { e.preventDefault(); show((to + k) % k, true); }
      });
      btns.push(b); bar.appendChild(b);
    });
    box.insertBefore(bar, box.firstChild); box.className += ' on'; show(0);
    /* a link to a panel (#antigravity) opens it */
    function open() { each(panels, function (p, i) { if (p.id && '#' + p.id === location.hash) { show(i); box.scrollIntoView(); } }); }
    window.addEventListener('hashchange', open); open();
  });
  var calm = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  if ('IntersectionObserver' in window && !calm) {
    document.documentElement.className += ' js';
    var seen = new IntersectionObserver(function (es) {
      each(es, function (e) { if (e.isIntersecting) { e.target.className += ' in'; seen.unobserve(e.target); if (e.target.count) e.target.count(); } });
    }, { rootMargin: '0px 0px -8% 0px', threshold: 0.05 });
    each(document.querySelectorAll('main > section:not(.hero), main > .stats'), function (el) { el.className += ' reveal'; seen.observe(el); });
    var stats = document.querySelector('.stats');
    if (stats) stats.count = function () {
      each(stats.querySelectorAll('strong'), function (n) {
        var m = /^([0-9]+(?:\.[0-9]+)?)(.*)$/.exec(n.textContent); if (!m) return;
        var end = parseFloat(m[1]), dec = (m[1].split('.')[1] || '').length, t0 = null;
        n.setAttribute('aria-label', n.textContent);
        function tick(t) {
          if (t0 === null) t0 = t;
          var k = Math.min(1, (t - t0) / 900), v = end * (1 - Math.pow(1 - k, 3));
          n.textContent = (k < 1 ? v.toFixed(dec) : m[1]) + m[2];
          if (k < 1) requestAnimationFrame(tick);
        }
        requestAnimationFrame(tick);
      });
    };
    var links = document.querySelectorAll('.toc a'), marks = [];
    each(links, function (a) { var s = document.getElementById(a.getAttribute('href').slice(1)); if (s) marks.push([s, a]); });
    var here = new IntersectionObserver(function (es) {
      each(es, function (e) { if (e.isIntersecting) each(marks, function (m) { m[1].className = m[0] === e.target ? 'here' : ''; }); });
    }, { rootMargin: '-30% 0px -60% 0px' });
    each(marks, function (m) { here.observe(m[0]); });
  }
  var vb = document.querySelector('[data-videos]');
  if (vb) {
    var figs = vb.querySelectorAll('figure'), rows = [], cur = 0, filter = '';
    function el(tag, cls, text) { var e = document.createElement(tag); if (cls) e.className = cls; if (text) e.textContent = text; return e; }
    var bar = el('div', 'vfilter'), wrap = el('div', 'vwrap'), stage = el('div', 'vstage'), list = el('div', 'vlist');
    var head = el('div', 'vhead'), title = el('h3'), meta = el('span', 'vmeta'), ctl = el('p', 'vctl'), count = el('span');
    bar.setAttribute('role', 'group'); bar.setAttribute('aria-label', 'Show recordings of');
    list.setAttribute('role', 'group'); list.setAttribute('aria-label', 'Recordings');
    head.appendChild(title); head.appendChild(meta);
    function shown() { var s = []; each(figs, function (f, i) { if (!filter || f.getAttribute('data-group') === filter) s.push(i); }); return s; }
    function pick(i, quiet) {
      var s = shown(), f0 = figs[i];
      each(figs, function (f, j) { f.hidden = j !== i; if (j !== i) { var v = f.querySelector('video'); if (v && !v.paused) v.pause(); } rows[j].setAttribute('aria-pressed', j === i ? 'true' : 'false'); });
      cur = i; title.textContent = f0.getAttribute('data-title');
      meta.textContent = f0.getAttribute('data-group') + (f0.getAttribute('data-where') ? ' · recorded on ' + f0.getAttribute('data-where') : '');
      count.textContent = (s.indexOf(i) + 1) + ' of ' + s.length;
      if (!quiet && list.scrollHeight > list.clientHeight) list.scrollTop = rows[i].offsetTop - list.offsetTop - list.clientHeight / 2 + rows[i].offsetHeight / 2;
    }
    function move(d) { var s = shown(), k = s.indexOf(cur); pick(s[(k + d + s.length) % s.length]); }
    function step(label, d) { var b = el('button', 'btn ghost', label); b.type = 'button'; b.addEventListener('click', function () { move(d); }); return b; }
    ctl.appendChild(step('Previous', -1)); ctl.appendChild(count); ctl.appendChild(step('Next', 1));
    var groups = [], chips = [];
    each(figs, function (f) { var g = f.getAttribute('data-group'); if (groups.indexOf(g) < 0) groups.push(g); });
    function chip(label, g) {
      var n = 0; each(figs, function (f) { if (!g || f.getAttribute('data-group') === g) n++; });
      var b = el('button', '', label + ' (' + n + ')'); b.type = 'button'; b.setAttribute('aria-pressed', g === filter ? 'true' : 'false');
      b.addEventListener('click', function () {
        filter = g; each(chips, function (c) { c.setAttribute('aria-pressed', c === b ? 'true' : 'false'); });
        each(figs, function (f, i) { rows[i].hidden = !!g && f.getAttribute('data-group') !== g; });
        var s = shown(); pick(s.indexOf(cur) < 0 ? s[0] : cur);
      });
      chips.push(b); bar.appendChild(b);
    }
    chip('All', ''); each(groups, function (g) { chip(g, g); });
    stage.appendChild(head);
    each(figs, function (f, i) {
      var b = el('button', 'vitem'), v = f.querySelector('video'), im = el('img'), tx = el('span');
      b.type = 'button'; im.alt = ''; im.loading = 'lazy'; im.width = 160; im.height = 90; im.src = v.getAttribute('poster');
      tx.appendChild(el('strong', '', f.getAttribute('data-title')));
      tx.appendChild(el('small', '', f.getAttribute('data-group')));
      b.appendChild(im); b.appendChild(tx);
      b.addEventListener('click', function () { pick(i, true); });
      b.addEventListener('keydown', function (e) {
        var d = e.key === 'ArrowDown' ? 1 : e.key === 'ArrowUp' ? -1 : 0;
        if (d) { e.preventDefault(); move(d); rows[cur].focus(); }
      });
      rows.push(b); list.appendChild(b); stage.appendChild(f);
    });
    stage.appendChild(ctl); wrap.appendChild(stage); wrap.appendChild(list);
    vb.appendChild(bar); vb.appendChild(wrap); vb.className += ' on'; pick(0, true);
  }
})();
</script>"""

FIG_LIVE = """<figure class="fig">
<svg viewBox="0 0 640 322" role="img" aria-labelledby="fl-t fl-d">
<title id="fl-t">4K video with AI on top</title>
<desc id="fl-d">Two paths. The picture path takes every frame from the HDMI input to the HDMI output. The AI path copies the same frames, runs a vision model on other processor cores and draws its results in a separate layer that the display hardware puts over the picture. The picture path never waits for the AI path.</desc>
<defs>
<marker id="fl-a" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="5" markerHeight="5" orient="auto"><path class="ah" d="M0 0L10 5L0 10z"/></marker>
<marker id="fl-b" viewBox="0 0 10 10" refX="8" refY="5" markerWidth="5" markerHeight="5" orient="auto"><path class="ah ai" d="M0 0L10 5L0 10z"/></marker>
</defs>
<rect class="layer" x="20" y="14" width="600" height="88" rx="8"/>
<text class="lt" x="34" y="36">Picture path: every frame goes straight to the screen</text>
<rect class="box" x="34" y="46" width="128" height="44" rx="5"/><text class="bt" x="98" y="65">HDMI input</text><text class="st" x="98" y="81">3840x2160, 60 Hz</text>
<rect class="box" x="182" y="46" width="128" height="44" rx="5"/><text class="bt" x="246" y="65">Frame in memory</text><text class="st" x="246" y="81">captured once</text>
<rect class="box" x="330" y="46" width="128" height="44" rx="5"/><text class="bt" x="394" y="65">Hardware copy</text><text class="st" x="394" y="81">then a page flip</text>
<rect class="box" x="478" y="46" width="128" height="44" rx="5"/><text class="bt" x="542" y="65">HDMI output</text><text class="st" x="542" y="81">picture + drawing</text>
<path class="arrow flow" marker-end="url(#fl-a)" d="M163 68h15"/><path class="arrow flow" marker-end="url(#fl-a)" d="M311 68h15"/><path class="arrow flow" marker-end="url(#fl-a)" d="M459 68h15"/>
<path class="arrow ai flow slow" marker-end="url(#fl-b)" d="M246 91v77"/>
<text class="nt" x="256" y="125">same frames, copied</text>
<path class="arrow ai flow slow" marker-end="url(#fl-b)" d="M542 169v-77"/>
<text class="nt end" x="532" y="125">laid over the picture</text>
<rect class="layer" x="20" y="140" width="600" height="88" rx="8"/>
<text class="lt" x="34" y="162">AI path: other processor cores, at its own pace</text>
<rect class="box ai" x="182" y="172" width="128" height="44" rx="5"/><text class="bt" x="246" y="191">Small copy</text><text class="st" x="246" y="207">fits the model</text>
<rect class="box ai" x="330" y="172" width="128" height="44" rx="5"/><text class="bt" x="394" y="191">Vision model</text><text class="st" x="394" y="207">boxes, masks</text>
<rect class="box ai" x="478" y="172" width="128" height="44" rx="5"/><text class="bt" x="542" y="191">Drawing layer</text><text class="st" x="542" y="207">its own plane</text>
<path class="arrow ai flow slow" marker-end="url(#fl-b)" d="M311 194h15"/><path class="arrow ai flow slow" marker-end="url(#fl-b)" d="M459 194h15"/>
<rect class="layer l1" x="20" y="240" width="600" height="70" rx="8"/>
<text class="lt" x="34" y="275">Picture frames</text>
<rect class="ptick" x="150" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="165" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="180" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="195" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="210" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="225" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="240" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="255" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="270" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="285" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="300" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="315" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="330" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="345" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="360" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="375" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="390" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="405" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="420" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="435" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="450" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="465" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="480" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="495" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="510" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="525" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="540" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="555" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="570" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="585" y="266" width="7" height="10" rx="1.5"/><rect class="ptick" x="600" y="266" width="7" height="10" rx="1.5"/>
<text class="lt" x="34" y="299">AI results</text>
<rect class="aitick" x="165" y="290" width="46" height="10" rx="2"/><rect class="aitick" x="243" y="290" width="46" height="10" rx="2"/><rect class="aitick" x="321" y="290" width="46" height="10" rx="2"/><rect class="aitick" x="399" y="290" width="46" height="10" rx="2"/><rect class="aitick" x="477" y="290" width="46" height="10" rx="2"/><rect class="aitick" x="555" y="290" width="46" height="10" rx="2"/>
</svg>
<figcaption>Figure 2. The picture and the model run side by side. A slow model makes the drawing arrive later; it never slows the picture.</figcaption>
</figure>"""

index2 = f"""
<section class="hero">
<div>
<p class="badge">Open source, GPL-2.0-only</p>
<h1>AI Operating System for Medical Devices and Edge AI</h1>
<p class="lead">NexusAI OS runs language models, vision models, an agent and medical monitoring screens directly on the device. It is a single kernel for AArch64 boards, with signed updates, an audit trail the device verifies itself, and medical-protocol listeners over mutual TLS.</p>
<p class="cta"><a class="btn" href="get-started.html">Get started</a> <a class="btn ghost" href="#join">Join the effort</a> <a class="btn ghost" href="contribute.html">Contribute</a></p>
<p class="fine">Free software for everyone, built in the open. See the <a href="status.html">release status</a>.</p>
</div>
{DISPLAY}
</section>

<nav class="toc" aria-label="On this page"><a href="#inside">What is inside</a> <a href="#architecture">Architecture</a> <a href="#live-video">Live video</a> <a href="#speed">Speed</a> <a href="#watch">Videos</a> <a href="#makers">Device makers</a> <a href="#patient-data">Patient data</a> <a href="#new">What&rsquo;s new</a> <a href="#boards">Boards</a> <a href="#open-source">Community</a> <a href="#join">Join</a></nav>

<ul class="stats" aria-label="NexusAI OS in numbers">
<li><strong>One</strong> <b>kernel binary to build and boot</b> <span>Network stack, TLS, SSH and filesystem are all inside it.</span></li>
<li><strong>On-device</strong> <b>AI, cloud optional</b> <span>Language, vision and speech models run on the board. You can also connect cloud models from Claude, Gemini, OpenAI, Kimi and others. <a href="features.html#llm">Cloud setup</a></span></li>
<li><strong>100</strong> <b>medical screens, ready to open</b> <span>Start from a working monitor layout instead of a blank window.</span></li>
<li><strong>4</strong> <b>medical protocols built in</b> <span>FHIR, HL7, DICOM and IEEE 11073 listeners, all over mutual TLS, plus read-only look-ups on hospital servers.</span></li>
<li><strong>PQC</strong> <b>post-quantum encryption by default</b> <span>TLS 1.3 and SSH use ML-KEM-768 key exchange and ML-DSA-65 signatures.</span></li>
<li><strong>Tuned</strong> <b>for every board we support</b> <span>AI speed depends on the hardware, so we promise to optimize for each board, and we use AI to do it.</span></li>
<li class="loc"><span><strong>{_k(_KLOC)}</strong> lines of kernel Rust and assembly, written from scratch</span> <span><strong>{_k(_TESTLOC)}</strong> lines of tests</span> <span><strong>{_k(_DOCLOC)}</strong> lines of documentation</span> <span><strong>{_k(_TLOC)}</strong> lines of source in all, with tools and tests</span></li>
</ul>

<section id="inside">
<h2>What is inside</h2>
<p>Six parts of one product, each built into the same kernel. The full list is on the <a href="features.html">Features</a> page.</p>
<div class="tabs side" data-tabs="What is inside">
{INSIDE}
</div>
</section>

<section id="architecture">
<h2>How it fits together</h2>
<div class="tabs" data-tabs="How it fits together">
<div class="panel" data-panel="Software layers" id="layers">
{FIG_ARCH}
<p>The kernel, drivers, network stack and filesystem are one binary. The language and vision runtimes, the Python VM and the agent control plane sit on top, and the medical listeners and SSH are services over that stack. Details: <a href="{R}docs/architecture/system-overview.md">system overview</a>.</p>
</div>
<div class="panel" data-panel="Hardware" id="hardware"><h3>Hardware</h3>
<p class="chips" aria-label="Hardware"><span>Rockchip RK3588 and RK3588S</span> <span>Orange Pi 5B</span> <span>Orange Pi 5 Plus</span> <span>Orange Pi 5 Ultra</span> <span>Orange Pi AI Station</span> <span>Raspberry Pi</span> <span>Arduino Ventuno Q</span> <span>TI AM62x</span> <span>QEMU <code>virt</code></span> <span>&hellip; more</span></p>
<p class="fine">Boards are at different stages, from verified to pending, and more are welcome. <a href="#boards">See where each board stands</a>.</p>
</div>
</div>
</section>

<section id="live-video">
<h2>4K video in, AI on top, and the picture never waits</h2>
<p>On the Orange Pi 5 Plus the HDMI input is a camera. A 3840x2160, 60 Hz source is shown on the HDMI output while a vision model looks at the same frames and an app draws what it found over the picture.</p>
{FIG_LIVE}
<div class="tabs side" data-tabs="How live video and AI run side by side">
<div class="panel" data-panel="Picture"><h3>The picture does not pass through the model</h3>
<p>Each frame is captured once and copied to the screen by the board&rsquo;s 2D hardware, followed by a page flip. The model gets its own small copy, so nothing on the picture path waits for an answer.</p></div>
<div class="panel" data-panel="Model"><h3>The model has its own cores</h3>
<p>Copying, scaling and the model run are posted to a worker core. The core that shows the picture only hands a frame over and collects the result when it is ready.</p></div>
<div class="panel" data-panel="Drawing"><h3>The drawing is a layer of its own</h3>
<p>Boxes, masks and text are painted into a separate display plane, and only when they change. The display hardware lays that plane over the live picture.</p></div>
<div class="panel" data-panel="Old results"><h3>Old results leave the screen</h3>
<p>A result older than half a second is withdrawn and the screen says the AI is paused, so a box never stays on a picture it no longer belongs to.</p></div>
<div class="panel" data-panel="Python"><h3>A few lines of Python</h3>
<p><code>gui.LiveView</code> shows the input on the whole screen, and <code>cv2.detections()</code> and <code>cv2.segmentation()</code> return the latest results to draw. The operator starts the model with <code>detect on source=view run=core</code>.</p>
<p><a class="more" href="{R}examples/nxtools/hdmi-detect-gui">The example app</a></p></div>
</div>
<p class="fine">{tag("5b")} Real-time streaming and AI screening of the live frames have run on the Orange Pi 5 Plus. The example app includes small stand-in models, ready to be replaced with yours. Detection is an aid for the person watching the picture.</p>
</section>

<section id="speed">
<h2>How fast is the AI on the device?</h2>
<div class="tabs even" data-tabs="How fast is the AI on the device?">
<div class="panel" data-panel="Next to other AI software">
<p>Same AI model (Qwen2.5 1.5B), same chip family (Rockchip RK3588 and RK3588S: the same processor cores and AI accelerator). A longer bar means faster answers.</p>
<figure class="speedfig">
<svg class="spsvg" viewBox="0 0 560 202" role="img" aria-label="Tokens per second for Qwen2.5 1.5B on the RK3588: NexusAI OS 19.2, Rockchip RKLLM 16.7, llama.cpp 22.6 with a 4-bit model" style="width:100%;height:auto;display:block;font-family:var(--sans,system-ui,sans-serif)"><g><title>NexusAI OS: 19.2 tokens per second, measured on an RK3588 board, 2026-12-01</title><text x="0" y="28" font-size="18" font-weight="700" style="fill:var(--ink,#12232b)">NexusAI OS</text><text x="0" y="48" font-size="14" style="fill:var(--muted,#51646c)">8-bit model</text><rect x="215" y="14" width="229.4" height="30" rx="4" style="fill:var(--teal,#0e7c86);fill-opacity:1"/><text x="454.4" y="35" font-size="18" font-weight="700" style="fill:var(--ink,#12232b)">19.2</text></g><g><title>Rockchip RKLLM 1.3.0: 16.69 tokens per second, Rockchip&#8217;s published figure</title><text x="0" y="84" font-size="18" font-weight="400" style="fill:var(--ink,#12232b)">Rockchip&#8217;s own software</text><text x="0" y="104" font-size="14" style="fill:var(--muted,#51646c)">8-bit model (RKLLM)</text><rect x="215" y="70" width="199.5" height="30" rx="4" style="fill:var(--muted,#51646c);fill-opacity:0.35"/><text x="424.5" y="91" font-size="18" font-weight="400" style="fill:var(--ink,#12232b)">16.7</text></g><g><title>llama.cpp: 22.57 tokens per second with a 4-bit (Q4_K_M) model, published by Turing Pi</title><text x="0" y="140" font-size="18" font-weight="400" style="fill:var(--ink,#12232b)">llama.cpp / Ollama</text><text x="0" y="160" font-size="14" style="fill:var(--muted,#51646c)">smaller 4-bit model</text><rect x="215" y="126" width="270.0" height="30" rx="4" style="fill:var(--muted,#51646c);fill-opacity:0.35"/><text x="495.0" y="147" font-size="18" font-weight="400" style="fill:var(--ink,#12232b)">22.6</text></g><line x1="215" y1="4" x2="215" y2="172" style="stroke:var(--line,#d3ddda);stroke-width:1"/><text x="215" y="194" font-size="14" style="fill:var(--muted,#51646c)">tokens per second  (1 token &#8776; &#190; of a word)</text></svg>
<figcaption><strong>With the same 8-bit model, NexusAI OS writes about 15% faster than Rockchip&rsquo;s own software.</strong> llama.cpp (the engine inside Ollama) is faster because it uses a smaller 4-bit model.<br><small>NexusAI OS measured on an RK3588 board; the other two are published figures. The bars show writing speed. Reading the prompt is much faster, as the comparison with a person shows.</small></figcaption>
</figure>
</div>
<div class="panel" data-panel="Next to a person">
<figure class="speedfig">
<svg class="spsvg" viewBox="0 0 560 258" role="img" aria-label="Words per second on the RK3588: NexusAI OS reads a prompt at about 215 and writes the answer at about 14; a person reads about 4 and types about 0.7" style="width:100%;height:auto;display:block;font-family:var(--sans,system-ui,sans-serif)"><g><title>About 215 words per second: 287.5 tokens per second at 92 tokens and 292.8 at 178, measured on an RK3588 board, 2026-12-05</title><text x="0" y="28" font-size="18" font-weight="700" style="fill:var(--ink,#12232b)">NexusAI OS reads</text><text x="0" y="48" font-size="14" style="fill:var(--muted,#51646c)">your prompt</text><rect x="215" y="14" width="270.0" height="30" rx="4" style="fill:var(--teal,#0e7c86);fill-opacity:1"/><text x="495.0" y="35" font-size="18" font-weight="700" style="fill:var(--ink,#12232b)">&#8776; 215</text></g><g><title>About 14 words per second (19.2 tokens), measured on an RK3588 board, 2026-12-01</title><text x="0" y="84" font-size="18" font-weight="700" style="fill:var(--ink,#12232b)">NexusAI OS writes</text><text x="0" y="104" font-size="14" style="fill:var(--muted,#51646c)">the answer</text><rect x="215" y="70" width="17.4" height="30" rx="4" style="fill:var(--teal,#0e7c86);fill-opacity:1"/><text x="242.4" y="91" font-size="18" font-weight="700" style="fill:var(--ink,#12232b)">&#8776; 14</text></g><g><title>About 4 words per second (about 240 words per minute)</title><text x="0" y="140" font-size="18" font-weight="400" style="fill:var(--ink,#12232b)">A person reads</text><text x="0" y="160" font-size="14" style="fill:var(--muted,#51646c)">typical silent reading</text><rect x="215" y="126" width="5.0" height="30" rx="4" style="fill:var(--muted,#51646c);fill-opacity:0.35"/><text x="230.0" y="147" font-size="18" font-weight="400" style="fill:var(--ink,#12232b)">&#8776; 4</text></g><g><title>About 0.7 words per second (about 40 words per minute, a typical typing speed)</title><text x="0" y="196" font-size="18" font-weight="400" style="fill:var(--ink,#12232b)">A person writes</text><text x="0" y="216" font-size="14" style="fill:var(--muted,#51646c)">typical typing</text><rect x="215" y="182" width="3.0" height="30" rx="1.5" style="fill:var(--muted,#51646c);fill-opacity:0.35"/><text x="228.0" y="203" font-size="18" font-weight="400" style="fill:var(--ink,#12232b)">&#8776; 0.7</text></g><line x1="215" y1="4" x2="215" y2="228" style="stroke:var(--line,#d3ddda);stroke-width:1"/><text x="215" y="250" font-size="14" style="fill:var(--muted,#51646c)">words per second</text></svg>
<figcaption><strong>The device reads your prompt at about 290 tokens per second</strong> (roughly 215 words), so a 100-word question is taken in within about half a second. It then writes the answer about three times faster than most people read and about twenty times faster than most people type, with no internet connection.<br><small>Qwen2.5 1.5B on an RK3588 board. Reading: 288 tokens per second at 92 tokens and 293 at 178, with the AI accelerator taking the prompt in batches; very long prompts are slower (218 at 694 tokens). Writing: 19.2 tokens per second. People: about 240 words per minute reading and about 40 typing.</small></figcaption>
</figure>
</div>
</div>
</section>

<section id="watch">
<h2>See it running</h2>
<p>Sixteen real sessions, recorded under QEMU and on the RK3588. Pick one from the list, or step through them. The device interface you see is DigiCyst, an example medical device in development that is built on NexusAI OS.</p>
<div class="videos" data-videos>
{VIDEOS}
</div>
</section>

<section id="makers">
<h2>Built for device makers</h2>
<div class="spec">
{row("Intelligence stays on the device", "Language and vision models run on the board's NPU and CPU. Remote models are optional, and their keys are entered at runtime and never stored in an image.", "features.html#llm", "How the console LLM works")}
{row("Evidence you can show an auditor", "Every console command is recorded in a hash-chained log that the device verifies itself. The repository maps its controls to IEC 62304, ISO 13485, ISO 14971, HIPAA and more. The documentation is built to support a manufacturer's certification work.", "medical.html", "Security and compliance documentation")}
{row("A kernel you can read end to end", "One binary holds the kernel, network stack, TLS, SSH and filesystem, running directly on the hardware with no general-purpose operating system underneath.", "kernel.html", "How the kernel works")}
{row("Updates you can roll back", "Signed A/B updates with rollback protection and replay protection. A new version is confirmed only after a health check. This is verified in QEMU; a rehearsal on a board and a first-stage fallback are still open.", "roadmap.html", "What is still open")}
{row("Your brand, your device ID", "A vendor puts its own name, logo and prompt on the console and boot screen, and gives every unit a unique device identifier, serial number and model, all from one configuration file at build time. A provisioning tool then issues each unit its own certificate, SSH host key and storage-encryption key.", R + "branding.yaml", "The branding file")}
{row("A console that understands you", "Type a sentence and a local or remote model answers. Typed commands still run as commands, and an agent can run built-in workflows within the autonomy limits you choose.", "features.html#agent", "The agent")}
{row("Screens a model can build", "Monitoring screens, forms and tools are NXUI documents, so the operator or the on-device AI can open, change or create a screen from a sentence without writing code.", "features.html#gui", "Graphics and GUI")}
</div>
</section>

<section id="patient-data">
<h2>Protecting patient data</h2>
<p>The default posture is a device that handles protected health information. Each layer below is on by default, not an add-on.</p>
<div class="spec">
{row("Encrypted at rest", "The filesystem encrypts file contents and metadata and tags every metadata record with an HMAC. Names and small files are encrypted too. On images built with a provisioned key the seed sits on the same card, so read SECURITY.md before relying on this against a stolen card.", "medical.html", "Security and compliance documentation")}
{row("Encrypted in transit, quantum-ready", "TLS 1.3 only, with hybrid post-quantum key exchange (X25519 + ML-KEM-768) for TLS and SSH. The FHIR, HL7 MLLP, DICOM and IEEE 11073 listeners require mutual TLS. No OpenSSL is linked.", R + "SECURITY.md", "Security policy")}
{row("Post-quantum readiness", "Recorded traffic today should stay private when large quantum computers arrive. SSH uses <code>mlkem768x25519-sha256</code> with ML-DSA-65 authentication, TLS 1.3 uses <code>X25519MLKEM768</code> with ML-DSA-65 CertificateVerify, and update packages require hybrid Ed25519 + ML-DSA-65 signatures by default. Config, pins, policy manifests and attestation also require their ML-DSA component.", R + "docs/compliance/CRYPTO_MODULE_STATEMENT.md", "Cryptography statement and plan")}
{row("Named users and sign-in", "Admin, Clinician and other roles, password plus a one-time code, and SSH that only accepts keys. Every action is tied to a person.", R + "HANDBOOK.md", "Handbook")}
{row("An audit trail the device checks itself", "Every console command, configuration change, sign-in and file export is written to a hash-chained log. <code>audit verify</code> recomputes the chain on the device and reports any record that was changed or removed.", R + "docs/security/", "Audit tooling")}
{row("Least privilege everywhere", "A write-access list decides which folders the operator, Python scripts and SFTP may change. Apps run in a metered sandbox with signed grants. The NPU reaches memory only through its IOMMU, so a faulty job cannot read another buffer.", "kernel.html", "How the kernel works")}
{row("Signed, roll-back-safe updates", "Updates require hybrid Ed25519 + ML-DSA-65 signatures by default, install to the inactive A/B slot, and are protected against rollback and replay.", "roadmap.html", "What is still open")}
</div>
</section>

<section id="deeper">
<h2>Go deeper</h2>
<p>Open a topic to read how it works.</p>
<details class="deep" id="agent-workflows"><summary>An agent framework with workflow automation</summary>
<p>The device carries its own agent: it turns a request into a plan, runs built-in workflows, and acts only as far as the autonomy mode you choose allows.</p>
<div class="spec">
{row("You set how far it may act", "Four autonomy modes: <code>off</code>, <code>advisory</code> (it only writes to its journal), <code>staged</code> (targeted lockdown, the first-boot default) and <code>full</code>. A plan never gains more authority than the current mode.", "features.html#agent", "The agent")}
{row("Requests become checked plans", "The on-device model writes a plan of at most six steps under constrained decoding, and a strict parser checks it before anything runs. If the model fails, a keyword planner takes over. <code>agent plan bench</code> runs whole plan turns and scores the steps and the summary.")}
{row("Built-in workflows", "<code>agent workflow run log|firewall|scan|triage|all</code> reviews the logs, firewall state and file integrity baseline, and runs a heuristic threat scan. A plan step can start a workflow, and its result is reported in the same turn.")}
{row("Tools and skills are files you can edit", "Tool manifests, <code>SKILL.md</code> skills and planner prompts are data under <code>.agents/nexusai/</code>, chosen for each request by BM25 search. Add or change them live with <code>agent tool</code> and <code>agent skill</code>; no rebuild needed.", R + "docs/architecture/agent-skills-and-routing.md", "Agent skills and routing")}
{row("Every action leaves a record", "Each tool, skill or prompt change is a configuration-change row in the hash-chained audit log, and <code>agent journal</code> shows what the agent saw and did.")}
{row("Scriptable from Python", "The <code>agent_os</code> module gives scripts the same answers, tool lists and generation, so a workflow can grow into an app.", R + "docs/python_api/", "Python API reference")}
</div>
</details>
<details class="deep" id="memory"><summary>Memory management built for AI</summary>
<p>Running several language models, the NPU and the screens on an 8 GB board without a general-purpose OS underneath means the kernel decides where every byte lives.</p>
<div class="spec">
{row("Virtual memory and protection", "The kernel runs with the MMU on from early boot: its own page tables, a physical frame allocator, and separate mappings for code, data and device registers.", "kernel.html", "How the kernel works")}
{row("Two heaps with two jobs", "Memory above 4 GiB holds the resident models and expert caches and is genuinely freed and reused. Memory below 4 GiB is kept for the small DMA buffers the NPU needs, because its DMA only reaches those addresses.")}
{row("Several models resident at once", "A general model, a planner and a code model can stay loaded together. A budget check refuses a load that would not fit instead of failing halfway.")}
{row("Caches with a byte budget", "Mixture-of-experts weights stream from storage through least-recently-used caches with a fixed byte budget, so a 7-billion-parameter model runs on an 8 GB board.", R + "docs/architecture/llm-runtime.md", "LLM runtime notes")}
{row("Reused attention memory", "Prompt prefixes are cached as key/value blocks and reused across turns, and system-prompt caches survive a reboot, so the first answer does not wait for a long warm-up.")}
{row("Checked before it is trusted", "At boot the kernel writes and reads back the high-memory window and switches it off if any word is wrong, instead of corrupting a model later.")}
</div>
</details>
<details class="deep" id="usb-drive"><summary>A USB drive the PC can only read</summary>
<p>Plug the device into a PC or Mac and it appears as an ordinary USB stick. No driver or app is needed. The device's own storage is never exposed: the PC sees only a generated, read-only view of the recordings an Admin or Clinician released, each one encrypted before it leaves. Patient data travels only on purpose, and only to the people it was meant for.</p>
<div class="spec">
{row("Read-only by design", "The device presents a generated exFAT volume. Every write from the PC is refused at the SCSI level, so nothing on the PC can change or plant files on the device.")}
{row("Nothing leaves unencrypted", "Each released recording is an AES-256 zip whose passphrase the device shows once, or, in certificate mode, a file encrypted to the recipients named in a signed trust bundle, so only their keys open it. In certificate mode the file names on the drive are neutral and reveal no patient.")}
{row("Share with named recipients, no password to pass on", "In certificate mode no passphrase exists, so none has to be sent by email, phone or server. A certificate service issues each recipient's certificate and delivers the public keys to the device in a signed trust bundle; the device checks the bundle against an offline root before using it. Files are encrypted to those public keys, and only the recipients' own private keys open them. The service never holds a key that opens patient data.", R + "docs/architecture/cert-sync.md", "Certificate sync")}
{row("Signed in, timed out, audited", "Sharing starts only after an Admin or Clinician signs in on the device. Sessions time out, unplugging ends them, and every file sent is a row in the audit chain.", R + "HANDBOOK.md", "Handbook")}
</div>
</details>
<details class="deep" id="direct-ethernet"><summary>One cable to a PC, no network needed</summary>
<p>Connect the device's Ethernet port straight to a laptop or PC. No router, switch or hospital network is involved. {tag("5b")}</p>
<div class="spec">
{row("It finds its own address", "On a network the device takes an address by DHCP. On a bare cable with no DHCP server it gives itself a link-local address (169.254.x.x) the way a PC does, so both ends meet on their own. A fixed address can also be set when the card is written, for example <code>make flash NET_STATIC=192.168.50.2/24</code>, and changed later at the console.")}
{row("Then work as on any network", "Open the console over SSH with a key, copy files with SFTP, reach the FHIR, HL7, DICOM and IEEE 11073 listeners over mutual TLS, or make outbound HTTP/3 requests over QUIC (tested on the RK3588). The same encryption, sign-in and audit rules apply as on a hospital network.", R + "HANDBOOK.md", "Networking in the handbook")}
</div>
</details>
</section>

<section id="new">
<h2>What&rsquo;s new</h2>
<p>Recent work, each with how far it has been tested. The full list is on the <a href="features.html">Features</a> page.</p>
<div class="news">
{NEWS_TOP}
</div>
<details class="deep"><summary>Earlier work</summary>
<div class="news">
{NEWS_REST}
</div>
</details>
</section>

<section id="boards">
<h2>More devices, more boards</h2>
<p>Our goal is to cover as many devices and boards as we can. This is where each one stands today, and where you can help.</p>
<div class="news">
{BOARDS}
</div>
<div class="callout">
<div><h3>Your board is not on the list?</h3><p>Bring it up with us. Tell the community which AArch64 board or device you have, and share what boots and what does not.</p></div>
<p class="cta"><a class="btn" href="{HW}">Send a bring-up report</a> <a class="btn ghost" href="{GH}/discussions">Ask in Discussions</a></p>
</div>
</section>

<section id="open-source">
<h2>Open source, open community</h2>
<p>NexusAI OS is free software under GPL-2.0-only. Anyone can use, study, change and share it. The roadmap is public.</p>
<p class="chips"><a href="{R}LICENSE">License (GPL-2.0-only)</a> <a href="roadmap.html">Roadmap</a> <a href="{R}GOVERNANCE.md">Governance</a> <a href="{R}CODE_OF_CONDUCT.md">Code of conduct</a> <a href="{GH}/discussions">Discussions</a> <a href="{R}CHANGELOG.md">Changelog</a> <a href="{GH}">Source code</a></p>
<h3>Where you can help</h3>
<div class="spec">
{row("Bring up a board", "Run it on an Orange Pi 5 Plus and report what works, or try a 5 Ultra or another RK3588 board.", HW, "Send a bring-up report")}
{row("Write a driver", "Package a C or Rust driver, sign it and load it on a running device without rebuilding the OS.", "drivers.html", "Open the driver library")}
{row("Try the agent on patient records", "Write a card for an Orange Pi 5B or 5 Plus, let your computer play the hospital with made-up patients, and report what the 28 steps show.", "medical.html#try-hospital", "Run the board test")}
{row("Medical protocols", "HL7, DICOM and IEEE 11073 validated against external interoperability suites, as FHIR patient data now is, and a first look-up on a hospital's test server.", "roadmap.html", "See the roadmap")}
{row("AI runtime", "More NXGraph operators, batched inference and faster reading of very long prompts.", "roadmap.html", "See the roadmap")}
{row("Vision models", "Compile your own ViT or CNN with NXGraph and share how it runs.", R + "docs/npu/nxgraph.md", "Read the NXGraph specification")}
{row("Kernel and networking", "Drivers, memory protections, IPv6, a cellular data path, and Bluetooth on a board.", "kernel.html", "Read about the kernel")}
</div>
</section>

<section id="dev-tools">
<h2>Start in five minutes</h2>
<p>You need no board to begin. <a href="get-started.html">Get started</a> has the steps for Windows, macOS and Linux.</p>
<ol class="steps start">
<li><div><h3>Get the source</h3><p>Clone the repository and go into it.</p></div>
<pre><code>git clone https://github.com/oeminaga/nexusai-os.git
cd nexusai-os</code></pre></li>
<li><div><h3>Boot it</h3><p>Build the kernel and run it in QEMU for eight seconds.</p></div>
<pre><code>make run-8s</code></pre></li>
<li><div><h3>Set up your editor and AI coder</h3><p>One installer adds the extension and the NexusAI skills to the tools below.</p></div>
<pre><code>python3 tools/install_dev_tools.py</code></pre></li>
<li><div><h3>Write a card for a board</h3><p>When you have an Orange Pi 5 Plus at hand. This erases the SD card.</p></div>
<pre><code>make flash BOARD=orangepi-5-plus DEV=1</code></pre></li>
</ol>
<h3 class="pick">Build your first app with an AI coder</h3>
<p>After step 3, open the <code>nexusai-os</code> folder you cloned in one of these tools. Describe the app you want, and the AI coder writes it with the NexusAI skills. Choose your tool to see how to ask.</p>
<div class="tabs" data-tabs="Editors and AI coders">
<div class="panel" data-panel="VS Code" id="use-vscode"><h3>VS Code</h3>
<p>Select the NexusAI OS icon in the Activity Bar to build, run, and create apps and drivers. The extension is also on the <a href="{VSX}">Visual Studio Marketplace</a>.</p>
<p><a class="more" href="get-started.html#new-app">Build an app with your AI coder</a></p></div>
<div class="panel" data-panel="Antigravity" id="antigravity"><h3>Google Antigravity</h3>
<ul>
<li><strong>In the Antigravity IDE</strong>, the extension works as in VS Code: select the NexusAI OS icon in the Activity Bar. Describe a task to the agent and it picks the skill.</li>
<li><strong>In the Antigravity app or <code>agy</code></strong>, which take skills but no extensions, type a request:<pre><code>/nexusai-app make an app that counts visitors</code></pre></li>
</ul>
<p><a class="more" href="{R}docs/development/ai-coding-assistants.md#the-extension-in-antigravity">Read the Antigravity steps</a></p></div>
<div class="panel" data-panel="Claude Code" id="use-claude-code"><h3>Claude Code</h3>
<p>Type a request with the skill&rsquo;s name:</p>
<pre><code>/nexusai-app make an app that counts visitors</code></pre>
<p><a class="more" href="{R}docs/development/ai-coding-assistants.md#invoke-the-project-skill">See all the skills</a></p></div>
<div class="panel" data-panel="Codex" id="use-codex"><h3>Codex</h3>
<p>Type a request with the skill&rsquo;s name, or choose one through <code>/skills</code>:</p>
<pre><code>$nexusai-app make an app that counts visitors</code></pre>
<p><a class="more" href="{R}docs/development/ai-coding-assistants.md#invoke-the-project-skill">See all the skills</a></p></div>
<div class="panel" data-panel="Kimi Code" id="use-kimi-code"><h3>Kimi Code</h3>
<p>Type a request with the skill&rsquo;s name:</p>
<pre><code>/skill:nexusai-app make an app that counts visitors</code></pre>
<p><a class="more" href="{R}docs/development/ai-coding-assistants.md#invoke-the-project-skill">See all the skills</a></p></div>
</div>
</section>

<section id="join" class="joinband">
<h2>Join the effort</h2>
<p>NexusAI OS is built in the open. Bring a board, a driver, a model, a medical screen or a question.</p>
<p class="cta"><a class="btn" href="contribute.html">Read the contributor guide</a> <a class="btn ghost" href="{GFI}">Good first issues</a> <a class="btn ghost" href="{GH}/discussions">Join the discussion</a></p>
<div class="join">
<a href="{REQ}"><strong>Request a feature</strong><span>Tell us what you need.</span></a>
<a href="{GH}/discussions"><strong>Ask or share</strong><span>Questions, board bring-ups and ideas.</span></a>
<a href="contribute.html"><strong>Contribute code</strong><span>Build it, test it, send a pull request.</span></a>
<a href="{GH}/discussions"><strong>Want to collaborate?</strong><span>Industry, OEM or startup: start a conversation with us.</span></a>
<a href="contribute.html#cite"><strong>Cite NexusAI OS</strong><span>For academic work and industry products.</span></a>
</div>
</section>
{HOME_JS}
"""

kernel = f"""
<h1>The kernel</h1>
<p class="lead">NexusAI OS is its own kernel. It starts from the CPU's reset vector and drives the hardware directly: there is no Linux, hypervisor or other operating system underneath. People call this running on bare metal.</p>

<section>
<h2>Why run directly on the hardware</h2>
<div class="spec">
{row("Fewer layers to account for", "A device maker has to justify every component it ships. One kernel you can read end to end, with no general-purpose distribution beneath it, is a smaller thing to review, test and explain.")}
{row("Direct control of the hardware", "The kernel owns the NPU, display, watchdog, power controller and storage, so the device can go from reset to running a model without a generic operating system's boot and service stack.")}
{row("Predictable behavior", "EL1 services are cooperative and run-to-completion, and a service pump bounds how long network listeners can be starved. EL0 applications have a bounded RTOS policy; timer pre-emption is optional and off by default.")}
{row("A focused scope", "Built-in drivers start with the Orange Pi 5B. Signed loadable packages add scoped EL0 I²C probes and reviewed native EL1 modules; separate EL0 address spaces do not isolate the kernel's own services or native modules from one another.")}
</div>
</section>

<section>
<h2>Why choose NexusAI OS</h2>
<p>NexusAI OS is purpose-built for AI-enabled medical and edge devices. These come with the OS instead of being assembled from separate projects:</p>
<ul>
<li><strong>One system you can read end to end.</strong> The kernel, network stack, TLS, SSH and filesystem are a single <code>no_std</code> binary.</li>
<li><strong>AI on the device.</strong> A MicroPython VM, on-device language and vision runtimes, and a built-in agent.</li>
<li><strong>A verifiable audit trail and signed updates.</strong> The device verifies its own hash-chained audit log, and A/B updates are signed.</li>
<li><strong>Medical protocol listeners.</strong> FHIR, HL7, DICOM and IEEE 11073, over mutual TLS, a read-only client for FHIR and HL7 servers, and an experimental way for a clinician to send device readings to an EHR.</li>
<li><strong>Post-quantum cryptography by default.</strong> Hybrid key exchange and ML-DSA-65 signatures for TLS and SSH.</li>
</ul>
<p>It is built for this job and is not a general replacement for Linux; what is still to come is listed below.</p>
</section>

<section>
<h2>At a glance</h2>
<div class="spec">
{row("Language", "Rust with <code>no_std</code>, plus a small AArch64 assembly entry file (" + L("src/boot.S", "src/boot.S") + "). Roughly " + _SRC_TXT + " lines of Rust under " + L("src", "src/") + ".")}
{row("Architecture", "AArch64: the kernel runs at EL1; static applications and signed driver probes can run at EL0. Reference platform is QEMU <code>virt</code>; the Orange Pi 5B (RK3588S) and the Orange Pi 5 Plus (RK3588) boot on silicon.")}
{row("Kernel model", "Monolithic EL1 services, with static EL0 processes in separate address spaces for RTOS applications and signed driver probes. The monolithic design decision is recorded in " + L("docs/rfcs/0001-el0-process-dispatch.md", "RFC 0001") + "; the implemented process ABI is in the " + L("docs/development/rtos-api.md", "RTOS guide") + ".")}
{row("Scheduling", "Cooperative run-to-completion EL1 services on core 0, with a nested service pump that keeps SSH and the medical listeners responsive while Python, the GUI or the LLM run (" + L("docs/architecture/service-loop-bounded-latency.md", "design record") + "). EL0 priority/round-robin scheduling is implemented; timer pre-emption is optional and default-off.")}
{row("Memory", "EL1 MMU with section-aware permissions, a page-frame allocator and a free-list heap. When the optional high-memory model heap is enabled, a boot-time write and readback sweep guards it.")}
{row("Interrupts", "GICv2 on QEMU <code>virt</code> and GICv3 on the RK3588, with generic-timer interrupt dispatch.")}
{row("Multiple cores", "Secondary cores run only a lock-free worker mailbox (matrix-vector work for the LLM runtime, and row bands for image operations), or stay parked. Everything else runs on core 0.")}
{row("Storage", "EFS2, a log-structured filesystem with integrity-tagged metadata, over virtio-blk, SD (DWMMC) or an in-RAM stub.")}
{row("Network and security", "A native IPv4 stack, a custom TLS 1.3, SSH and SFTP servers, a firewall, and a hash-chained audit log, all inside the kernel binary.")}
{row("Updates", "A/B over-the-air state machine with signed artifacts and rollback and replay protection.")}
{row("Language runtimes", "A MicroPython VM and the on-device LLM and NXGraph runtimes run inside the kernel image.")}
</div>
</section>

<section>
<h2>Boot sequence</h2>
<ol class="steps">
<li>Reset enters <code>_start</code> in <code>src/boot.S</code>, which installs the exception vectors, sets up the stack and clears BSS.</li>
<li>Control passes to <code>kmain</code> in <code>src/main.rs</code>, which brings up the console UART, interrupts and the timer.</li>
<li>The MMU, heap and frame allocator come online.</li>
<li>Drivers initialize according to the board's Cargo features.</li>
<li>Services start under a supervisor: filesystem, network, SSH and the listeners.</li>
<li>The console opens.</li>
</ol>
<p>On the Orange Pi 5B a minimal skeleton bootloader (<code>boot/rk3588-skeleton</code>) can chain-load TF-A BL31 and enter the kernel at <code>0x00480000</code>. On the Orange Pi 5 Plus the loader in the SPI flash loads TF-A BL31 and the kernel from the SD card. Under QEMU the kernel loads at <code>0x40080000</code>.</p>
</section>

<section>
<h2>When something goes wrong</h2>
<p>A panic, fatal trap or hang ends in a recorded reset, not a silent freeze. The kernel prints a dump, stores a reset record (core, exception registers, panic location), and resets through PSCI or the RK3588 reset unit. A hardware watchdog catches a stalled main loop. After five consecutive fault resets the device holds in a safe state instead of looping. The next boot reports why the last one ended with the <code>fault</code> command. This is QEMU-verified; board evidence is still being gathered. See the {L("docs/architecture/fault-response.md", "fault-response notes")}.</p>
</section>

<section>
<h2>Where to look in the source</h2>
<table>
<thead><tr><th>Path</th><th>What is there</th></tr></thead>
<tbody>
<tr><td>{L("src/boot.S", "src/boot.S")}</td><td>Reset entry, exception vectors</td></tr>
<tr><td>{L("src/main.rs", "src/main.rs")}</td><td><code>kmain</code>, panic path, feature wiring</td></tr>
<tr><td>{L("src/kernel", "src/kernel/")}</td><td>Core, security, storage, AI, agent, graphics, medical and service modules</td></tr>
<tr><td>{L("src/drivers", "src/drivers/")}</td><td>UART, GIC, timer, PCIe and virtio, USB, display, camera, storage, audio, NPU and GPU</td></tr>
<tr><td>{L("boot/rk3588-skeleton", "boot/rk3588-skeleton/")}</td><td>Minimal RK3588 bootloader (a separate crate)</td></tr>
<tr><td>{L("micropython_port", "micropython_port/")}</td><td>The MicroPython port and device-side Python shims</td></tr>
<tr><td>{L("docs/architecture", "docs/architecture/")}</td><td>Architecture notes, including the {L("docs/architecture/system-overview.md", "system overview")}</td></tr>
</tbody>
</table>
</section>

<section>
<h2>Still to come</h2>
<ul>
<li>EL1 pre-emption is not available: long kernel jobs rely on the service pump. EL0 timer pre-emption exists behind a default-off build feature and is not board-verified.</li>
<li>EL0 processes have separate address spaces, but EL1 services and native driver modules remain fully privileged and share the monolithic kernel trust boundary. See <a href="{R}SECURITY.md">SECURITY.md</a>.</li>
<li>IOMMU isolation for the NPU runs on the Orange Pi 5B. Other DMA-capable devices (display, video decoder, USB, Ethernet) can still reach all memory until they are covered.</li>
<li>IPv4 only.</li>
<li>Hardware support is the Orange Pi 5B and the Orange Pi 5 Plus on silicon, plus QEMU.</li>
</ul>
<p>Open work on these is on the <a href="roadmap.html">Roadmap</a>.</p>
</section>

<section>
<h2>How NexusAI OS is built</h2>
<p>NexusAI OS is written by AI.</p>
<p><strong>What checks it.</strong> Changes run through the build, host unit tests, QEMU scenario suites, fuzzing of the protocol parsers, license and dependency gates, secret scanning and a documentation claims checker. The gates are in the <a href="{R}.github/workflows/ci.yml">CI workflow</a>.</p>
<p><strong>Next for assurance.</strong> An external security audit and a scan for code copied from other projects. Both are on the <a href="roadmap.html">Roadmap</a>, and <a href="{R}THIRD_PARTY.md">THIRD_PARTY.md</a> records what we know about borrowed code.</p>
<p>Contributions are welcome. See <a href="{R}CONTRIBUTING.md">CONTRIBUTING.md</a>.</p>
</section>
"""
