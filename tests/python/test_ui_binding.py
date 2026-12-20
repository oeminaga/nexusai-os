"""
test_ui_binding.py - the `ui` NXUI binding (micropython_port/ui.py, 2026-11-03)

Runs under the unix MicroPython with a scripted fake `_gui` installed in
sys.modules before `import ui`: `ui_poll` pops events from a list, and every
call is recorded.  The engine behind `_gui.ui_*` is the kernel's (host-tested
in tests/nxui_tests.rs, end to end by `make test-nxui`); this file pins the
Python side: handler dispatch, quit, error surfacing, close-on-exception,
the python renderer and canvas rects.
"""
import sys


class FakeGui:
    def __init__(self, events=None, dirty=(), nodes=None, load_error=None):
        self.events = list(events or [])
        self.dirty = dirty
        self.nodes = nodes or {}
        self.load_error = load_error
        self.calls = []
        self.values = {}

    def ui_load(self, src, native=True):
        self.calls.append(('load', native))
        if self.load_error:
            raise ValueError(self.load_error)
        return 7

    def ui_poll(self, h):
        assert h == 7
        return self.events.pop(0) if self.events else ('quit', '', '')

    def ui_get(self, h, wid):
        return self.values.get(wid)

    def ui_set(self, h, wid, value):
        self.calls.append(('set', wid, value))
        self.values[wid] = value

    def ui_close(self, h):
        self.calls.append(('close', h))

    def ui_dirty(self, h):
        d, self.dirty = self.dirty, ()
        return d

    def ui_node(self, h, idx):
        return self.nodes.get(idx)

    def advance_frame(self):
        self.calls.append(('frame',))

    def begin_frame(self):
        pass

    def end_frame(self):
        pass

    def get_theme_color(self, field):
        return 0xFF000000 | field

    def __getattr__(self, name):
        # Every other _gui painter: record the call.
        def painter(*args):
            self.calls.append((name,) + args)
            return 0
        return painter


def fresh(**kw):
    fake = FakeGui(**kw)
    sys.modules['_gui'] = fake
    if 'ui' in sys.modules:
        del sys.modules['ui']
    import ui
    return ui, fake


# ── handler dispatch and quit ───────────────────────────────────────────────
ui, fake = fresh(events=[None, ('click', 'go', 'go'), ('submit', 'q', 'search'), ('quit', '', '')])
app = ui.load('window\n  button "Go"\n')
seen = []

@app.on('go')
def _go(ev):
    seen.append(('go', ev.kind, ev.id, ev.app is app))

@app.on('search')
def _search(ev):
    seen.append(('search', ev.kind, ev.id))

app.run()
assert seen == [('go', 'click', 'go', True), ('search', 'submit', 'q')], seen
assert ('frame',) in fake.calls, 'idle poll must advance the frame'
assert fake.calls[-1] == ('close', 7), fake.calls
assert fake.calls[0] == ('load', True)

# ── unknown handler ignored (builtin-only documents need no Python) ────────
ui, fake = fresh(events=[('click', 'x', 'nobody'), ('quit', '', '')])
ui.load('window').run()

# ── save failure surfaces ───────────────────────────────────────────────────
ui, fake = fresh(events=[('error', '/var/x.txt', 'save-failed')])
try:
    ui.load('window').run()
    assert False, 'expected OSError'
except OSError as e:
    assert '/var/x.txt' in str(e) and 'save-failed' in str(e), str(e)
assert fake.calls[-1] == ('close', 7)

ui, fake = fresh(events=[('error', '/var/x.txt', 'append-failed'), ('quit', '', '')])
app = ui.load('window')
errors = []
app.on('error')(lambda ev: errors.append((ev.id, ev.kind)))
app.run()
assert errors == [('/var/x.txt', 'append-failed')], errors

# ── close on exception ──────────────────────────────────────────────────────
ui, fake = fresh(events=[('click', 'b', 'boom')])
app = ui.load('window')

@app.on('boom')
def _boom(ev):
    raise RuntimeError('handler failed')

try:
    app.run()
    assert False
except RuntimeError:
    pass
assert ('close', 7) in fake.calls

# ── get / set ───────────────────────────────────────────────────────────────
ui, fake = fresh()
app = ui.load('window')
app.set('status', 42)
assert ('set', 'status', '42') in fake.calls
assert app.get('status') == '42'

# ── python renderer draws dirty nodes ───────────────────────────────────────
node1 = ('button', 'go', 'Go', 16, 120, 620, 40, 'Go', True, False)
ui, fake = fresh(events=[None, ('quit', '', '')], dirty=(1,), nodes={1: node1})
drawn = []

class Mine(ui.App):
    def draw_widget(self, node):
        drawn.append(node)

app = Mine('window\n  button "Go"\n', renderer='python')
assert fake.calls[0] == ('load', False)
app.run()
assert drawn == [node1], drawn

