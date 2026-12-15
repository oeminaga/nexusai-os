import ui
import _os

_PATH = '{{save_path}}'
_lines = []

app = ui.load(r'''
window "{{title}}" accent=blue
  label "{{hint}}"
  row
    input #entry "Text" on=save
    button "Save"
  label #status
  list #lines rows=10 size=s
''')


def _say(msg):
    app.set('status', msg[:60])


def _save(ev):
    t = app.get('entry')
    if not t:
        return
    try:
        try:
            old = _os.read_text(_PATH)
        except Exception:
            old = ''
        _os.write_text(_PATH, old + t + chr(10))
        _lines.append(t)
        app.set('lines', '\n'.join(_lines[-10:]))
        app.set('entry', '')
        _say('Saved: ' + t)
    except Exception as e:
        _say('Save error: ' + str(e))


app.on('save')(_save)
app.run()
