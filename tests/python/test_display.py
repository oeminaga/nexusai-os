"""
test_display.py — the display module and the camera display settings from
device Python (2026-12-17), against stand-in natives.

Runs on the Unix MicroPython binary (make test-python) and on CPython.  The
stand-ins record what the shims pass to the natives; the kernel side is
covered by the board run.
"""

import sys


class FakeDisplay:
    def __init__(self):
        self.gen = 3
        self.set_calls = []
        self.refuse = None

    def info(self):
        return (3840, 2160, 60, self.gen)

    def modes(self):
        return (
            (2, 600000, 1),
            [
                (3840, 2160, 60, 594000, 97, 0, 0b0111),
                (1920, 1080, 60, 148500, 16, 0, 0b1000),
                (4096, 2160, 60, 594000, 102, 2, 0),
            ],
        )

    def policy(self):
        return 'max'

    # second screen (2026-12-18)
    scr2_mode = 0
    scr2_present = True

    def screen2_info(self):
        if not self.scr2_present:
            raise OSError(19)
        return (self.scr2_mode, 1920, 1080)

    def screen2_set_mode(self, m):
        self.scr2_mode = m

    def _need_extend(self):
        if self.scr2_mode != 2:
            raise OSError(6)

    def screen2_fill(self, x, y, w, h, color):
        self._need_extend()
        self.scr2_calls.append(('fill', x, y, w, h, color))

    def screen2_blit(self, data, w, h, fmt, x, y, fit):
        self._need_extend()
        self.scr2_calls.append(('blit', len(data), w, h, fmt, x, y, fit))

    def screen2_text(self, text, x, y, color, scale):
        self._need_extend()
        self.scr2_calls.append(('text', text, x, y, color, scale))
        return x + 8 * scale * len(text)

    def screen2_flip(self):
        self._need_extend()
        self.scr2_calls.append(('flip',))

    def set_mode(self, p):
        if self.refuse is not None:
            raise self.refuse
        self.set_calls.append(p)
        self.gen += 1
        return True


class FakeCamera:
    def __init__(self):
        self.settings = [0, 1, 1]
        self.fit_frames = []
        self.plain_frames = []

    def setting(self, which, value):
        if which not in (0, 1, 2):
            raise ValueError('camera setting: unknown setting or value')
        if value >= 0:
            if value > (2 if which == 0 else 1):
                raise ValueError('camera setting: unknown setting or value')
            self.settings[which] = value
        return self.settings[which]

    def src_info(self):
        return (3840, 2160, 60)

    def stream(self, frames):
        return frames

    def display_frame(self, data, w, h):
        self.plain_frames.append((len(data), w, h))

    def display_frame_fit(self, data, w, h, fit):
        self.fit_frames.append((len(data), w, h, fit))


fake_disp = FakeDisplay()
fake_cam = FakeCamera()
sys.modules['_display'] = fake_disp
sys.modules['_camera'] = fake_cam

import display
import camera

# ── display ──────────────────────────────────────────────────────────────────
assert display.size() == (3840, 2160)
assert display.refresh() == 60
g = display.generation()
assert not display.changed(g)

lk = display.link()
assert lk == {'version': 'HDMI 2.0', 'max_pixclk_khz': 600000, 'scrambling': True}, lk

ms = display.modes()
assert len(ms) == 3
assert ms[0]['width'] == 3840 and ms[0]['hz'] == 60 and ms[0]['vic'] == 97
assert ms[0]['preferred'] and ms[0]['now'] and ms[0]['max']
assert not ms[0]['preferred_pick']
assert ms[1]['preferred_pick'] and not ms[1]['now']
assert ms[2]['usable'] == 'larger than 3840x2160'
assert ms[0]['usable'] == 'ok'

m = display.mode()
assert m == {'width': 3840, 'height': 2160, 'hz': 60, 'policy': 'max'}, m
assert display.policy() == 'max'

assert display.set_mode('1920x1080@60') is True
assert fake_disp.set_calls == ['1920x1080@60']
assert display.changed(g), "a mode change must show in changed()"

try:
    display.set_mode(1080)
    assert False, "a non-str policy must raise TypeError"
except TypeError:
    pass

fake_disp.refuse = OSError(1)
try:
    display.set_mode('max')
    assert False, "a refused set_mode must raise"
except OSError:
    pass
fake_disp.refuse = None

# ── second screen ────────────────────────────────────────────────────────────
fake_disp.scr2_calls = []
assert display.second() == 'off'
assert display.screens() == 1
try:
    display.screen(1)
    assert False, "screen(1) before extend must raise"
except OSError:
    pass
try:
    display.second('clone')
    assert False, "an unknown second-screen mode must raise ValueError"
except ValueError:
    pass
assert display.second('mirror') == 'mirror'
assert display.screens() == 1
assert display.second('extend') == 'extend'
assert display.screens() == 2
try:
    display.screen(0)
    assert False, "screen(0) is not the extended display"
except ValueError:
    pass
scr = display.screen(1)
assert scr.size() == (1920, 1080)
scr.clear(0x101018)
scr.fill(10, 20, 30, 40, 0xFF0000)
assert scr.text(40, 40, 'ab', scale=4) == 40 + 64
pic = b'\x00' * (4 * 2 * 3)
scr.blit(pic, 4, 2, x=5, y=6, fmt='bgr')
scr.show(pic, 4, 2)
scr.flip()
assert fake_disp.scr2_calls == [
    ('fill', 0, 0, 1920, 1080, 0x101018),
    ('fill', 10, 20, 30, 40, 0xFF0000),
    ('text', 'ab', 40, 40, 0xFFFFFF, 4),
    ('blit', 24, 4, 2, 1, 5, 6, False),
    ('blit', 24, 4, 2, 0, 0, 0, True),
    ('flip',),
], fake_disp.scr2_calls
try:
    scr.blit(pic, 4, 2, fmt='yuv')
    assert False, "an unknown picture format must raise ValueError"
except ValueError:
    pass
display.second('off')
try:
    scr.flip()
    assert False, "drawing after the screen was switched off must raise"
except OSError:
    pass
fake_disp.scr2_present = False
assert display.screens() == 1
try:
    display.second()
    assert False, "no second output must raise OSError"
except OSError:
    pass

# ── camera settings ──────────────────────────────────────────────────────────
assert camera.fit() == 'contain'
assert camera.fit('cover') == 'cover'
assert fake_cam.settings[0] == 1
assert camera.fit() == 'cover'
try:
    camera.fit('zoom')
    assert False, "an unknown fit must raise ValueError"
except ValueError:
    pass
assert fake_cam.settings[0] == 1, "a refused fit must change nothing"

assert camera.follow() is True
assert camera.follow(False) is False
assert fake_cam.settings[1] == 0
assert camera.direct() is True
assert camera.direct(0) is False
assert camera.direct(True) is True

assert camera.source() == (3840, 2160, 60)
assert camera.stream(5) == 5

# ── imshow placement ─────────────────────────────────────────────────────────
frame = b'\x00' * (4 * 2 * 3)
camera.imshow('v', frame, 4, 2)
assert fake_cam.plain_frames == [(24, 4, 2)], "fit=None keeps the 1:1 path"
camera.imshow('v', frame, 4, 2, fit='stretch')
assert fake_cam.fit_frames == [(24, 4, 2, 2)]
try:
    camera.imshow('v', frame, 4, 2, fit='fill')
    assert False, "an unknown imshow fit must raise ValueError"
except ValueError:
    pass

print("PASS: test_display")
