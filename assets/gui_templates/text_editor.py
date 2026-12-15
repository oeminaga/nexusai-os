import ui
import _os

_PATH = '{{save_path}}'

app = ui.load(r'''
window "{{title}}" accent=blue
  textarea #body "Text" rows=8 max=512
  row
    button "Save" accent=blue
    button "Close" on=quit
  label #status
''')
app.set('body', '{{text}}')
_saved = app.get('body') or ''
_asked = False


def _save(ev):
    global _saved, _asked
    try:
        _os.write_text(_PATH, app.get('body') or '')
        _saved = app.get('body') or ''
        _asked = False
        app.set('status', ('Saved -> ' + _PATH)[:60])
    except Exception as e:
        app.set('status', ('Save error: ' + str(e))[:60])




# Close or ESC with unsaved text asks once; a second Close discards.
def _quit(ev):
    global _asked
    if (app.get('body') or '') != _saved and not _asked:
        _asked = True
        app.set('status', 'Unsaved changes. Save, or close again to discard.')
        return False
    return True


app.on('save')(_save)
app.on('quit')(_quit)
app.run()
