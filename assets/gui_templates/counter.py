import ui
import _os

_PATH = '{{save_path}}'
_n = {{start}}
try:
    _n = int(_os.read_text(_PATH).strip())
except Exception:
    pass

app = ui.load(r'''
window "{{title}}" accent=blue
  label "{{label}}"
  metric #count value=0 min=-99999 max=99999
  row
    button #minus "-"
    button #plus "+"
  row
    button "Save" accent=blue
    button "Close" on=quit
  label #status
''')
app.set('count', _n)


@app.on('minus')
def _minus(ev):
    global _n
    _n = max(-99999, _n - 1)
    app.set('count', _n)


@app.on('plus')
def _plus(ev):
    global _n
    _n = min(99999, _n + 1)
    app.set('count', _n)


@app.on('save')
def _save(ev):
    try:
        _os.write_text(_PATH, str(_n))
        app.set('status', ('Saved -> ' + _PATH)[:60])
    except Exception as e:
        app.set('status', ('Save error: ' + str(e))[:60])


app.run()
