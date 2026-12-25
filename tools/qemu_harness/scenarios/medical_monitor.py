"""test-medical-gui: the medical monitor screen end to end (2026-11-04, phase 1 T9).

Drives the Task 7 console verbs over the serial console and watches the
virtio-gpu display over QMP:
- `vitals sim start normal` feeds the bus; `vitals show hr` reads a value,
- `monitor anesthesia_or` opens the preset; two screendumps 1 s apart show
  the waveform sweep moving in the LEFT HALF (Ruling 8: presets split
  waves | vitals 1/2 | 1/2) while the numerics in the RIGHT THIRD stay put
  (partial redraw; numerics publish every 1 s with +-1 LSB jitter),
- ESC returns to the prompt,
- the `lead_off` scenario (fault at 15 s sim time) flips ecg_ii to `---`,
- demo mode (Task 10): with the simulator stopped, `monitor pacu demo` prints
  `monitor: demo demo`, the window opens and its waves move, and after ESC
  `vitals status` shows the simulator stopped again (demo started it, so
  demo stops it),
- an unknown preset and a preset whose limits are widened below the catalog
  are refused with their stable messages,
- (phase 2a Task 6) a window with every phase-2a kind opens, draws its event
  buttons, takes a press on one and closes on ESC.
"""
import os
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

# Observed on QEMU 2026-11-04 (final review E1): wave motion changes ~2704 px
# in the left half between dumps 1.5 s apart; the right third changes ~534 px,
# all of it a numeric tick (+-1 LSB jitter repaints a few value glyphs), never
# a full repaint.  MOTION_MIN is far below the observed sweep delta but far
# above zero; STABLE_MAX_FRAC is the brief's 5 %.
MOTION_MIN = 200
STABLE_MAX_FRAC = 0.05
# The fixed NOT FOR PRIMARY MONITORING footer (spec Global Constraints) lives
# in the bottom FOOTER_H rows of the window (ui_layout::FOOTER_H).  ~45 glyphs
# at scale 1 light well over a thousand pixels; FOOTER_MIN only proves text
# is there at all, not its wording (the transcript cannot show the screen).
def _count_colour(buf, rgb):
    """How many pixels are exactly `rgb`."""
    want = bytes(rgb)
    return sum(1 for i in range(0, len(buf) - 2, 3) if buf[i : i + 3] == want)


FOOTER_H = 28
FOOTER_MIN = 150


def _write_cmd(path, lines, mode="w"):
    body = ", ".join(repr(l) for l in lines)
    return f"python -c f=open('{path}','{mode}'); f.write(chr(10).join([{body}])+chr(10)); f.close()"


def _write_long(con, path, lines, chunk=4):
    """`_write_cmd` in chunks: the console line editor cuts a line at ~512
    bytes (the p2a document's single write lost its closing `()`)."""
    for k in range(0, len(lines), chunk):
        con.run(_write_cmd(path, lines[k : k + chunk], "w" if k == 0 else "a"), timeout=120)


def _read_ppm(path):
    with open(path, "rb") as fh:
        data = fh.read()
    parts = data.split(b"\n", 3)  # P6\n<w> <h>\n<max>\n<rgb...>
    w, h = map(int, parts[1].split())
    return w, h, parts[3][: w * h * 3]


def _green(row):
    """Green-dominant pixels in an RGB byte row."""
    return sum(1 for i in range(0, len(row), 3) if row[i + 1] > row[i] + 40 and row[i + 1] > row[i + 2] + 40)


def _region_stats(a, b, w, h, x0, x1):
    """(changed pixels, total pixels, green-dominant in a, green-dominant in b)
    over columns [x0, x1) of two equally sized RGB buffers."""
    changed = ga = gb = 0
    for y in range(h):
        ra = a[(y * w + x0) * 3 : (y * w + x1) * 3]
        rb = b[(y * w + x0) * 3 : (y * w + x1) * 3]
        if ra == rb:  # identical row: green counts are equal, skip the pixel diff
            n = _green(ra)
            ga += n
            gb += n
            continue
        for i in range(0, len(ra), 3):
            if ra[i : i + 3] != rb[i : i + 3]:
                changed += 1
        ga += _green(ra)
        gb += _green(rb)
    return changed, (x1 - x0) * h, ga, gb


def _footer_ink(buf, w, h):
    """Pixels in the bottom FOOTER_H rows that differ from the band's most
    common colour (its background)."""
    band = buf[(h - FOOTER_H) * w * 3 : h * w * 3]
    px = [band[i : i + 3] for i in range(0, len(band), 3)]
    counts = {}
    for p in px:
        counts[p] = counts.get(p, 0) + 1
    bg = max(counts, key=counts.get)
    return len(px) - counts[bg]


# central_station: each of the four tile columns (one bed tile each) carries at
# least this many non-background pixels (a tile's name/values/note glyphs).
QUAD_INK_MIN = 300