# Default python painter handles every kind without raising.
kinds = ['window', 'label', 'heading', 'input', 'textarea', 'button', 'toggle', 'check',
         'select', 'list', 'progress', 'gauge', 'metric', 'table', 'clock', 'timer',
         'panel', 'row', 'col', 'grid', 'scroll', 'spacer', 'canvas']
ui, fake = fresh()
app = ui.load('window', renderer='python')
for k in kinds:
    app.draw_widget((k, 'w', 'Text', 0, 0, 100, 40, '7', True, True))

# ── canvas draw event and rect lookup ───────────────────────────────────────
ui, fake = fresh(events=[('draw', 'plot', 'paint'), ('quit', '', '')],
                 nodes={0: ('window', '', '', 0, 0, 1280, 720, '', False, False),
                        1: ('canvas', 'plot', '', 16, 56, 1248, 120, '', False, False)})
app = ui.load('window\n  canvas #plot h=120 on=paint\n')
rects = []
app.on('paint')(lambda ev: rects.append(ev.app.rect(ev.id)))
app.run()
assert rects == [(16, 56, 1248, 120)], rects
assert app.rect('nope') is None

# ── load errors are ValueError with the parser's message ───────────────────
ui, fake = fresh(load_error='line 2: unknown-type: buton')
try:
    ui.load('window\n  buton\n')
    assert False
except ValueError as e:
    assert 'unknown-type' in str(e), str(e)

try:
    ui.load('window', renderer='html')
    assert False
except ValueError:
    pass

# ── python renderer: pending redraw runs BEFORE handlers (phase-2 review:
#    a full redraw after a canvas 'draw' handler wiped the canvas) ─────────
order = []
ui, fake = fresh(events=[('draw', 'plot', 'paint'), ('quit', '', '')], dirty=(0,),
                 nodes={0: ('window', '', '', 0, 0, 1280, 720, '', False, False),
                        1: ('canvas', 'plot', '', 16, 56, 1248, 120, '', False, False)})

class Rec(ui.App):
    def draw_widget(self, node):
        order.append('draw:' + node[0])

app = Rec('window\n  canvas #plot h=120 on=paint\n', renderer='python')
app.on('paint')(lambda ev: order.append('paint'))
app.run()
assert order == ['draw:window', 'draw:canvas', 'paint'], order

# ── python renderer: a list shows the newest rows that fit its rect ────────
ui, fake = fresh()
app = ui.load('window', renderer='python')
fake.calls = []
app.draw_widget(('list', 'log', '', 0, 0, 400, 80, 'a\nb\nc\nd', False, False))
shown = [c[3] for c in fake.calls if c[0] == 'draw_text']
assert shown == ['c', 'd'], shown

# ── python renderer: medical fallback (2026-11-04) - the kernel's display
#    text in a box (value, then the tag / limit note: final review E2),
#    waves native only, the engine's synthetic footer node drawn ──────────
ui, fake = fresh()
app = ui.load('window', renderer='python')
fake.calls = []
app.draw_widget(('vital', 'spo2', '', 0, 0, 200, 120, '---\nNO SIGNAL', False, False))
app.draw_widget(('vital', 'hr', '', 0, 0, 200, 120, '130\nHR 130 > 120', False, False))
app.draw_widget(('vital', 'rr', '', 0, 0, 200, 120, '12', False, False))
app.draw_widget(('wave', 'ecg_ii', '', 0, 0, 400, 96, '0.1', False, False))
app.draw_widget(('footer', '', '', 0, 692, 1280, 28,
                 'NOT FOR PRIMARY MONITORING \u00b7 SECONDARY DISPLAY', False, True))
shown = [c[3] for c in fake.calls if c[0] == 'draw_text']
assert '---' in shown and 'NO SIGNAL' in shown, shown
assert '130' in shown and 'HR 130 > 120' in shown, shown
assert '12' in shown, shown
assert 'wave (native only)' in shown, shown
assert any(t.startswith('NOT FOR PRIMARY MONITORING') for t in shown), shown

# ── camera overlay (2026-12-18): shapes become the kernel's text form, in
#    thousandths of the picture; an empty call removes the drawing ──────────
ui, fake = fresh()
app = ui.load('window\n  camera #cam src=hdmi\n')
fake.calls = []
app.overlay('cam', [
    ('rect', 100, 200.9, 300, 400, '#f80', 3),
    ('fill', 0, 900, 1000, 100),
    ('line', 0, 0, 1000, 1000, '#00ff00'),
    ('text', 10, 20, 'Polyp; 0.92\nleft'),
    ('text', 10, 60, 12, '#0cf', 3),
])
assert fake.calls == [('set', 'cam', 'overlay:rect 100 200 300 400 #f80 3\n'
                       'fill 0 900 1000 100\n'
                       'line 0 0 1000 1000 #00ff00\n'
                       'text 10 20 #ffffff 2 Polyp, 0.92 left\n'
                       'text 10 60 #0cf 3 12')], fake.calls
fake.calls = []
app.overlay('cam')
assert fake.calls == [('set', 'cam', 'overlay:')], fake.calls

print("PASS: test_ui_binding")
