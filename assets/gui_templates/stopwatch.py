import ui

app = ui.load(r'''
window "{{title}}" accent=blue
  timer #sw mode=up
  row
    button "Start"
    button "Stop"
    button "Reset"
''')
app.on('start')(lambda ev: app.set('sw', 'start'))
app.on('stop')(lambda ev: app.set('sw', 'stop'))
app.on('reset')(lambda ev: app.set('sw', 'reset'))
app.run()
