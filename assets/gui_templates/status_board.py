import ui

_ROWS = {{rows}}
_TICK = {{interval}}


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# One label per row, then a clock that ticks every interval.  The clock is
# drawn at the rows' size so it does not outweigh them.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
for _r in _ROWS:
    _DOC += '  label ' + _q(_r) + '\n'
_DOC += '  clock interval=' + str(_TICK) + ' size=m\n  button "Close" on=quit\n'
app = ui.load(_DOC)
app.run()
