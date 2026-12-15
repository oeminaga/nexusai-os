import ui
import _os

_PATH = '{{save_path}}'
_MODELS = ['cube', 'pyramid', 'sphere', 'cylinder', 'cone', 'torus', 'bladder', 'colon']
_M = '{{model}}'.strip().lower()
if _M not in _MODELS:
    _M = 'cube'

# Fields on the left, a live 3D preview of the chosen shape on the right.
# Save appends one line: both fields, the shape and the view it was left at.
app = ui.load(r'''
window "{{title}}" accent=blue
  row
    col
      input #f1 "{{field1}}"
      input #f2 "{{field2}}"
      select #model "Shape" options="cube,pyramid,sphere,cylinder,cone,torus,bladder,colon" on=set:view:model={value}
      toggle #spin "Spin" value=on on=set:view:spin={value}
    view3d #view "Preview" h=300 spin=on
  row
    button "Save" accent=blue
    button "Close" on=quit
  label #status
''')
app.set('model', _M)
app.set('view', 'model=' + _M)


# The shape select and the spin toggle drive the preview from the document
# (`on=set:view:...`, 2026-11-28); only Save needs Python.
@app.on('save')
def _save(ev):
    line = (app.get('f1') or '') + ' | ' + (app.get('f2') or '') + ' | ' + app.get('model') + ' | view ' + app.get('view') + chr(10)
    old = ''
    try:
        old = _os.read_text(_PATH)
    except Exception:
        pass
    try:
        _os.write_text(_PATH, old + line)
        # Ready for the next entry (2026-11-28): the shape and view stay.
        app.set('f1', '')
        app.set('f2', '')
        app.focus('f1')
        app.set('status', ('Saved -> ' + _PATH)[:60])
    except Exception as e:
        app.set('status', ('Save error: ' + str(e))[:60])


app.run()
