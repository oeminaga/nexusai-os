import ui
import _os

_PATH = '{{save_path}}'
_LABELS = {{labels}}
_N = len(_LABELS)
_votes = [0] * _N


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# The question, then one row per option: its button (ids b1..b4) and its
# count (ids n1..n4).  Every vote rewrites the tally file.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
_DOC += '  label ' + _q('{{question}}') + '\n'
for _i in range(_N):
    _DOC += '  row\n'
    _DOC += '    button #b' + str(_i + 1) + ' ' + _q(_LABELS[_i]) + '\n'
    _DOC += '    label #n' + str(_i + 1) + ' "0 votes"\n'
_DOC += '  label #status\n'
_DOC += '  button "Close" on=quit\n'
app = ui.load(_DOC)


def _make(i):
    def _vote(ev):
        _votes[i] += 1
        app.set('n' + str(i + 1), str(_votes[i]) + (' vote' if _votes[i] == 1 else ' votes'))
        data = ''
        for k in range(_N):
            data = data + _LABELS[k] + ': ' + str(_votes[k]) + chr(10)
        try:
            _os.write_text(_PATH, data)
            app.set('status', ('Saved -> ' + _PATH)[:60])
        except Exception as e:
            app.set('status', ('Save error: ' + str(e))[:60])
    return _vote


for _i in range(_N):
    app.on('b' + str(_i + 1))(_make(_i))
app.run()