def _quadrant_ink(buf, w, h):
    """Non-background pixel count in each of four equal-width columns of the
    top half of the screen (one bed tile per column in central_station);
    background = the most common colour.  (Was 2x2 quadrants until 2026-11-06,
    which only passed because a widget box differed from the themed window.)"""
    counts = {}
    for i in range(0, w * h * 3, 3 * 7):
        p = buf[i : i + 3]
        counts[p] = counts.get(p, 0) + 1
    bg = max(counts, key=counts.get)
    out = []
    for k in range(4):
        x0, x1 = k * w // 4, (k + 1) * w // 4
        n = 0
        for y in range(0, h // 2, 2):
            row = buf[(y * w + x0) * 3 : (y * w + x1) * 3]
            n += sum(1 for i in range(0, len(row), 3) if row[i : i + 3] != bg)
        out.append(n)
    return out


# ui_engine MED_BUTTON (0xFF263240): the phase-2a event / Start BP buttons.
MED_BUTTON = (0x26, 0x32, 0x40)


def _find_colour(buf, w, h, rgb):
    """Centre of the first horizontal run (>= 20 px) of exactly `rgb`,
    scanning rows top-down, or None."""
    want = bytes(rgb)
    for y in range(h):
        row = buf[y * w * 3 : (y + 1) * w * 3]
        start = row.find(want * 20)
        while start != -1 and start % 3:
            start = row.find(want * 20, start + 1)
        if start != -1:
            x0 = start // 3
            x1 = x0
            while x1 < w and row[x1 * 3 : x1 * 3 + 3] == want:
                x1 += 1
            return ((x0 + x1) // 2, y + 12)
    return None


def run(kernel, log, cpu_args):
    tmp = tempfile.mkdtemp(prefix="medq")
    sock = os.path.join(tmp, "qmp.sock")
    extra = [
        "-device", "virtio-gpu-pci",
        "-device", "virtio-keyboard-pci",
        "-device", "virtio-mouse-pci",
        "-qmp", f"unix:{sock},server=on,wait=off",
    ]
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra)
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            shots_dir = os.path.join(os.path.dirname(os.path.abspath(log)), "medical-shots")
            os.makedirs(shots_dir, exist_ok=True)

            out = con.run("vitals sim start normal", timeout=60)
            assert "vitals: sim normal started" in out, out
            time.sleep(3)  # numerics publish each second; let hr settle
            out = con.run("vitals show hr", timeout=60)
            assert re.search(r"hr 7\d bpm ok", out), out

            # Beds (phase 2a Task 3): a second bed runs beside the local one,
            # takes events, refuses an out-of-range bed and an event on a bed
            # with no source, and stopping it leaves the local sim running.
            out = con.run("vitals sim start desaturation bed=2", timeout=60)
            assert "vitals: bed2 sim desaturation started" in out, out
            out = con.run("vitals status", timeout=60)
            assert "vitals: sim normal running" in out, out
            assert "vitals: bed2 sim desaturation running" in out, out
            out = con.run("vitals event Induction bed=2", timeout=60)
            assert "vitals: bed2 event Induction" in out, out
            out = con.run("vitals event Induction bed=5", timeout=60)
            assert "vitals: bed5 no source" in out, out
            out = con.run("vitals sim start normal bed=9", timeout=60)
            assert "vitals: bed must be 0..8" in out, out
            out = con.run("vitals sim stop bed=2", timeout=60)
            assert "vitals: bed2 sim stopped" in out, out
            out = con.run("vitals status", timeout=60)
            assert "vitals: sim normal running" in out, out
            assert "bed2 sim" not in out, out

            con.send_line("monitor anesthesia_or")
            time.sleep(8)  # window build + first frames
            pa = os.path.join(shots_dir, "monitor-a.ppm")
            pb = os.path.join(shots_dir, "monitor-b.ppm")
            qmp.screendump(pa)
            time.sleep(1.5)
            qmp.screendump(pb)
            w, h, a = _read_ppm(pa)
            w2, h2, b = _read_ppm(pb)
            assert (w, h) == (w2, h2), "screendump size changed"
            ch, tot, ga, gb = _region_stats(a, b, w, h, 0, w // 2)
            print(f"medical: left half changed {ch}/{tot} px, green {ga} -> {gb}")
            assert ch >= MOTION_MIN, f"wave sweep not moving: only {ch} px changed in the left half ({pa}, {pb})"
            assert ga != gb, f"green-dominant pixel count unchanged ({ga}): sweep not moving"
            ch3, tot3, _, _ = _region_stats(a, b, w, h, (2 * w) // 3, w)
            print(f"medical: right third changed {ch3}/{tot3} px ({100.0 * ch3 / tot3:.3f} %)")
            assert ch3 < STABLE_MAX_FRAC * tot3, (
                f"numerics not stable: {ch3}/{tot3} px changed in the right third ({pa}, {pb})")
            ink = _footer_ink(b, w, h)
            print(f"medical: footer band ink {ink} px")
            assert ink >= FOOTER_MIN, f"footer band (bottom {FOOTER_H} px) is blank: {ink} px ({pb})"

            qmp.tap("esc")
            con.expect(r" % ", 60)

            out = con.run("vitals sim start lead_off", timeout=60)
            assert "vitals: sim lead_off started" in out, out
            # Fault begins at 15 s sim time: poll the guest instead of sleeping.
            deadline = time.monotonic() + 40
            while True:
                out = con.run("vitals show ecg_ii", timeout=60)
                if re.search(r"ecg_ii --- mV lead_off", out):
                    break
                assert time.monotonic() < deadline, f"ecg_ii never went lead_off: {out}"
                time.sleep(2)

            out = con.run("monitor nosuch", timeout=60)
            assert "monitor: no such preset nosuch" in out, out

            out = con.run("vitals sim stop", timeout=60)
            con.send_line("monitor pacu demo")
            con.expect(r"monitor: demo demo", 60)
            time.sleep(8)
            da = os.path.join(shots_dir, "demo-a.ppm")
            db = os.path.join(shots_dir, "demo-b.ppm")
            qmp.screendump(da)
            time.sleep(1.5)
            qmp.screendump(db)
            w, h, a = _read_ppm(da)
            _, _, b = _read_ppm(db)
            ch, tot, ga, gb = _region_stats(a, b, w, h, 0, w // 2)
            print(f"medical: demo left half changed {ch}/{tot} px")
            assert ch >= MOTION_MIN, f"demo window not moving: only {ch} px changed ({da}, {db})"
            qmp.tap("esc")
            con.expect(r" % ", 60)
            out = con.run("vitals status", timeout=60)
            assert "vitals: sim off" in out, out

            con.run("mkdir /var/medical", timeout=60)
            con.run("mkdir /var/medical/presets", timeout=60)
            nxui = ['window "Bad"', "  alarm_bar", "  vital src=spo2 lo=80"]
            con.run(_write_cmd("/var/medical/presets/bad.nxui", nxui), timeout=120)
            con.run(_write_cmd("/var/medical/presets/bad.json", ['{"required": []}']), timeout=120)
            out = con.run("monitor bad", timeout=60)
            assert "monitor: limit-widened" in out, out

            # Phase 2a widgets (Task 6): every new kind in one window, local
            # icu sim + a ward sim on bed 2 (bed 1 has no source: NO SIGNAL).
            # Smoke only: it opens, the event buttons draw, a press on the
            # first one (Induction) is taken without a crash, ESC closes.
            out = con.run("vitals sim start icu", timeout=60)
            assert "vitals: sim icu started" in out, out
            out = con.run("vitals sim start ward bed=2", timeout=60)
            assert "vitals: bed2 sim ward started" in out, out
            p2a = [
                'window "Phase 2a"',
                "  row",
                "    trend src=nibp window=15m h=120",
                '    trend_table src="hr,spo2" interval=1m rows=2',
                '  events options="Induction,Tourniquet,Antibiotic"',
                "  row",
                "    case_timer",
                "    case_timer kind=tourniquet seconds=3600",
                "    nibp_cycle",
                "  row",
                '    infusion src=infusion_1 label="Propofol"',
                "    infusion src=infusion_2",
                '  fluid_balance src="uo,ebl"',
                "  bed_grid beds=3 cols=3 mode=case",
            ]
            _write_long(con, "/var/medical/presets/p2a.nxui", p2a)
            con.run(_write_cmd("/var/medical/presets/p2a.json", ['{"required": []}']), timeout=120)
            con.send_line("monitor p2a")
            time.sleep(8)
            pc = os.path.join(shots_dir, "p2a-a.ppm")
            qmp.screendump(pc)
            w, h, a = _read_ppm(pc)
            btn = _find_colour(a, w, h, MED_BUTTON)
            assert btn is not None, f"no event button drawn ({pc})"
            print(f"medical: p2a first event button at {btn}")
            qmp.mouse_to(*btn)
            qmp.click()
            time.sleep(6)  # one trend period: the marker and timers redraw
            pd = os.path.join(shots_dir, "p2a-b.ppm")
            qmp.screendump(pd)
            _, _, b = _read_ppm(pd)
            assert _find_colour(b, w, h, MED_BUTTON) is not None, f"p2a window gone after press ({pd})"
            qmp.tap("esc")
            con.expect(r" % ", 60)
            con.run("vitals sim stop bed=2", timeout=60)
            con.run("vitals sim stop", timeout=60)

            # ── Phase 2b (2026-11-05): customise, route, save, gate fallback ──
            # 1. Customise in words: ops apply, the window opens, ESC closes.
            con.send_line("monitor anesthesia_or add cvp, drop bis, bigger spo2")
            out = con.expect(r"monitor: applied add vital cvp", 60)
            con.expect(r"monitor: applied remove bis", 30)
            con.expect(r"monitor: applied size spo2 l", 30)
            time.sleep(6)
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 2. A required reading can never be removed: refused at intent
            # level (note + kept), the window opens unchanged.  (The
            # policy-level backstop is host-tested; the console prints the
            # note from the intent layer.)
            con.send_line("monitor anesthesia_or remove spo2")
            con.expect(r"monitor: note spo2: required on this preset, kept", 60)
            time.sleep(6)
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 3. Words route to a preset over BM25.
            con.send_line("monitor recovery room")
            con.expect(r"monitor: chose pacu", 60)
            time.sleep(6)
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 4. Save the last shown (pacu) as a user preset; it opens by
            # name; a builtin name is refused.
            out = con.run("monitor save mymon", timeout=60)
            assert "monitor: saved mymon" in out, out
            con.send_line("monitor mymon")
            time.sleep(6)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            out = con.run("monitor save anesthesia_or", timeout=60)
            assert "monitor: save: builtin-name" in out, out
            out = con.run("monitor save ../x", timeout=60)
            assert "monitor: save: bad-name" in out, out

            # 5. `monitor last` reopens the last shown screen (mymon).
            con.send_line("monitor last")
            time.sleep(6)
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 6. (Dropped: `gui <words>` without a model is refused by design
            # before synthesis — cli.rs "no AI model available for free-form
            # synthesis".  The no-gate keyword fallback is covered on the
            # `monitor <words>` path above and by the host decision tests.)

            # 7. "monitor the cpu load" still goes to chat (never `monitor:`).
            out = con.run("monitor the cpu load", timeout=90)
            assert "monitor:" not in out, out

            # 8. Phase 3 (2026-11-05): the EEG DSA preset draws a wave_stack,
            # a spectrogram and a strip from the neuro demo scenario; the
            # display must CHANGE between dumps (the sweep is alive) and no
            # traceback may appear.
            con.send_line("monitor eeg_dsa demo")
            con.expect(r"monitor: eeg_dsa on the display", 60)
            time.sleep(8)
            ea = os.path.join(shots_dir, "eeg-a.ppm")
            eb = os.path.join(shots_dir, "eeg-b.ppm")
            qmp.screendump(ea)
            time.sleep(2)
            qmp.screendump(eb)
            w, h, a = _read_ppm(ea)
            _, _, b = _read_ppm(eb)
            ch, tot, _, _ = _region_stats(a, b, w, h, 0, w // 2)
            print(f"medical: eeg_dsa left half changed {ch}/{tot} px")
            assert ch >= MOTION_MIN, f"eeg_dsa not drawing ({ea}, {eb})"
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 9. Phase 4: the ultrasound preset shows the synthetic sector
            # frame (dark sector corners, speckled fan) and the cine moves.
            con.send_line("monitor us_live demo")
            con.expect(r"monitor: us_live on the display", 60)
            time.sleep(8)
            ua = os.path.join(shots_dir, "us-a.ppm")
            ub = os.path.join(shots_dir, "us-b.ppm")
            qmp.screendump(ua)
            time.sleep(1.5)
            qmp.screendump(ub)
            w, h, a = _read_ppm(ua)
            _, _, b = _read_ppm(ub)
            # The B-mode frame occupies the left half's middle band; it must
            # be non-uniform (speckle) and the cine strip below must move.
            mid = [a[(h // 2) * w * 3 + x * 3] for x in range(w // 8, w // 3)]
            assert max(mid) - min(mid) > 40, f"us frame looks blank ({ua})"
            ch, tot, _, _ = _region_stats(a, b, w, h, 0, w)
            print(f"medical: us_live changed {ch}/{tot} px")
            assert ch >= MOTION_MIN, f"us_live cine not moving ({ua}, {ub})"
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 10. Phase 2a Task 8/9 (2026-11-06): anesthesia record export.
            # The induction_case demo logs Induction at 10 s; the console is
            # busy while the window is up, so wait past it, then TAB to the
            # Export button (the only app-level focusable) and press ENTER.
            # Notices go on so the engine's status line reaches the UART.
            con.run("console notices on", timeout=60)
            con.send_line("monitor anesthesia_record demo")
            con.expect(r"monitor: anesthesia_record on the display", 60)
            time.sleep(16)
            qmp.tap("tab")
            qmp.tap("ret")
            # No file name: the notice goes to the console log too (2026-12-24).
            con.expect(r"vitals: record exported\s", 30)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            out = con.run("ls /var/medical/records", timeout=60)
            m = re.search(r"(case\w+\.txt)", out)
            assert m, f"no exported record listed: {out}"
            out = con.run(f"cat /var/medical/records/{m.group(1)}", timeout=60)
            assert "NOT FOR PRIMARY MONITORING - SIMULATED" in out, out
            assert "event,Induction," in out, out
            # Review Focus 5: a crafted case name is refused, nothing is written.
            out = con.run("vitals export ../x", timeout=60)
            assert "vitals: bad case name" in out, out
            out = con.run("vitals export a/b", timeout=60)
            assert "vitals: bad case name" in out, out

            # Fix round 1 (2026-11-06): the banner is sticky - a record
            # exported after the simulator stopped is still SIMULATED, never
            # DEVICE; an existing case name is not overwritten; an ACL deny
            # is reported and leaves a failure row in the structured log.
            con.run("vitals sim start normal", timeout=60)
            time.sleep(6)
            con.run("vitals sim stop", timeout=60)
            out = con.run("vitals export aftersim", timeout=60)
            assert "vitals: exported /var/medical/records/aftersim.txt" in out, out
            out = con.run("cat /var/medical/records/aftersim.txt", timeout=60)
            first = [l for l in out.splitlines() if "NOT FOR PRIMARY" in l]
            assert first and "SIMULATED" in first[0] and "DEVICE" not in first[0], out
            out = con.run("vitals export aftersim", timeout=60)
            assert "already exists" in out, out
            con.run("fs acl set deny /var/medical", timeout=60)
            out = con.run("vitals export c1", timeout=60)
            assert "write denied by fs acl" in out, out
            con.run("fs acl remove /var/medical", timeout=60)
            out = con.run("ls /var/medical/records", timeout=60)
            assert "c1.txt" not in out, out
            # The structured log flushes in the background: poll for the rows.
            deadline = time.monotonic() + 60
            while True:
                out = con.run("log show event 200", timeout=60)
                if "acl-denied" in out:
                    break
                assert time.monotonic() < deadline, f"no acl-denied log row: {out}"
                time.sleep(3)
            assert "action=medical.record.export" in out and "outcome=failure" in out, out
            assert re.search(r"outcome=success reason=[0-9a-f]{64} ", out), out

            # 11. Phase 2a Task 7/9: the 4-bed central station shows ink in
            # every quadrant (each bed tile draws), not just one.
            con.send_line("monitor central_station demo")
            con.expect(r"monitor: central_station on the display", 60)
            time.sleep(10)
            cs = os.path.join(shots_dir, "central.ppm")
            qmp.screendump(cs)
            w, h, a = _read_ppm(cs)
            quads = _quadrant_ink(a, w, h)
            print(f"medical: central_station tile-column ink {quads}")
            assert min(quads) >= QUAD_INK_MIN, f"a central_station tile column is blank: {quads} ({cs})"
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 12. Settings Task 4 (2026-11-06): the `medical config` verb.
            out = con.run("medical config show", timeout=60)
            assert "units.pressure = mmhg (default)" in out, out
            assert "display.trend_window = 1h (default)" in out, out
            out = con.run("medical config set units.bogus x", timeout=60)
            assert "medical config: unknown-key" in out, out
            out = con.run("medical config set units.pressure psi", timeout=60)
            assert "medical config: bad-value" in out, out
            # Limits can be tightened, never widened.
            out = con.run("medical config set limit.spo2.lo 80", timeout=60)
            assert "medical config: would-widen" in out and "tightened" in out, out
            # (hr, not spo2, for the shown value: this harness's run() stops at
            # the first " % " - the prompt pattern - and SpO2's unit is "%".)
            out = con.run("medical config set limit.hr.hi 110", timeout=60)
            assert "medical config: limit.hr.hi = 110" in out, out
            out = con.run("medical config set units.pressure kpa", timeout=60)
            assert "medical config: units.pressure = kpa" in out, out
            assert "applies the next time a screen is opened" in out, out
            out = con.run("medical config show", timeout=60)
            assert "units.pressure = kpa" in out and "limit.hr.hi = 110 bpm (tightened)" in out, out
            # Persisted as plain key=value (kernel-written; ACL does not apply).
            out = con.run("cat /etc/agentic/medical/settings.conf", timeout=60)
            assert "units.pressure=kpa" in out and "limit.hr.hi=110" in out, out
            # `vitals show` follows the unit choice immediately (read per call).
            con.run("vitals sim start normal", timeout=60)
            out = con.run("vitals show abp", timeout=60)
            assert " kPa " in out and "mmHg" not in out, out
            out = con.run("medical config reset limit.hr.hi", timeout=60)
            assert "medical config: reset limit.hr.hi" in out, out
            out = con.run("medical config reset", timeout=60)
            assert "medical config: reset all settings" in out, out
            out = con.run("vitals show abp", timeout=60)
            assert "mmHg" in out and "kPa" not in out, out
            out = con.run("medical config set", timeout=60)
            assert "usage: medical config" in out, out
            con.run("vitals sim stop", timeout=60)

            # 13. Settings Task 5 (2026-11-06): the settings window.  Focus
            # order: 10 settings widgets, limit signal/bound/value (13), then
            # Save, Reset limit, Quit.
            def open_settings():
                con.send_line("monitor settings")
                con.expect(r"monitor: settings window", 60)
                time.sleep(5)

            def close_settings():
                qmp.tap("esc")
                con.expect(r" % ", 60)

            def tabs(n):
                for _ in range(n):
                    qmp.tap("tab")

            # a. Cycle the pressure unit to kPa and Save.
            open_settings()
            qmp.tap("spc")  # cycles the focused select (arrow keys are not mapped from QMP)
            tabs(13)
            qmp.tap("ret")
            time.sleep(2)
            close_settings()
            out = con.run("medical config show", timeout=60)
            assert "units.pressure = kpa" in out, out
            # b. Reopen and Save UNTOUCHED: the window starts from the current
            # settings, so nothing changes (a window showing defaults would
            # silently revert units.pressure to mmhg here).
            open_settings()
            tabs(13)
            qmp.tap("ret")
            time.sleep(2)
            close_settings()
            out = con.run("medical config show", timeout=60)
            assert "units.pressure = kpa" in out, out
            # c. A rejected Save (widening a limit) applies nothing and the
            # window stays open (it must not close with an error).
            open_settings()
            tabs(10)
            qmp.type_text("spo2")
            tabs(2)
            qmp.type_text("80")
            time.sleep(1)
            before = os.path.join(shots_dir, "settings-before.ppm")
            after = os.path.join(shots_dir, "settings-after.ppm")
            qmp.screendump(before)
            qmp.tap("tab")
            qmp.tap("ret")
            time.sleep(2)
            qmp.screendump(after)
            w, h, a = _read_ppm(before)
            _, _, b = _read_ppm(after)
            changed, total, _, _ = _region_stats(a, b, w, h, 0, w)
            print(f"settings: rejected Save changed {changed}/{total} px")
            assert changed < total // 12, f"the window closed on a rejected Save ({changed}/{total})"
            close_settings()
            out = con.run("medical config show", timeout=60)
            assert "limit.spo2.lo" not in out, out
            # d. A valid limit edit (hr upper bound 110) is saved.
            open_settings()
            tabs(10)
            qmp.type_text("hr")
            qmp.tap("tab")
            qmp.tap("spc")
            qmp.tap("tab")
            qmp.type_text("110")
            qmp.tap("tab")
            qmp.tap("ret")
            time.sleep(2)
            close_settings()
            out = con.run("medical config show", timeout=60)
            assert "limit.hr.hi = 110 bpm (tightened)" in out, out
            out = con.run("medical config reset", timeout=60)
            assert "reset all settings" in out, out

            # 14. Settings Task 6 (2026-11-06): settings through the REAL engine.
            # A monitoring document is loaded and polled; what its widgets show
            # is read back (the Python-renderer view: value, then the note).
            con.run("vitals sim start normal", timeout=60)
            _write_long(con, "/var/cfg_probe.py", [
                "import ui, _gui",
                "SRC = 'window \"T\"\\n  alarm_bar\\n  vital src=hr\\n  vital src=temp_core\\n  vital_group src=abp\\n'",
                "app = ui.load(SRC)",
                "h = app._h",
                "for _ in range(80):",
                "    _gui.ui_poll(h)",
                "seen = {}",
                "i = 0",
                "while True:",
                "    n = _gui.ui_node(h, i)",
                "    if n is None:",
                "        break",
                "    if n[1]:",
                "        seen[n[1]] = n[7]",
                "    i += 1",
                "app.close()",
                "print('CFG', repr(seen.get('hr')), repr(seen.get('temp_core')), repr(seen.get('abp')))",
            ])
            probe = "python -c exec(open('/var/cfg_probe.py').read())"
            out = con.run(probe, timeout=120)
            m = re.search(r"CFG '([^']*)' '([^']*)' '([^']*)'", out)
            assert m, out
            assert re.match(r"^7\d\\n?$", m.group(1)) or m.group(1).startswith("7"), out  # base units: hr 7x, no note
            assert m.group(2).startswith("36."), out  # temp_core in C
            assert re.match(r"^1[12]\d/\d\d \(\d\d\)", m.group(3)), out  # abp in mmHg
            for cmd in ("units.temperature f", "units.pressure kpa", "limit.hr.hi 70"):
                out = con.run("medical config set " + cmd, timeout=60)
                assert "medical config: " + cmd.replace(" ", " = ") in out, out
            out = con.run(probe, timeout=120)
            m = re.search(r"CFG '([^']*)' '([^']*)' '([^']*)'", out)
            assert m, out
            assert re.search(r"HR ECG 7\d > 70", m.group(1)), f"tightened HR limit did not alarm: {out}"
            assert m.group(2).startswith("98."), f"temperature not shown in F: {out}"
            assert re.match(r"^1[56]\.\d/\d\.\d \(1[12]\.\d\)", m.group(3)), f"abp not shown in kPa: {out}"
            con.run("medical config reset", timeout=60)

            # An exported record names its units and carries converted values.
            con.run("medical config set units.temperature f", timeout=60)
            time.sleep(16)  # a few 5 s trend samples
            out = con.run("vitals export unitcase", timeout=60)
            out = con.run("cat /var/medical/records/unitcase.txt", timeout=60)
            assert re.search(r"units,pressure=mmHg,co2=mmHg,temperature=F,glucose=mg/dL", out), out
            assert re.search(r"\b9[78]\.\d\b", out), f"no F value in the record: {out}"
            con.run("medical config reset", timeout=60)

            # High contrast changes the drawn colours (real rendering).
            ecg_normal, ecg_high = (0, 230, 118), (64, 255, 128)
            for opt, want, gone in (("normal", ecg_normal, ecg_high), ("high", ecg_high, ecg_normal)):
                if opt == "high":
                    con.run("medical config set display.contrast high", timeout=60)
                con.send_line("monitor pacu")
                con.expect(r"monitor: pacu on the display", 60)
                time.sleep(8)
                shot = os.path.join(shots_dir, f"contrast-{opt}.ppm")
                qmp.screendump(shot)
                w, h, a = _read_ppm(shot)
                n_want, n_gone = _count_colour(a, want), _count_colour(a, gone)
                print(f"settings: contrast {opt}: {n_want} px of the expected ECG colour, {n_gone} of the other")
                assert n_want > 50 and n_gone == 0, f"{opt}: {n_want}/{n_gone} ({shot})"
                # Board request 2026-11-06: the screen sits on pure black, not
                # the desktop theme.
                n_black = _count_colour(a, (0, 0, 0))
                print(f"settings: background {opt}: {n_black} black px of {w * h}")
                assert n_black > (w * h) * 0.40, f"{opt}: background {n_black} ({shot})"
                qmp.tap("esc")
                con.expect(r" % ", 60)
            con.run("medical config reset", timeout=60)

            # 15. Final review fixes (2026-11-06): the scenario settings are
            # read, and a settings window cannot come from /var or an edit.
            con.run("vitals sim stop", timeout=60)
            out = con.run("medical config set sim.scenario icu", timeout=60)
            assert "medical config: sim.scenario = icu" in out, out
            out = con.run("vitals sim start", timeout=60)
            assert "sim icu started" in out, out
            con.run("vitals sim stop", timeout=60)
            out = con.run("medical config set demo.scenario icu", timeout=60)
            assert "medical config: demo.scenario = icu" in out, out
            con.send_line("monitor pacu demo")
            con.expect(r"monitor: demo icu", 60)
            time.sleep(3)
            qmp.tap("esc")
            con.expect(r" % ", 60)
            con.run("medical config reset", timeout=60)
            con.run("mkdir /var/medical", timeout=60)
            con.run("mkdir /var/medical/presets", timeout=60)
            _write_long(con, "/var/medical/presets/fakeset.nxui", ['window "T"', '  label "x"'])
            _write_long(con, "/var/medical/presets/fakeset.json", [
                '{"summary":"x","keywords":["fakeset"],"family":"settings","required":[]}'])
            out = con.run("monitor fakeset", timeout=60)
            assert "settings window only opens from the unedited built-in preset" in out, out
            out = con.run("monitor medical_settings make the text bigger", timeout=60)
            assert "settings window only opens from the unedited built-in preset" in out, out
            # 16. Board report 2026-11-06: a garbled `monitor ...` line must not
            # leave the console stuck answering an agent question.  NOTE: this
            # QEMU build has no LLM, so the line stops at "no AI model" and the
            # guided flow never starts; the yield itself is pinned by the host
            # test guided_flow_yield_tests and needs an LLM image (the board)
            # to be seen end to end.  This step only guards the console.
            out = con.run("monitor lastmonitor last", timeout=60)
            out = con.run("medical config show", timeout=60)
            assert "units.pressure" in out and "agent: question" not in out, out
            out = con.run("vitals status", timeout=60)
            assert "agent: question" not in out, out
            con.run("cancel", timeout=60)

            # 17. Agent wiring (2026-11-06): `monitor list` is the read-only
            # listing behind the monitor_list tool; the settings window is not
            # offered in it.
            out = con.run("monitor list", timeout=60)
            assert "presets" in out and "anesthesia_or" in out and "central_station" in out, out
            assert "medical_settings" not in out, out
            # 2026-11-15: a fixed 64-entry dir buffer cut the list to 24 of 55;
            # every shipped preset (forms included) must be listed.
            shipped = {
                f[: -len(".json")]
                for f in os.listdir(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "..", "..", ".agents/nexusai/medical/presets"))
                if f.endswith(".json") and f != "medical_settings.json"
            }
            # (user presets saved by earlier steps are listed too, so check
            # names, not the count)
            listed = set(out.split())
            missing = sorted(shipped - listed)
            assert len(shipped) == 101 and not missing, (len(shipped), missing, out)
            # 19. Screen fill (2026-11-07): `monitor anesthesia_or demo` spreads
            # over the whole height above the footer.  The natural layout ends
            # ~640 px down a 800 px screen; the band just above the footer was
            # pure black then, so panel-coloured pixels there prove the fill.
            con.send_line("monitor anesthesia_or demo")
            con.expect(r"monitor: demo demo", 60)
            time.sleep(8)
            fa = os.path.join(shots_dir, "fill.ppm")
            qmp.screendump(fa)
            w, h, buf = _read_ppm(fa)
            y0, y1 = h - FOOTER_H - 100, h - FOOTER_H - 16
            band = buf[y0 * w * 3 : y1 * w * 3]
            lit = sum(1 for i in range(0, len(band), 3) if band[i : i + 3] != b"\x00\x00\x00")
            print(f"medical: anesthesia_or bottom band lit {lit}/{(y1 - y0) * w} px")
            assert lit > 0.2 * (y1 - y0) * w, f"bottom of the screen is empty: {lit} px lit ({fa})"
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 19b. Screens added 2026-11-27 (100 in all): every new monitoring,
            # ultrasound and video preset opens with its own demo scenario and
            # draws, and every new form opens by name.  A screen that failed
            # policy or layout on the device would print a refusal and leave
            # the display on the console, so "drew something" is the check.
            new_live = (
                "bp_monitor", "capnography", "crrt_trends", "depth_anesthesia", "ecg_six_lead",
                "ecmo_trends", "eeg_montage", "fluid_monitor", "hemodynamics",
                "infusion_board", "labor_overview", "nicu_transport", "photo_review",
                "pulse_oximetry", "resus_board", "rhythm_monitor", "scope_review",
                "sedation_monitor", "stepdown_monitor", "temperature_monitor",
                "triage_monitor", "us_dual", "us_ellipse", "us_mmode", "us_vitals",
                "vent_loops", "video_vitals", "ward_overview", "ward_round", "weaning_trial",
            )
            new_forms = (
                "bed_assignment", "call_log", "device_check", "fluid_intake_log",
                "glucose_entry", "linen_request", "maintenance_request", "meal_log",
                "sample_pickup", "sharps_log", "staff_signin", "supply_count",
                "transport_request", "visitor_log", "weight_entry",
            )
            for preset in new_live + new_forms:
                con.send_line("monitor %s%s" % (preset, " demo" if preset in new_live else ""))
                if preset in new_live:
                    con.expect(r"monitor: demo ", 60)
                time.sleep(6)
                ns = os.path.join(shots_dir, "new-%s.ppm" % preset)
                qmp.screendump(ns)
                w, h, buf = _read_ppm(ns)
                top = buf[: 60 * w * 3]
                title_ink = len(set(top[i : i + 3] for i in range(0, len(top), 3 * 5)))
                print(f"medical: new screen {preset} title-band colours {title_ink}")
                assert title_ink >= 2, f"{preset}: the window did not draw ({ns})"
                qmp.tap("esc")
                con.expect(r" % ", 60)

            # 20. Endoscopy demos (2026-11-07): the scripted scope video is in
            # colour (not gray) and the AI-style overlay box (0xFFC400) comes
            # and goes with the findings.  The standing "AI DEMO" tag is the
            # same colour and always there, so a box shows as the amber count
            # RISING above its tag-only floor; sampled until both states have
            # been seen.  Polled, not timed: under TCG the 320x240 frames
            # render slower than the 10 fps script.
            for preset in ("endoscopy_gi", "uro_endoscopy", "gastroscopy", "turbt", "turp"):
                con.send_line("monitor %s demo" % preset)
                con.expect(r"monitor: demo %s" % preset, 60)
                lo = hi = None
                coloured = 0
                deadline = time.time() + 240
                while time.time() < deadline:
                    time.sleep(2)
                    ea = os.path.join(shots_dir, "endo-%s.ppm" % preset)
                    qmp.screendump(ea)
                    w, h, buf = _read_ppm(ea)
                    amber = _count_colour(buf, (0xFF, 0xC4, 0x00))
                    lo = amber if lo is None else min(lo, amber)
                    hi = amber if hi is None else max(hi, amber)
                    coloured = max(
                        coloured,
                        sum(
                            1
                            for i in range(0, len(buf) - 2, 3 * 7)
                            if buf[i] > buf[i + 2] + 40 and buf[i] > 90
                        ),
                    )
                    if hi - lo > 250 and coloured > 500:
                        break
                print(f"medical: {preset} amber px {lo}..{hi}, mucosa-coloured samples {coloured}")
                assert coloured > 500, f"{preset}: scope video is not in colour ({ea})"
                assert hi - lo > 250, f"{preset}: the AI overlay box never appeared/disappeared ({ea})"
                qmp.tap("esc")
                con.expect(r" % ", 60)

            # 21. Operation controller (2026-11-07): the live screen shows ink
            # in both halves (readings left, equipment table right) and the
            # checklist form opens.
            con.send_line("monitor or_controller demo")
            con.expect(r"monitor: demo or_controller", 60)
            time.sleep(8)
            oc = os.path.join(shots_dir, "or-controller.ppm")
            qmp.screendump(oc)
            w, h, buf = _read_ppm(oc)
            def _lit(x0, x1):
                n = 0
                for y in range(80, h - FOOTER_H - 8, 3):
                    row = buf[(y * w + x0) * 3 : (y * w + x1) * 3]
                    n += sum(1 for i in range(0, len(row), 3) if row[i : i + 3] != b"\x00\x00\x00")
                return n
            left, right = _lit(0, w // 2), _lit(w // 2, w)
            print(f"medical: or_controller lit left {left} right {right}")
            assert left > 2000 and right > 2000, f"or_controller half is empty ({oc})"
            # Later in the loop: blood loss well up, tourniquet running (looked
            # at by eye; nothing asserts on it).
            time.sleep(40)
            qmp.screendump(os.path.join(shots_dir, "or-controller-late.ppm"))
            qmp.tap("esc")
            con.expect(r" % ", 60)
            con.send_line("monitor or_checklist")
            con.expect(r"monitor: or_checklist on the display", 60)
            time.sleep(3)
            oc2 = os.path.join(shots_dir, "or-checklist.ppm")
            qmp.screendump(oc2)
            w, h, buf = _read_ppm(oc2)
            lit = sum(1 for i in range(0, len(buf) - 2, 3 * 5) if buf[i : i + 3] != b"\x00\x00\x00")
            print(f"medical: or_checklist lit samples {lit}")
            assert lit > 3000, f"or_checklist did not draw ({oc2})"
            qmp.tap("esc")
            con.expect(r" % ", 60)

            # 18. Demos are visible in `help` (2026-11-07).
            out = con.run("help", timeout=60)
            assert "central_station demo" in out and "icu_bedside demo" in out, out
            assert "endoscopy_gi demo" in out and "uro_endoscopy demo" in out, out
            assert "or_controller demo" in out, out
            for p in ("gastroscopy", "colonoscopy", "urethrocystoscopy", "turbt", "turp"):
                assert "%s demo" % p in out, out
            con.run("vitals sim stop", timeout=60)
        finally:
            qmp.close()
    text = con.transcript()
    assert "Traceback" not in text, "a Python traceback was printed (log: %s)" % log
    print("medical-gui: PASS")
