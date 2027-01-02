"""The Python GUI toolkit (`gui.py`) under real keys and a real pointer.

2027-01-01, after a review of the toolkit.  One case per defect; each case is
a small app on the device that prints its state (`GT s ...`) whenever it
changes, and this file presses keys and the mouse over QMP and reads the
state back.  Positions come from the app (`GT rect`), so a case holds at any
screen size.

  esc        ESC closes an open dropdown list and keeps the app; a toast
             over a dialog does not take the key
  menu       a menu and a context menu close by a press outside (which
             presses nothing under it) and by ESC; the bar holds its text
  list       a drag over a list scrolls it and chooses no row, a tap
             chooses one; the same in a dropdown's list of 12 items
  scrollbar  the bar of a list and of a table keeps the drag when the
             pointer leaves it
  tab        Tab reaches buttons in a row inside a window, and the strip of
             a tab view, where Right changes the tab
  msgbox     a long message is shown whole, on several lines
  touch      at 640x480 nothing a finger must hit is under 44 px; the close
             button takes a tap beside its drawn square
  editor     the text area takes typed keys, and gives the caret back
  clip       long text stays inside a label, a status pane, a title and a
             toast; eight tabs fit their strip and the last can be pressed
  input      Backspace removes one whole character of two bytes

GUI_TOOLKIT_ONLY=<case>[,<case>] runs a part; GUI_TOOLKIT_ALL=1 goes on after a
failed case.
"""
from __future__ import annotations

import os
import pathlib
import re
import tempfile
import time

from harness import QemuConsole, qemu_virt_argv
from qmp import Qmp

HEAD = r"""
import gui
W, H = gui.screen_size()
app = gui.App('T')
print('GT screen %d %d %d' % (W, H, gui._char_h()))
def R(n, w):
    print('GT rect %s %d %d %d %d' % (n, w.x, w.y, w.w, w.h))
"""

TAIL = r"""
_last = [None]
def _tick(t):
    s = state()
    if s != _last[0]:
        _last[0] = s
        print('GT s ' + s)
app.add_timer(gui.Timer(120, _tick, repeat=True))
app.add_timer(gui.Timer(240000, lambda t: app.stop(), repeat=False))
try:
    app.run()
finally:
    print('GT ' + 'end')
"""

CASES = {}

CASES["esc"] = r"""
dd = gui.Dropdown(40, 60, 240, items=['a', 'b', 'c'])
app.add(dd)
def both(b):
    gui.alert('hello')
    gui.Toast('note', 20000).show(app)
bt = gui.Button(40, H - 120, 200, 60, 'Both', both)
app.add(bt)
R('dd', dd)
R('bt', bt)
def state():
    return 'open=%d ov=%d' % (dd._open, len(app._overlays))
"""

CASES["menu"] = r"""
picks = []
hits = []
mb = gui.MenuBar(0, 0, W)
mb.add_menu('File', ['New', '-', 'Quit'], lambda m, i, l: picks.append(l))
app.add(mb)
under = gui.Button(40, H - 100, 200, 60, 'Under', lambda b: hits.append(1))
app.add(under)
cm = gui.ContextMenu(['One', 'Two'], lambda i, l: picks.append(l))
op = gui.Button(W - 240, H - 100, 200, 60, 'Ctx', lambda b: cm.open(W // 2, H // 3, app))
app.add(op)
R('mb', mb)
R('under', under)
R('op', op)
def state():
    p = mb._popup
    pop = '%d,%d,%d' % (p.x, p.y, p.ROW_H) if p else '-'
    return 'menu=%d ctx=%d hits=%d picks=%s pop=%s fit=%d' % (
        mb._open_menu, cm.visible and cm in app._overlays, len(hits),
        '+'.join(picks) or '-', pop, mb.h >= gui._char_h())
"""

