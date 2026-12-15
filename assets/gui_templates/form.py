import ui
import _os

_PATH = '{{save_path}}'
_FIELDS = ['{{field1}}', '{{field2}}', '{{field3}}']
_FIELDS = [_f for _f in _FIELDS if _f]
_N = len(_FIELDS)
_TAB = chr(9)
_NL = chr(10)
_SHOWN = 5


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# One input per named field (ids f1..f3); Tab moves between them and ENTER
# in the last one saves.  An unnamed field is left out, not shown as a bare
# box.  Every Save is one ENTRY: one line of the file, the fields joined by
# a tab.  Save clears the fields for the next entry; Previous / Next bring a
# saved entry back into the fields, and Save then replaces that line
# (2026-11-28: Save used to overwrite the whole file with the one record
# and leave the text in the fields, so nothing typed earlier could be
# looked at or corrected).
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
_DOC += '  label #mode "New entry"\n'
for _i in range(_N):
    _on = ' on=save' if _i == _N - 1 else ''
    _DOC += '  input #f' + str(_i + 1) + ' ' + _q(_FIELDS[_i]) + _on + '\n'
_DOC += '  row\n    button "Save" accent=blue\n    button "New"\n'
_DOC += '    button "Previous" on=prev\n    button "Next" on=next\n'
_DOC += '    button "Close" on=quit\n'
_DOC += '  label #status\n'
_DOC += '  list #entries rows=' + str(_SHOWN) + ' size=s\n'
app = ui.load(_DOC)

# The file's lines, kept as they are: a line this window did not write is
# shown and kept, and only the line being edited is ever replaced.
_lines = []
# cur: -1 = a new entry, else the index of the entry in the fields.
# draft: what was typed into a new entry before stepping back to an old one.
# warned: the entry whose unsaved changes the operator was told about.
# locked: the file exists but could not be read, so it is not written over.
_S = {'cur': -1, 'draft': [''] * _N, 'warned': -2, 'locked': False}


def _say(msg):
    app.set('status', msg[:60])


def _parse(line):
    parts = line.split(_TAB)
    vals = []
    for i in range(_N):
        v = parts[i] if i < len(parts) else ''
        pre = _FIELDS[i] + ': '
        if v.startswith(pre):
            v = v[len(pre):]
        vals.append(v)
    return vals


def _read():
    return [(app.get('f' + str(i + 1)) or '').replace(_TAB, ' ') for i in range(_N)]


def _fill(vals):
    for i in range(_N):
        wid = 'f' + str(i + 1)
        try:
            app.set(wid, vals[i])
        except ValueError:
            # Longer than the box takes, or not plain text (a foreign file).
            try:
                app.set(wid, vals[i][:20])
            except ValueError:
                app.set(wid, '')


def _show():
    n = len(_lines)
    cur = _S['cur']
    if cur < 0:
        app.set('mode', 'New entry (' + str(n) + ' saved)')
    else:
        app.set('mode', 'Editing entry ' + str(cur + 1) + ' of ' + str(n))
    first = (n - _SHOWN) if cur < 0 else (cur - 2)
    first = max(0, min(first, n - _SHOWN))
    rows = []
    for i in range(first, min(n, first + _SHOWN)):
        mark = '> ' if i == cur else '  '
        # Empty trailing fields leave no dangling separators.
        rows.append((mark + str(i + 1) + '. ' + ' | '.join(_parse(_lines[i])).rstrip(' |'))[:70])
    try:
        app.set('entries', _NL.join(rows))
    except ValueError:
        app.set('entries', '')


def _go(to, keep=True):
    if keep and _S['cur'] < 0:
        _S['draft'] = _read()
    _S['cur'] = to
    _S['warned'] = -2
    _fill(_S['draft'] if to < 0 else _parse(_lines[to]))
    _show()
    _say('')
    app.focus('f1')


def _may_leave():
    # Changes to a saved entry are not dropped without a word: the first
    # press says so, the second one leaves.
    cur = _S['cur']
    if cur < 0 or _read() == _parse(_lines[cur]) or _S['warned'] == cur:
        return True
    _S['warned'] = cur
    _say('Not saved. Save, or press again to drop the changes.')
    return False


def _save(ev):
    vals = _read()
    if not ''.join(vals).strip():
        _say('Type a value first.')
        app.focus('f1')
        return
    if _S['locked']:
        _say(('Cannot read ' + _PATH + '; not saved over it.')[:60])
        return
    line = _TAB.join([_FIELDS[i] + ': ' + vals[i] for i in range(_N)])
    cur = _S['cur']
    old = None
    if cur < 0:
        _lines.append(line)
    else:
        old = _lines[cur]
        _lines[cur] = line
    try:
        _os.write_text(_PATH, _NL.join(_lines) + _NL)
    except Exception as e:
        # The file is unchanged: keep the list and the fields as they were.
        if cur < 0:
            _lines.pop()
        else:
            _lines[cur] = old
        _say(('Save error: ' + str(e))[:60])
        return
    done = ('Saved entry ' + str(len(_lines))) if cur < 0 else ('Updated entry ' + str(cur + 1))
    _S['cur'] = -1
    _S['draft'] = [''] * _N
    _S['warned'] = -2
    _fill(_S['draft'])
    _show()
    _say((done + ' -> ' + _PATH)[:60])
    app.focus('f1')


def _prev(ev):
    n = len(_lines)
    if n == 0:
        _say('No saved entries yet.')
        return
    if not _may_leave():
        return
    cur = _S['cur']
    _go(n - 1 if cur < 0 else max(0, cur - 1))


def _next(ev):
    cur = _S['cur']
    if cur < 0:
        _say('This is the new entry. Previous shows saved ones.')
        return
    if not _may_leave():
        return
    _go(cur + 1 if cur + 1 < len(_lines) else -1)


def _new(ev):
    if not _may_leave():
        return
    _S['draft'] = [''] * _N
    _go(-1, False)


try:
    _text = _os.read_text(_PATH)
except Exception:
    _text = ''
    try:
        _os.stat(_PATH)
        _S['locked'] = True
    except Exception:
        pass
for _l in _text.split(_NL):
    _l = _l.replace(chr(13), '')
    if _l.strip():
        _lines.append(_l)
_show()

app.on('save')(_save)
app.on('prev')(_prev)
app.on('next')(_next)
app.on('new')(_new)
app.run()
