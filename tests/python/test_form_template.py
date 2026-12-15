"""
test_form_template.py - the `form` GUI template (assets/gui_templates/form.py)

2026-11-28: Save used to overwrite the file with the one record and leave the
text in the fields, and nothing saved could be brought back to correct it.
This runs the template's own Python under the unix MicroPython with a fake
`_gui` (a value store that plays scripted steps) and a fake `_os` (a dict),
and pins: each Save is one entry appended to the file, the fields are cleared
and the caret returns to the first one, Previous / Next bring an entry back,
Save replaces only that entry, and unsaved changes are not dropped silently.
"""
import sys

HERE = __file__.rsplit('/', 1)[0] if '/' in __file__ else '.'
SRC = HERE + '/../../assets/gui_templates/form.py'
PATH = '/var/form.txt'
TAB = chr(9)


class FakeGui:
    def __init__(self, steps):
        self.steps = list(steps)
        self.values = {}
        self.focus = []

    def ui_load(self, src, native=True):
        self.doc = src
        return 7

    def ui_poll(self, h):
        if not self.steps:
            return ('quit', '', '')
        step = self.steps.pop(0)
        if isinstance(step, tuple):
            return step
        step(self)  # a check or typed text between two events
        return None

    def ui_get(self, h, wid):
        return self.values.get(wid)

    def ui_set(self, h, wid, value):
        self.values[wid] = value

    def ui_focus(self, h, wid):
        self.focus.append(wid)

    def ui_close(self, h):
        pass

    def advance_frame(self):
        pass


class FakeOs:
    def __init__(self, files=None, unreadable=False, fail_write=False):
        self.files = dict(files or {})
        self.unreadable = unreadable
        self.fail_write = fail_write
        self.writes = 0

    def read_text(self, path):
        if self.unreadable or path not in self.files:
            raise OSError(2)
        return self.files[path]

    def write_text(self, path, data):
        if self.fail_write:
            raise OSError(5)
        self.writes += 1
        self.files[path] = data

    def stat(self, path):
        if path not in self.files:
            raise OSError(2)
        return (0,)


def body(fields=('First name', 'Last name', 'Note')):
    with open(SRC) as fh:
        text = fh.read()
    slots = {'title': 'Registration', 'save_path': PATH}
    for i in range(3):
        slots['field' + str(i + 1)] = fields[i] if i < len(fields) else ''
    for k in slots:
        text = text.replace('{{' + k + '}}', slots[k])
    assert '{{' not in text
    return text


def typed(**vals):
    def step(g):
        for k in vals:
            g.values[k] = vals[k]
    return step


def click(name):
    return ('click', name, name)


def run(steps, os=None, fields=('First name', 'Last name', 'Note')):
    gui = FakeGui(steps)
    os = os or FakeOs()
    sys.modules['_gui'] = gui
    sys.modules['_os'] = os
    if 'ui' in sys.modules:
        del sys.modules['ui']
    exec(body(fields), {'__name__': '__main__'})
    return gui, os


def lines(os):
    return os.files[PATH].split('\n')[:-1]


# ── Save appends an entry, clears the fields, caret back in the first ──────
seen = {}


def after_first(g):
    seen['fields'] = (g.values['f1'], g.values['f2'], g.values['f3'])
    seen['mode'] = g.values['mode']
    seen['status'] = g.values['status']
    seen['focus'] = g.focus[-1]
    seen['entries'] = g.values['entries']


gui, os = run([
    typed(f1='Ada', f2='Lovelace'),
    click('save'),
    after_first,
    typed(f1='Alan', f2='Turing', f3='x'),
    ('submit', 'f3', 'save'),  # ENTER in the last field saves too
])
assert seen['fields'] == ('', '', ''), seen
assert seen['mode'] == 'New entry (1 saved)', seen
assert seen['status'] == 'Saved entry 1 -> /var/form.txt', seen
assert seen['focus'] == 'f1', seen
assert seen['entries'] == '  1. Ada | Lovelace', seen
assert lines(os) == [
    'First name: Ada' + TAB + 'Last name: Lovelace' + TAB + 'Note: ',
    'First name: Alan' + TAB + 'Last name: Turing' + TAB + 'Note: x',
], os.files
assert 'input #f3 "Note" on=save' in gui.doc, gui.doc

