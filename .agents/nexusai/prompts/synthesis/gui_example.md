import ui
app = ui.load('''
window "Notes"
  input #note "Note"
  row
    button "Save" on=append:/var/notes.txt
    button "Count"
    button "Quit"
  label #status
''')
@app.on('count')
def count(ev):
    app.set('status', 'Typed ' + str(len(app.get('note') or '')) + ' characters')
app.run()

# Second example: readouts refreshed from the OS
import ui
import _os
app = ui.load('''
window "Device"
  row
    gauge #cpu "CPU" unit="%" min=0 max=100 warn=90 value=0
    metric #up "Uptime" unit=s value=0
  button "Refresh"
  label #status
''')
@app.on('refresh')
def refresh(ev):
    try:
        rc, out = _os.run("status")
        app.set('status', 'Updated' if rc == 0 else 'Status failed')
    except ValueError:
        app.set('status', 'Denied')
app.run()
