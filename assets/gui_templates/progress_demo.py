import ui

app = ui.load(r'''
window "{{title}}" accent=blue
  label "{{label}}"
  progress #bar seconds={{duration}}
''')
app.run()
