import ui
import _os

_PATH = '{{save_path}}'
_LABELS = {{labels}}


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# One toggle per label (ids t1..t4); every flip rewrites the file, so there
# is no Save button to forget (one model: a change is saved when it is made).
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
for _i in range(len(_LABELS)):
    _DOC += '  toggle #t' + str(_i + 1) + ' ' + _q(_LABELS[_i]) + ' on=flip\n'
_DOC += '  label #status "Changes are saved as you make them."\n  button "Close" on=quit\n'
app = ui.load(_DOC)


def _save(ev):
    data = ''
    for i in range(len(_LABELS)):
        data = data + _LABELS[i] + '=' + ('1' if app.get('t' + str(i + 1)) == 'on' else '0') + chr(10)
    try:
        _os.write_text(_PATH, data)
        app.set('status', ('Saved -> ' + _PATH)[:60])
    except Exception as e:
        app.set('status', ('Save error: ' + str(e))[:60])


app.on('flip')(_save)
app.run()