CASES["list"] = r"""
sel = []
RH = gui.ListBox.ROW_H
lb = gui.ListBox(20, 20, W // 2 - 40, 5 * RH + 4, items=['i%d' % i for i in range(30)],
                 callback=lambda l: sel.append(l.selected))
app.add(lb)
dd = gui.Dropdown(W // 2 + 20, 20, W // 2 - 60, items=['d%d' % i for i in range(12)])
app.add(dd)
R('lb', lb)
R('dd', dd)
print('GT row %d' % RH)
def state():
    p = dd._popup
    return 'sel=%s scroll=%d ddopen=%d ddsel=%d pscroll=%d pop=%d,%d' % (
        '+'.join([str(v) for v in sel]) or '-', lb.scroll, dd._open, dd.selected,
        p.scroll, p.x, p.y)
"""

CASES["scrollbar"] = r"""
sel = []
RH = gui.ListBox.ROW_H
lb = gui.ListBox(20, 20, W // 2 - 80, 5 * RH + 4, items=['i%d' % i for i in range(60)],
                 callback=lambda l: sel.append(l.selected))
app.add(lb)
tb = gui.Table(W // 2, 20, W // 2 - 80, gui.Table.HEADER_H + 5 * gui.Table.ROW_H + 4,
               columns=['A', 'B'], rows=[[str(i), 'r'] for i in range(60)])
app.add(tb)
R('lsb', lb._scrollbar)
R('tsb', tb._scrollbar)
def state():
    return 'sel=%s scroll=%d tscroll=%d tsel=%d' % (
        '+'.join([str(v) for v in sel]) or '-', lb.scroll, tb.scroll, tb.selected)
"""

CASES["tab"] = r"""
win = gui.Window(10, 10, W - 20, H // 2 - 20, 'W')
row = gui.HBox(30, 10 + gui.Window.TITLE_H + 20)
b1 = gui.Button(0, 0, 120, 56, 'B1')
b2 = gui.Button(0, 0, 120, 56, 'B2')
b1.name = 'B1'
b2.name = 'B2'
row.add(b1)
row.add(b2)
win.add(row)
app.add(win)
tv = gui.TabView(10, H // 2, W - 20, H // 2 - 10)
tv.name = 'TV'
t1 = gui.Button(30, H // 2 + 90, 120, 56, 'T1')
t2 = gui.Button(30, H // 2 + 90, 120, 56, 'T2')
t1.name = 'T1'
t2.name = 'T2'
tv.add_tab('One', [t1])
tv.add_tab('Two', [t2])
app.add(tv)
def state():
    f = app._focus
    return 'focus=%s tab=%d' % ((f.name or '?') if f else '-', tv.active)
"""

CASES["msgbox"] = r"""
MSG = ('Storage OFF: recordings and saves are refused until the volume '
       'is repaired by an administrator')
box = gui.MessageBox('Note', MSG, app=app)
box.show()
def state():
    L = box.lines()
    fits = 1
    for t in L:
        if gui._text_width(t, gui.text_scale()) > box._message_label.w:
            fits = 0
    ok = box._ok_button
    last = box._line_labels[-1] if box._line_labels else box._message_label
    inside = (box.x >= 0 and box.y >= 0 and box.x + box.w <= W and box.y + box.h <= H
              and last.y + last.h <= ok.y)
    return 'lines=%d whole=%d fits=%d inside=%d ov=%d' % (
        len(L), ' '.join(L) == MSG, fits, inside, len(app._overlays))
"""

CASES["touch"] = r"""
closed = []
sel = []
win = gui.Window(10, 10, W - 20, H - 20, 'Win', on_close=lambda w: closed.append(1))
app.add(win)
cx, cy = win.client_origin()
lb = gui.ListBox(cx + 10, cy + 10, 300, 4 * gui.ListBox.ROW_H + 4,
                 items=['i%d' % i for i in range(4)], callback=lambda l: sel.append(l.selected))
win.add(lb)
bx, by, bs, _ = win._close_btn_rect()
print('GT rect close %d %d %d %d' % (bx, by, bs, bs))
R('lb', lb)
def state():
    return 'touch=%d row=%d trow=%d bar=%d title=%d menu=%d ctx=%d ch=%d closed=%d sel=%s' % (
        gui.TOUCH_MODE, gui.ListBox.ROW_H, gui.Table.ROW_H, gui.ScrollBar.BTN,
        gui.Window.TITLE_H, gui.MenuBar.HEIGHT, gui.ContextMenu.ROW_PX, gui._char_h(),
        len(closed), '+'.join([str(v) for v in sel]) or '-')
"""

