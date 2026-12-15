import ui

app = ui.load(r'''
window "Door" accent=amber
  label "The door is open."
  button "OK" on=quit accent=amber
  label "Closes by itself in" size=s accent=gray
  timer #closes seconds=3 on=quit size=s accent=gray
''')
app.run()
