import ui

_lines = []

app = ui.load(r'''
window "{{title}}" accent=blue
  label "{{hint}}"
  row
    input #text "{{label}}" on=show
    button "Show"
  list #lines rows=12 size=s
''')


def _show(ev):
    t = app.get('text')
    if t:
        _lines.append(t)
        app.set('lines', '\n'.join(_lines[-12:]))
        app.set('text', '')


app.on('show')(_show)
app.run()
