import ui

_LABELS = {{labels}}


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# One button per label (ids b1..b4), then a line that names the pick.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n  row\n'
for _i in range(len(_LABELS)):
    _DOC += '    button #b' + str(_i + 1) + ' ' + _q(_LABELS[_i]) + '\n'
_DOC += '  label #picked\n  button "Close" on=quit\n'
app = ui.load(_DOC)


def _make(i):
    def _pick(ev):
        app.set('picked', 'Selected: ' + _LABELS[i])
    return _pick


for _i in range(len(_LABELS)):
    app.on('b' + str(_i + 1))(_make(_i))
app.run()
