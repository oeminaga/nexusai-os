import ui

app = ui.load(r'''
window "{{title}}" accent=blue
  clock interval={{interval}}
  label "Uptime. ESC quits."
''')
app.run()