CASES["editor"] = r"""
ch = []
ed = gui.MultiLineText(20, 20, W - 40, H // 2, on_change=lambda e: ch.append(1))
app.add(ed)
bt = gui.Button(20, H // 2 + 60, 200, 60, 'Other')
app.add(bt)
R('ed', ed)
R('bt', bt)
def state():
    return 'text=%s caret=%d ch=%d' % (ed.text.replace('\n', '/') or '-', ed._focused, len(ch))
"""

CASES["clip"] = r"""
LONG = 'M' * 90
lab = gui.Label(20, 40, LONG, w=120)
app.add(lab)
sb = gui.StatusBar(0, H - gui.StatusBar.HEIGHT, W)
sb.add_pane(LONG, 120)
sb.add_pane('', 200)
app.add(sb)
win = gui.Window(20, 100, 260, 120, LONG)
app.add(win)
tv = gui.TabView(20, 240, W - 40, H - 240 - gui.StatusBar.HEIGHT - 20)
for i in range(8):
    tv.add_tab('Tab number %d' % i, [])
app.add(tv)
toast = gui.Toast(LONG * 3, 200000)
toast.show(app)
R('lab', lab)
R('sb', sb)
R('win', win)
R('tv', tv)
bx, by, bs, _ = win._close_btn_rect()
print('GT rect close %d %d %d %d' % (bx, by, bs, bs))
x7, y7, w7, h7 = tv._tab_rect(7)
print('GT rect tab7 %d %d %d %d' % (x7, y7, w7, h7))
def state():
    return 'toast=%d tabs=%d active=%d' % (
        toast.x >= 0 and toast.x + toast.w <= W, x7 + w7 <= tv.x + tv.w, tv.active)
"""

CASES["input"] = r"""
import binascii
f = gui.InputField(20, 20, 300, text=bytes((0x61, 0xC3, 0xA9)).decode())
app.add(f)
app.set_focus(f, show=True)
def state():
    return 'hex=%s cur=%d' % (binascii.hexlify(f.text.encode()).decode() or '-', f.cursor)
"""


class Shot:
    def __init__(self, qmp, path):
        time.sleep(0.6)
        qmp.screendump(path)
        head, size, _, self.px = pathlib.Path(path).read_bytes().split(b"\n", 3)
        assert head == b"P6"
        self.w, self.h = map(int, size.split())

    def colours(self, x0, y0, x1, y1):
        out = set()
        for y in range(max(0, y0), min(self.h, y1)):
            row = y * self.w * 3
            for x in range(max(0, x0), min(self.w, x1)):
                out.add(self.px[row + x * 3: row + x * 3 + 3])
        return out


