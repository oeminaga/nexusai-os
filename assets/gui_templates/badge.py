import ui
import _os

_FIELDS = [_f for _f in ['{{field1}}', '{{field2}}', '{{field3}}'] if _f]
_N = len(_FIELDS)
_SYM = '{{symbology}}'
if _SYM not in ('qr', 'code128', 'datamatrix'):
    _SYM = 'qr'
_PATH = '{{save_path}}'


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# One input per named field (ids f1..f3), Show code / New / Close buttons,
# the barcode widget (it shows a dash until a code is made) and a status
# line under it.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
for _i in range(_N):
    # Only the last field submits; Tab moves between the others.
    _on = ' on=show_code' if _i == _N - 1 else ''
    _DOC += '  input #f' + str(_i + 1) + ' ' + _q(_FIELDS[_i]) + _on + '\n'
_DOC += '  row\n    button #show_code "Show code" accent=blue\n    button "New"\n    button "Close" on=quit\n'
_DOC += '  barcode #code format=' + _SYM + ' value="-" h=160\n'
_DOC += '  label #status\n'
app = ui.load(_DOC)


def _say(msg):
    app.set('status', msg[:60])


def _show(ev):
    vals = [(app.get('f' + str(i + 1)) or '') for i in range(_N)]
    code = ' '.join([v for v in vals if v])
    if not code:
        _say('Type a value first.')
        return
    try:
        app.set('code', code)
    except ValueError:
        _say('That cannot be encoded.')
        return
    msg = 'Code for: ' + code
    if _PATH:
        line = '; '.join([_FIELDS[i] + ': ' + vals[i] for i in range(_N)])
        try:
            try:
                old = _os.read_text(_PATH)
            except Exception:
                old = ''
            _os.write_text(_PATH, old + line + chr(10))
            msg = msg + ' (saved)'
        except Exception as e:
            msg = 'Save error: ' + str(e)
    _say(msg)


def _new(ev):
    for i in range(_N):
        app.set('f' + str(i + 1), '')
    app.set('code', '-')
    _say('')


app.on('show_code')(_show)
app.on('new')(_new)
app.run()
