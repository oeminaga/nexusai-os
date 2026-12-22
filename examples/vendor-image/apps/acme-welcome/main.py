import ui

app = ui.load(r'''
window "Acme Station" accent=blue
  label "Welcome. This app comes with the vendor image." size=l
  button "Say hello" on=hello
  label #status "Press the button, or ESC for the console."
''')


def hello(value=None):
    app.set('status', 'Hello from Acme!')


app.run()
