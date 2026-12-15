import ui
import _os

_PATH = '{{save_path}}'
_NAME = '{{label}}'
_K = ['1', '2', '3', '4', '5', '6', '7', '8', '9', 'C', '0', '<']
_SHOWN = {'C': 'Clear', '<': 'Del'}
_cur = ''


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# A number typed on the screen, for a panel with no keyboard: the prompt, a
# large right-aligned display, twelve keys (ids k0..k11) and OK / Close.  OK
# appends "name: number" to the file.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
_DOC += '  label ' + _q(_NAME) + '\n'
_DOC += '  label #disp "-" size=l align=right\n'
_DOC += '  grid cols=3\n'
for _i in range(len(_K)):
    _DOC += '    button #k' + str(_i) + ' ' + _q(_SHOWN.get(_K[_i], _K[_i])) + '\n'
_DOC += '  row\n    button #ok "OK" accent=blue\n    button "Close" on=quit\n'
_DOC += '  label #status\n'
app = ui.load(_DOC)


def _show():
    app.set('disp', _cur if _cur else '-')


def _make(k):
    def _h(ev):
        global _cur
        if k == 'C':
            _cur = ''
        elif k == '<':
            _cur = _cur[:-1]
        elif len(_cur) < 12:
            _cur = _cur + k
        _show()
    return _h


def _ok(ev):
    global _cur
    if not _cur:
        app.set('status', 'Enter a number first.')
        return
    try:
        try:
            old = _os.read_text(_PATH)
        except Exception:
            old = ''
        _os.write_text(_PATH, old + _NAME + ': ' + _cur + chr(10))
        app.set('status', ('Saved: ' + _cur)[:60])
        _cur = ''
        _show()
    except Exception as e:
        app.set('status', ('Save error: ' + str(e))[:60])


for _i in range(len(_K)):
    app.on('k' + str(_i))(_make(_K[_i]))
app.on('ok')(_ok)
app.run()
