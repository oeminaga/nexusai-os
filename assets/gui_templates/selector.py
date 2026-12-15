import ui
import _os

_PATH = '{{save_path}}'
_NAME = '{{label}}'
_OPTS = {{labels}}


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# One drop-down over the options (the first is preselected), Save writes
# "name: choice" to the file.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
_DOC += '  select #choice ' + _q(_NAME) + ' options=' + _q(','.join(_OPTS)) + ' value=' + _q(_OPTS[0]) + '\n'
_DOC += '  row\n    button "Save" accent=blue\n    button "Close" on=quit\n'
_DOC += '  label #status\n'
app = ui.load(_DOC)


def _save(ev):
    try:
        _os.write_text(_PATH, _NAME + ': ' + (app.get('choice') or '') + chr(10))
        app.set('status', ('Saved -> ' + _PATH)[:60])
    except Exception as e:
        app.set('status', ('Save error: ' + str(e))[:60])


app.on('save')(_save)
app.run()
