import ui

app = ui.load(r'''
window "{{title}}" accent=blue
  label "{{message}}"
  row
    button #ok "{{ok_label}}" accent=blue
    button #cancel "{{cancel_label}}"
  label #result
''')


@app.on('ok')
def _ok(ev):
    app.set('result', 'Result: OK')


@app.on('cancel')
def _cancel(ev):
    app.set('result', 'Result: Cancel')


app.run()