# ── an empty form is not an entry ───────────────────────────────────────────
gui, os = run([click('save')])
assert PATH not in os.files
assert gui.values['status'] == 'Type a value first.'

# ── Previous brings an entry back; Save replaces only that line ────────────
START = 'First name: Ada\tLast name: Lovelace\tNote: \nFirst name: Alan\tLast name: Turing\tNote: x\n'


def editing_two(g):
    assert g.values['mode'] == 'Editing entry 2 of 2', g.values
    assert (g.values['f1'], g.values['f2'], g.values['f3']) == ('Alan', 'Turing', 'x')
    assert g.values['entries'] == '  1. Ada | Lovelace\n> 2. Alan | Turing | x', g.values


def editing_one(g):
    assert g.values['mode'] == 'Editing entry 1 of 2', g.values
    assert g.values['f1'] == 'Ada'


gui, os = run([
    typed(f1='half typed'),
    click('prev'),
    editing_two,
    click('prev'),
    editing_one,
    typed(f2='Byron'),
    click('save'),
], FakeOs({PATH: START}))
assert lines(os) == [
    'First name: Ada' + TAB + 'Last name: Byron' + TAB + 'Note: ',
    'First name: Alan' + TAB + 'Last name: Turing' + TAB + 'Note: x',
], os.files
assert gui.values['status'] == 'Updated entry 1 -> /var/form.txt', gui.values
assert gui.values['mode'] == 'New entry (2 saved)'
assert (gui.values['f1'], gui.values['f2'], gui.values['f3']) == ('', '', '')

# ── the half-typed new entry comes back after looking at an old one ────────
gui, os = run([
    typed(f1='half typed'),
    click('prev'),
    click('next'),
], FakeOs({PATH: START}))
assert gui.values['mode'] == 'New entry (2 saved)', gui.values
assert gui.values['f1'] == 'half typed', gui.values
assert os.writes == 0

# ── unsaved changes to an entry: first press warns, second drops them ──────
def warned(g):
    assert g.values['status'].startswith('Not saved.'), g.values
    assert g.values['mode'] == 'Editing entry 2 of 2'
    assert g.values['f2'] == 'Changed'


gui, os = run([
    click('prev'),
    typed(f2='Changed'),
    click('new'),
    warned,
    click('new'),
], FakeOs({PATH: START}))
assert gui.values['mode'] == 'New entry (2 saved)', gui.values
assert gui.values['f2'] == ''
assert os.files[PATH] == START

# ── a failed write changes nothing and keeps the text ──────────────────────
gui, os = run([typed(f1='Ada'), click('save')], FakeOs(fail_write=True))
assert gui.values['status'].startswith('Save error'), gui.values
assert gui.values['f1'] == 'Ada'
assert gui.values['mode'] == 'New entry (0 saved)'

# ── a file that exists but cannot be read is never written over ────────────
gui, os = run([typed(f1='Ada'), click('save')], FakeOs({PATH: 'precious\n'}, unreadable=True))
assert os.files[PATH] == 'precious\n'
assert gui.values['status'].startswith('Cannot read'), gui.values

# ── lines this window did not write are kept when another one is edited ────
gui, os = run([
    click('prev'),
    typed(f1='Grace'),
    click('save'),
], FakeOs({PATH: 'some older note\nFirst name: Ada\n'}), fields=('First name',))
assert os.files[PATH] == 'some older note\nFirst name: Grace\n', os.files

# ── the list shows the five entries around the one being edited ────────────
many = ''.join(['First name: n' + str(i) + '\n' for i in range(1, 10)])
gui, os = run([click('prev'), click('prev'), click('prev'), click('prev')],
              FakeOs({PATH: many}), fields=('First name',))
assert gui.values['mode'] == 'Editing entry 6 of 9', gui.values
assert gui.values['entries'].split('\n') == [
    '  4. n4', '  5. n5', '> 6. n6', '  7. n7', '  8. n8'], gui.values

print('PASS: test_form_template')
