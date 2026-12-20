"""ui — build GUIs from NXUI documents and wire them to Python.

NXUI is the NexusAI GUI language (reference: docs/gui/nxui.md).  The
kernel parses, validates and lays out the document, then runs it: focus,
typing, clicks, toggles, timers and the builtin actions (`on=quit`,
`on=clear`, `on=save:/var/x.txt`, `on=append:/var/x.txt`) all happen
natively.  Python only receives the events of widgets whose handler is a
Python name.

    import ui

    app = ui.load('''
    window "Vitals" accent=green
      input "Pulse" kind=number
      input #temp "Temperature"
      row
        button "Save" on=append:/var/vitals.txt
        button "Check"
      label #status
    ''')

    @app.on('check')
    def check(ev):
        pulse = app.get('pulse') or '0'
        app.set('status', 'High pulse!' if int(pulse) > 120 else 'OK')

    app.run()          # ESC, or a button with on=quit, ends it

Renderers: `renderer='native'` (default) draws in the kernel.
`renderer='python'` draws the same widgets from Python with `_gui`
primitives; subclass `App` and override `draw_widget(node)` to restyle any
widget.  Behaviour is identical either way, because there is a single state
machine.

Events: `click` (button), `change` (toggle, check, select), `submit` (ENTER
in an input that has `on=`), `done` (a timer reached zero), `draw` (a
`canvas` must be painted inside `app.rect(id)`).  When a `save:` or
`append:` write fails, the `error` handler is called if registered;
otherwise `run()` raises OSError.

Why the loop lives in the kernel: the `gui.App` widget framework allocates
on every frame and carried the recurring EC=0x25 GC corruption; here an
idle frame allocates nothing.
"""
import _gui

# Theme fields of _gui.get_theme_color (same as the kernel painters).
# wm::theme_field ids (pinned by tests/python/test_ui_theme_fields.py).
_TH_BG = 4        # CLIENT_BG
_TH_ACCENT = 11   # ACCENT
_TH_BORDER = 13   # BORDER
_TH_INPUT = 27    # CAPTION_BG
_TH_HINT = 17     # TEXT_SECONDARY
_TH_TEXT = 16     # TEXT

_ACCENTS = {
    'blue': 0xFF4CA0FF,
    'green': 0xFF4CAF50,
    'red': 0xFFEF5350,
    'amber': 0xFFFFB300,
    'gray': 0xFF9E9E9E,
}


class Event:
    """One handler call: `kind` (click/change/submit/done/draw, or the
    failure name for `error`), `id` (widget id, or the path for `error`)."""

    def __init__(self, app, kind, id):
        self.app = app
        self.kind = kind
        self.id = id


def _milli(v):
    v = int(v)
    return 0 if v < 0 else 1000 if v > 1000 else v


def overlay_text(shapes):
    """The text form of a list of overlay shape tuples (see App.overlay);
    `gui.LiveView.overlay` takes the same tuples.  Positions and sizes are
    held to 0..1000 and a text to 64 bytes here, so a box that reaches past
    the picture's edge is drawn cut off and not refused (`bad-value`)."""
    lines = []
    for s in shapes:
        if s[0] == 'text':
            color = s[4] if len(s) > 4 else '#ffffff'
            size = s[5] if len(s) > 5 else 2
            words = str(s[3]).replace('\n', ' ').replace(';', ',')
            while len(bytes(words, 'utf-8')) > 64:
                words = words[:-1]
            lines.append('text %d %d %s %d %s'
                         % (_milli(s[1]), _milli(s[2]), color, int(size),
                            words))
        else:
            parts = [s[0]] + [str(_milli(v)) for v in s[1:5]]
            parts += [str(v) for v in s[5:]]
            lines.append(' '.join(parts))
    return '\n'.join(lines)