class Drive:
    def __init__(self, con, qmp):
        self.con, self.qmp = con, qmp
        self.rects = {}

    def upload(self, path, body):
        self.con.run("python -c f=open(%r,'w'); f.close()" % path, timeout=60)
        for i in range(0, len(body), 150):
            self.con.run("python -c f=open(%r,'a'); f.write(%r); f.close()" % (path, body[i:i + 150]),
                         timeout=60)

    def start(self, case, first):
        self.con.send_line(f"python run /var/gt_{case}.py")
        self.con.expect(r"GT screen (\d+) (\d+) (\d+)", 120)
        m = re.findall(r"GT screen (\d+) (\d+) (\d+)", self.con.transcript())[-1]
        self.W, self.H, self.ch = map(int, m)
        self.mark = self.con.transcript().rfind("GT screen")
        self.state(first)
        for name, x, y, w, h in re.findall(r"GT rect (\w+) (-?\d+) (-?\d+) (\d+) (\d+)",
                                           self.con.transcript()[self.mark:]):
            self.rects[name] = (int(x), int(y), int(w), int(h))

    def state(self, pattern, timeout=40):
        self.con.expect(r"GT s " + pattern, timeout)
        return re.findall(r"GT s (.*)", self.con.transcript())[-1].strip()

    def settle(self, secs=1.5):
        """Let a movement end (a flick goes on by itself for a moment)."""
        time.sleep(secs)

    def field(self, name):
        line = re.findall(r"GT s (.*)", self.con.transcript())[-1]
        return re.search(r"\b%s=(\S+)" % name, line).group(1)

    def still_running(self, secs=2.0):
        time.sleep(secs)
        assert "GT end" not in self.con.transcript()[self.mark:], "the app ended"

    def end(self):
        self.qmp.tap("esc")
        self.con.expect(r"GT end", 40)
        self.con.expect(r" % ", 40)

    def button(self, down):
        self.qmp.command("input-send-event", events=[
            {"type": "btn", "data": {"down": down, "button": "left"}}])
        time.sleep(0.2)

    def centre(self, name, dx=0, dy=0):
        x, y, w, h = self.rects[name]
        return x + w // 2 + dx, y + h // 2 + dy

    def click_at(self, x, y):
        self.qmp.mouse_to(x, y)
        self.qmp.click()
        time.sleep(0.7)   # never a double tap of the tap before

    def drag(self, x, y, dx, dy, steps=5):
        self.qmp.mouse_to(x, y)
        self.button(True)
        for _ in range(steps):
            self.qmp.mouse_move(dx // steps, dy // steps)
        self.button(False)
        time.sleep(0.7)


def case_esc(d):
    d.start("esc", r"open=0 ov=0")
    d.click_at(*d.centre("dd"))
    d.state(r"open=1 ov=1")
    d.qmp.tap("esc")
    d.state(r"open=0 ov=0")
    d.still_running()
    d.click_at(*d.centre("bt"))
    d.state(r"open=0 ov=2")
    d.qmp.tap("esc")                 # the dialog under the toast closes
    d.state(r"open=0 ov=1")
    d.still_running()
    d.end()                          # only the toast is left: ESC ends the app


def case_menu(d):
    d.start("menu", r"menu=-1 ctx=0 hits=0 picks=- pop=- fit=1")
    mx, my, mw, mh = d.rects["mb"]
    assert mh >= d.ch, f"the menu bar ({mh} px) is lower than its text ({d.ch} px)"
    file_at = (mx + 24, my + mh // 2)
    d.click_at(*file_at)
    d.state(r"menu=0 ")
    d.click_at(*d.centre("under"))   # outside: closes, presses nothing
    d.state(r"menu=-1 ctx=0 hits=0 ")
    d.click_at(*d.centre("under"))
    d.state(r"menu=-1 ctx=0 hits=1 ")
    d.click_at(*file_at)
    d.state(r"menu=0 ")
    d.qmp.tap("esc")
    d.state(r"menu=-1 ")
    d.still_running()
    d.click_at(*file_at)
    d.state(r"menu=0 ")
    px, py, row = map(int, d.field("pop").split(","))
    d.click_at(px + 30, py + row + row // 2)   # the separator row: no pick
    d.state(r"menu=-1 ctx=0 hits=1 picks=- ")
    d.click_at(*file_at)
    d.state(r"menu=0 ")
    d.click_at(px + 30, py + row // 2)
    d.state(r"menu=-1 ctx=0 hits=1 picks=New ")
    d.click_at(*d.centre("op"))
    d.state(r"menu=-1 ctx=1 hits=1 ")
    d.click_at(*d.centre("under"))
    d.state(r"menu=-1 ctx=0 hits=1 ")
    d.click_at(*d.centre("op"))
    d.state(r"menu=-1 ctx=1 ")
    d.qmp.tap("esc")
    d.state(r"menu=-1 ctx=0 ")
    d.still_running()
    d.end()


def case_list(d):
    d.start("list", r"sel=- scroll=0 ddopen=0 ddsel=0 pscroll=0 ")
    row = int(re.findall(r"GT row (\d+)", d.con.transcript())[-1])
    lx, ly, lw, lh = d.rects["lb"]
    d.drag(lx + 40, ly + 3 * row + row // 2, 0, -2 * row - row // 2)
    d.state(r"sel=- scroll=[1-9]\d* ")
    d.settle()
    assert d.field("sel") == "-", "the drag chose a row"
    scroll = int(d.field("scroll"))
    d.click_at(lx + 40, ly + row + row // 2)
    d.state(r"sel=%d scroll=%d " % (scroll + 1, scroll))
    d.click_at(*d.centre("dd"))
    d.state(r".* ddopen=1 ")
    px, py = map(int, d.field("pop").split(","))
    d.drag(px + 40, py + 3 * row + row // 2, 0, -2 * row - row // 2)
    d.state(r".* ddopen=1 ddsel=0 pscroll=[1-9]\d* ")
    d.settle()
    pscroll = int(d.field("pscroll"))
    d.click_at(px + 40, py + row + row // 2)
    d.state(r".* ddopen=0 ddsel=%d " % (pscroll + 1))
    d.end()


def case_scrollbar(d):
    d.start("scrollbar", r"sel=- scroll=0 tscroll=0 tsel=-1")
    for bar, key in (("lsb", "scroll"), ("tsb", "tscroll")):
        x, y, w, h = d.rects[bar]
        d.qmp.mouse_to(x + w // 2, y + 6)      # on the thumb, which is at the top
        d.button(True)
        d.qmp.mouse_move(50, 30)               # down and well off the bar
        d.state(r".*\b%s=[1-9]\d*\b" % key)
        a = int(d.field(key))
        d.qmp.mouse_move(10, 30)
        time.sleep(0.5)
        d.qmp.mouse_move(0, 1)
        time.sleep(0.5)
        b = int(d.field(key))
        assert b > a, f"{bar}: the drag beside the bar stopped ({a} -> {b})"
        d.button(False)
        time.sleep(0.7)
    d.state(r"sel=- .* tsel=-1")
    d.end()


def case_tab(d):
    d.start("tab", r"focus=- tab=0")
    for want in ("B1", "B2", "TV"):
        d.qmp.tap("tab")
        d.state(r"focus=%s tab=0" % want)
    d.qmp.tap("right")
    d.state(r"focus=TV tab=1")
    d.qmp.tap("tab")
    d.state(r"focus=T2 tab=1")
    d.qmp.tap("tab")
    d.state(r"focus=B1 tab=1")
    d.end()


def case_msgbox(d):
    d.start("msgbox", r"lines=\d+ whole=\d fits=\d inside=\d ov=1")
    assert int(d.field("lines")) >= 2, "the message is on one line"
    for name, what in (("whole", "a part of the message is missing"),
                       ("fits", "a line is wider than the box"),
                       ("inside", "the box leaves the screen or the text reaches the button")):
        assert d.field(name) == "1", what
    d.qmp.tap("esc")
    d.state(r".* ov=0")
    d.still_running()
    d.end()


def case_touch(d):
    d.start("touch", r"touch=1 .* closed=0 sel=-")
    assert (d.W, d.H) == (640, 480), f"screen is {d.W}x{d.H}"
    for name, least in (("row", 44), ("trow", 44), ("title", 44), ("menu", 44), ("ctx", 44), ("bar", 32)):
        got = int(d.field(name))
        assert got >= least, f"{name} is {got} px, under {least}"
    assert int(d.field("menu")) >= d.ch
    lx, ly, lw, lh = d.rects["lb"]
    row = int(d.field("row"))
    d.click_at(lx + 40, ly + 2 * row + row // 2)
    d.state(r".* closed=0 sel=2")
    bx, by, bs, _ = d.rects["close"]
    d.click_at(bx - 6, by + bs + 4)            # beside the drawn square
    d.state(r".* closed=1 sel=2")
    d.end()


def case_editor(d):
    d.start("editor", r"text=- caret=0 ch=0")
    d.click_at(*d.centre("ed"))
    d.state(r"text=- caret=1 ch=0")
    d.qmp.type_text("ab")
    d.state(r"text=ab caret=1 ch=2")
    d.qmp.tap("ret")
    d.qmp.type_text("c")
    d.state(r"text=ab/c caret=1 ch=4")
    d.click_at(*d.centre("bt"))
    d.state(r"text=ab/c caret=0 ch=4")
    d.qmp.type_text("z")                       # not into the editor any more
    d.still_running(1.0)
    assert d.field("text") == "ab/c", "a key reached the text area without the focus"
    d.end()


def case_clip(d):
    d.start("clip", r"toast=1 tabs=1 active=0")
    d.qmp.mouse_to(d.W - 2, d.H // 2)
    shot = Shot(d.qmp, os.path.join(tempfile.mkdtemp(prefix="gtk"), "clip.ppm"))
    lx, ly, lw, lh = d.rects["lab"]
    assert len(shot.colours(lx + lw + 4, ly, lx + lw + 300, ly + lh)) == 1, "the label's text left its width"
    sx, sy, sw, sh = d.rects["sb"]
    assert len(shot.colours(sx + 130, sy + 4, sx + 300, sy + sh - 4)) == 1, "the pane's text ran into the next pane"
    bx, by, bs, _ = d.rects["close"]
    wx, wy, ww, wh = d.rects["win"]
    assert len(shot.colours(wx + ww + 2, by, wx + ww + 200, by + bs)) == 1, "the title ran out of the window"
    tx, ty, tw, th = d.rects["tab7"]
    d.click_at(tx + tw // 2, ty + th // 2)
    d.state(r"toast=1 tabs=1 active=7")
    d.end()


def case_input(d):
    d.start("input", r"hex=61c3a9 cur=3")
    d.qmp.tap("backspace")
    d.state(r"hex=61 cur=1")
    d.qmp.type_text("b")
    d.state(r"hex=6162 cur=2")
    d.end()


RUN = {"esc": case_esc, "menu": case_menu, "list": case_list, "scrollbar": case_scrollbar,
       "tab": case_tab, "msgbox": case_msgbox, "touch": case_touch, "editor": case_editor,
       "clip": case_clip, "input": case_input}


def run(kernel, log, cpu_args):
    only = [c for c in os.environ.get("GUI_TOOLKIT_ONLY", "").split(",") if c]
    for c in only:
        assert c in RUN, f"unknown case {c}"
    sock = os.path.join(tempfile.mkdtemp(prefix="gtk"), "qmp.sock")
    extra = ["-device", "virtio-gpu-pci", "-device", "virtio-keyboard-pci", "-device", "virtio-mouse-pci",
             "-qmp", f"unix:{sock},server=on,wait=off"]
    with QemuConsole(qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=extra), log) as con:
        con.boot(timeout=300)
        qmp = Qmp(sock)
        try:
            d = Drive(con, qmp)
            names = [c for c in RUN if not only or c in only]
            failed = []
            for c in names:
                d.upload(f"/var/gt_{c}.py", HEAD + CASES[c] + TAIL)
            for c in names:
                d.rects = {}
                if c == "touch":
                    con.run("vga mode 640x480", timeout=120)
                try:
                    RUN[c](d)
                    print(f"gui-toolkit: {c}: ok")
                except Exception as e:
                    # GUI_TOOLKIT_ALL=1: go on, to see every case that fails
                    # (used once against the toolkit before its fixes).
                    if not os.environ.get("GUI_TOOLKIT_ALL"):
                        raise
                    failed.append(c)
                    print(f"gui-toolkit: {c}: FAILED: {str(e)[:160]}")
                    qmp.command("input-send-event", events=[
                        {"type": "btn", "data": {"down": False, "button": "left"}}])
                    for _ in range(6):
                        if "GT end" in con.transcript()[d.mark:]:
                            break
                        qmp.tap("esc")
                        time.sleep(1.5)
                    con.send_line("")
                    con.expect(r" % ", 60)
                if c == "touch":
                    con.run("vga mode 1280x720", timeout=120)
        finally:
            qmp.close()
    assert not failed, "failed: " + " ".join(failed)
    print("gui-toolkit: PASS")
