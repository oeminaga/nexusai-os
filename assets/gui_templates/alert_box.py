import ui

app = ui.load(r'''
window "{{title}}" accent=amber
  label "{{message}}"
  button "OK" on=quit accent=amber
  label "Closes by itself in" size=s accent=gray
  timer #closes seconds={{interval}} on=quit size=s accent=gray
''')
app.run()
