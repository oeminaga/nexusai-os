import ui

_K = ['C', '<', '/', '*', '7', '8', '9', '-', '4', '5', '6', '+', '1', '2', '3', '=', '0', '.']
_cur = '0'
_acc = 0.0
_op = ''
_new = True


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# The display (large), sixteen keys in a 4-column grid, then a row with the
# wide 0 and the point, so no row ends ragged.  Ids stay k0..k17 in key
# order.  The backspace key reads Del; = is the one filled key.
_SHOWN = {'<': 'Del'}
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n  label #disp "0" size=l align=right\n  grid cols=4\n'
for _i in range(16):
    _DOC += '    button #k' + str(_i) + ' ' + _q(_SHOWN.get(_K[_i], _K[_i])) + (' accent=blue' if _K[_i] == '=' else '') + '\n'
_DOC += '  row\n'
for _i in range(16, len(_K)):
    _DOC += '    button #k' + str(_i) + ' ' + _q(_K[_i]) + '\n'
_DOC += '  button "Close" on=quit\n'
app = ui.load(_DOC)


def _apply():
    global _cur
    try:
        _b = float(_cur)
        _r = _acc + _b if _op == '+' else _acc - _b if _op == '-' else _acc * _b if _op == '*' else _acc / _b
        _cur = 'Error' if not abs(_r) < 1e12 else str(int(_r)) if _r == int(_r) else str(round(_r, 8))
    except Exception:
        _cur = 'Error'


def _press(k):
    global _cur, _acc, _op, _new
    if k == 'C':
        _cur, _acc, _op, _new = '0', 0.0, '', True
    elif _cur == 'Error':
        return
    elif k == '<':
        _cur = _cur[:-1] if not _new and len(_cur) > 1 else '0'
    elif k in '+-*/=':
        if _op and not _new:
            _apply()
        if _cur != 'Error':
            _acc = float(_cur)
            _op = '' if k == '=' else k
        else:
            _op = ''
        _new = True
    elif _new:
        _cur = '0.' if k == '.' else k
        _new = False
    elif k != '.' or '.' not in _cur:
        if len(_cur) < 12:
            _cur = k if _cur == '0' else _cur + k
    app.set('disp', _cur + (' ' + _op if _op else ''))


def _make(k):
    def _h(ev):
        _press(k)
    return _h


for _i in range(len(_K)):
    app.on('k' + str(_i))(_make(_K[_i]))
app.run()