class App:
    """A running NXUI window.  Prefer `ui.load(src)` to constructing it."""

    def __init__(self, src, renderer='native'):
        if renderer not in ('native', 'python'):
            raise ValueError('renderer must be native or python')
        self._python = renderer == 'python'
        self._h = _gui.ui_load(src, not self._python)
        self._handlers = {}
        self._ids = None
        self._idle = None

    def on(self, name):
        """Decorator: call `fn(event)` for events whose handler is `name`."""
        def register(fn):
            self._handlers[name] = fn
            return fn
        return register

    def get(self, id):
        """Current value of widget `id` as a string, or None."""
        return _gui.ui_get(self._h, id)

    def set(self, id, value):
        """Set widget `id`; raises ValueError(no-such-id|read-only|bad-value)."""
        _gui.ui_set(self._h, id, str(value))

    def frame(self, id, data, width, height, channels=3):
        """Show a picture in `camera` widget `id` (2026-11-30).

        `data` is packed RGB888 (`channels=3`, what `camera.VideoCapture.read()`
        returns) or gray bytes (`channels=1`), exactly `width * height *
        channels` long, at most 1280x800 pixels.  The kernel copies it; the
        widget keeps only the latest frame.  Raises ValueError(no-such-id |
        read-only [not a camera widget] | bad-value)."""
        _gui.ui_set_frame(self._h, id, data, width, height, channels)

    def overlay(self, id, shapes=()):
        """Draw over the picture of `camera` widget `id` (2026-12-18).

        The kernel paints the shapes into every frame before it reaches the
        screen, so they stay on a live picture (`camera src=hdmi`) without
        flicker until the next call replaces them; `overlay(id)` removes
        them.  Positions and sizes are whole numbers in THOUSANDTHS of the
        camera picture (0 = left / top, 1000 = right / bottom), whatever the
        widget's size.  Each shape is a tuple:

            ('rect', x, y, w, h[, color[, thickness]])   outline
            ('fill', x, y, w, h[, color[, percent]])     tinted area
            ('line', x1, y1, x2, y2[, color[, thickness]])
            ('text', x, y, words[, color[, size]])       size 1..4

        `color` is '#rgb' or '#rrggbb'.  At most 64 shapes, 64 bytes a text.
        Raises ValueError(no-such-id | read-only | bad-value)."""
        _gui.ui_set(self._h, id, 'overlay:' + overlay_text(shapes))

    def idle(self, fn):
        """Call `fn()` whenever the window has no event to report (2026-11-30,
        the scanner template reads one camera frame per call).  `fn` must
        return quickly; it runs between frames of the UI loop."""
        self._idle = fn

    def focus(self, id):
        """Put the keyboard focus on widget `id` (an input, button, ...);
        raises ValueError(no-such-id|read-only)."""
        _gui.ui_focus(self._h, id)

    def rect(self, id):
        """(x, y, w, h) of widget `id`, or None."""
        if self._ids is None:
            self._ids = {}
            i = 0
            while True:
                node = _gui.ui_node(self._h, i)
                if node is None:
                    break
                if node[1]:
                    self._ids[node[1]] = (node[3], node[4], node[5], node[6])
                i += 1
        return self._ids.get(id)

    def mesh(self, id, verts, faces):
        """Show your own mesh in `view3d` widget `id`.

        `verts` is a list of (x, y, z) numbers in any unit (the kernel
        centres and scales the mesh to fit); `faces` is a list of vertex
        index tuples, 0-based, three or more per face.  Limits: 2048
        vertices, 4096 triangles.  Raises ValueError(bad-value) for a mesh
        the kernel refuses.
        """
        parts = ['obj:']
        for v in verts:
            parts.append('v %s %s %s\n' % (v[0], v[1], v[2]))
        for f in faces:
            parts.append('f ' + ' '.join([str(int(i) + 1) for i in f]) + '\n')
        _gui.ui_set(self._h, id, ''.join(parts))

    def close(self):
        if self._h is not None:
            _gui.ui_close(self._h)
            self._h = None

    def run(self):
        """Run until quit (ESC or an on=quit widget).  Always closes."""
        poll = _gui.ui_poll
        advance = _gui.advance_frame
        handlers = self._handlers
        h = self._h
        try:
            while True:
                ev = poll(h)
                if ev is None:
                    if self._python:
                        self._draw_dirty()
                    advance()
                    if self._idle is not None:
                        self._idle()
                    continue
                if self._python:
                    # Paint what the step changed BEFORE running handlers: a
                    # canvas 'draw' handler paints over the window, and a
                    # full redraw afterwards would wipe it.
                    self._draw_dirty()
                kind, wid, name = ev
                if kind == 'quit':
                    # A 'quit' handler that returns False keeps the window
                    # open (unsaved edits); anything else closes it.
                    fn = handlers.get('quit')
                    if fn is not None and fn(Event(self, kind, wid)) is False:
                        continue
                    break
                if kind == 'error':
                    fn = handlers.get('error')
                    if fn is None:
                        raise OSError(wid + ': ' + name)
                    fn(Event(self, name, wid))
                    continue
                fn = handlers.get(name)
                if fn is not None:
                    fn(Event(self, kind, wid))
        finally:
            self.close()

    def run_async(self):
        """The window as an asyncio task: ``await app.run_async()``.

        The same loop as :meth:`run`, but every idle frame gives the other
        tasks a turn, so the window stays alive while they work. A handler
        may be ``async def``: it is started as a task and the window goes
        on. (A 'quit' handler decides at once, so keep that one plain.)
        Always closes.
        """
        import asyncio
        poll = _gui.ui_poll
        advance = _gui.advance_frame
        handlers = self._handlers
        h = self._h

        def call(fn, ev):
            r = fn(ev)
            if asyncio._is_coro(r):
                asyncio.create_task(r)
                return None
            return r
        try:
            while True:
                ev = poll(h)
                if ev is None:
                    if self._python:
                        self._draw_dirty()
                    advance()
                    if self._idle is not None:
                        self._idle()
                    yield None
                    continue
                if self._python:
                    self._draw_dirty()
                kind, wid, name = ev
                if kind == 'quit':
                    fn = handlers.get('quit')
                    if fn is not None and fn(Event(self, kind, wid)) is False:
                        continue
                    break
                if kind == 'error':
                    fn = handlers.get('error')
                    if fn is None:
                        raise OSError(wid + ': ' + name)
                    call(fn, Event(self, name, wid))
                    continue
                fn = handlers.get(name)
                if fn is not None:
                    call(fn, Event(self, kind, wid))
        finally:
            self.close()

    # ── python renderer ─────────────────────────────────────────────────────

    def _draw_dirty(self):
        dirty = _gui.ui_dirty(self._h)
        if not dirty:
            return
        _gui.begin_frame()
        if dirty == (0,):
            i = 0
            while True:
                node = _gui.ui_node(self._h, i)
                if node is None:
                    break
                self.draw_widget(node)
                i += 1
        else:
            for i in dirty:
                node = _gui.ui_node(self._h, i)
                if node is not None:
                    self.draw_widget(node)
        _gui.end_frame()

    def draw_widget(self, node):
        """Paint one widget.  `node` is (kind, id, text, x, y, w, h, value,
        focused, on).  Override to restyle; call super() for the rest."""
        kind, _id, text, x, y, w, h, value, focused, on = node
        th = _gui.get_theme_color
        fg = th(_TH_TEXT)
        hint = th(_TH_HINT)
        accent = th(_TH_ACCENT)
        if kind == 'window':
            _gui.clear(th(_TH_BG))
            if text:
                _gui.draw_text(16, 8, text, accent, 0, 3)
            return
        if kind == 'status':
            # Storage-OFF chrome label (2026-11-27): the kernel reserved this
            # rect; synthetic node, full frames only, none when healthy.
            _gui.draw_text(x, y, value, 0xFFFF5757, 0, 1)
            return
        if kind in ('row', 'col', 'grid', 'scroll', 'spacer', 'canvas'):
            return
        _gui.fill_rect(x, y, w, h, th(_TH_BG))
        if kind in ('barcode', 'view3d', 'camera'):
            # Drawn natively: the node tuple has no `format=` (or mesh), and
            # one drawing path keeps both renderers' pictures identical.
            _gui.ui_draw_barcode(self._h, _id)
            return
        if kind == 'label':
            _gui.draw_text(x, y + 4, value, fg, 0, 2)
        elif kind == 'heading':
            _gui.draw_text(x, y + 4, value, accent, 0, 3)
        elif kind in ('input', 'textarea', 'select'):
            cap = 40 if text else 0
            if text:
                _gui.draw_text(x, y + 4, text, hint, 0, 2)
            _gui.draw_sunken(x, y + cap, w, h - cap)
            shown = '< ' + value + ' >' if kind == 'select' else value
            if focused and kind != 'select':
                shown = shown + '_'
            ly = y + cap + 4
            for line in shown.split('\n'):
                if ly + 40 > y + h:
                    break
                _gui.draw_text(x + 8, ly, line, fg, 0, 2)
                ly += 40
        elif kind == 'button':
            _gui.draw_button(x, y, w, h, value, 1 if focused else 0)
        elif kind in ('toggle', 'check'):
            flags = 1 | (2 if on else 0) | (4 if focused else 0)
            _gui.draw_check(x, y, h, max(8, h - 12), 1, 2, flags, text)
        elif kind == 'progress':
            cap = 40 if text else 0
            if text:
                _gui.draw_text(x, y + 4, text, hint, 0, 2)
            try:
                v = int(value)
            except ValueError:
                v = 0
            _gui.draw_progress(x, y + cap, w, 20, 1, 3, v, th(_TH_INPUT), accent)
        elif kind in ('gauge', 'metric'):
            _gui.fill_rect(x, y, w, h, th(_TH_INPUT))
            if text:
                _gui.draw_text(x + 8, y + 4, text, hint, 0, 2)
            _gui.draw_text(x + 8, y + (44 if text else 4), value, accent, 0, 3)
        elif kind in ('list', 'table'):
            # The newest rows that fit, like the native renderer (a log tail).
            rows = [r for r in value.split('\n') if r]
            fit = h // 40 if h > 0 else 0
            ly = y
            for line in rows[len(rows) - fit:] if fit else []:
                _gui.draw_text(x, ly + 4, line, fg, 0, 2)
                ly += 40
        elif kind in ('clock', 'timer'):
            _gui.draw_text(x, y + 8, value, accent, 0, 3)
        elif kind in ('vital', 'vital_group', 'alarm_bar', 'wave', 'footer'):
            self._draw_medical(kind, _id, x, y, w, h, value)
        elif kind in _MEDICAL_2A:
            self._draw_medical_text(kind, _id, x, y, w, h, value)
        elif kind in _MEDICAL_3_TRACES:
            th = _gui.get_theme_color
            _gui.fill_rect(x, y, w, h, th(_TH_INPUT))
            _gui.draw_text(x + 8, y + 4, _id, th(_TH_HINT), 0, 1)
            _gui.draw_text(x + 8, y + 24, kind + ' (native only)', th(_TH_HINT), 0, 1)
        elif kind == 'panel':
            _gui.fill_rect(x, y, w, h, th(_TH_BORDER))
            _gui.fill_rect(x + 1, y + 1, w - 2, h - 2, th(_TH_INPUT))
            if text:
                _gui.draw_text(x + 8, y + 4, text, accent, 0, 2)

    def _draw_medical(self, kind, wid, x, y, w, h, value):
        # Minimal fallback for the medical widgets (2026-11-04): the text the
        # kernel displays in a box - the value (or `---`), then on its own
        # line the quality tag or the limit in text (final review E2: the
        # node value carries both, `shown\nnote`).  Traces are
        # native only - a Python sweep would allocate per sample.  `footer`
        # is the engine's synthetic last node: the fixed NOT FOR PRIMARY
        # MONITORING line, which this renderer must draw too.
        th = _gui.get_theme_color
        _gui.fill_rect(x, y, w, h, th(_TH_INPUT))
        if kind == 'footer':
            _gui.draw_text(x + 16, y + 6, value, th(_TH_HINT), 0, 1)
        elif kind == 'wave':
            _gui.draw_text(x + 8, y + 4, 'wave (native only)', th(_TH_HINT), 0, 1)
        elif kind == 'alarm_bar':
            _gui.draw_text(x + 8, y + 4, value or 'no limit violations', th(_TH_TEXT), 0, 2)
        else:
            lines = (value or '---').split('\n')
            _gui.draw_text(x + 8, y + 4, wid, th(_TH_HINT), 0, 1)
            _gui.draw_text(x + 8, y + 28, lines[0] or '---', th(_TH_TEXT), 0, 3)
            if len(lines) > 1:
                _gui.draw_text(x + 8, y + h - 22, lines[1], th(_TH_TEXT), 0, 1)


    def _draw_medical_text(self, kind, wid, x, y, w, h, value):
        # Phase 2a widgets (2026-11-04): the kernel's display string (what
        # ui.get returns) in a box, one line per row that fits.  Trends are
        # native only, like wave traces; event buttons, Start BP and the
        # intake box take presses only in the native renderer.
        th = _gui.get_theme_color
        _gui.fill_rect(x, y, w, h, th(_TH_INPUT))
        _gui.draw_text(x + 8, y + 4, wid, th(_TH_HINT), 0, 1)
        if kind == 'trend':
            _gui.draw_text(x + 8, y + 24, 'trend (native only)', th(_TH_HINT), 0, 1)
            return
        ly = y + 24
        for line in (value or '---').split('\n'):
            if ly + 20 > y + h:
                break
            _gui.draw_text(x + 8, ly, line, th(_TH_TEXT), 0, 1)
            ly += 20


_MEDICAL_2A = ('trend', 'trend_table', 'events', 'case_timer', 'nibp_cycle',
               'infusion', 'fluid_balance', 'bed_grid',
               # Phase 3 (2026-11-05): the kernel's display string in a box;
               # traces/spectra are native only (a Python sweep would
               # allocate per sample).
               'bar_range', 'delta', 'state', 'results', 'event_counter',
               'timeline')
_MEDICAL_3_TRACES = ('wave_stack', 'twelve_lead', 'strip', 'spectrogram',
                     'loop', 'scatter', 'histogram', 'state_timeline',
                     # Phase 4 (2026-11-05): frames are native only (a Python
                     # blit would allocate per pixel).
                     'image', 'cine', 'mmode', 'caliper', 'thumbs', 'video',
                     'annotate')


def load(src, renderer='native'):
    """Start a window from NXUI source; raises ValueError('line N: code: ...')."""
    return App(src, renderer)


def load_file(path, renderer='native'):
    """`load` from a file (e.g. /var/screen.nxui)."""
    f = open(path)
    try:
        src = f.read()
    finally:
        f.close()
    return App(src, renderer)
