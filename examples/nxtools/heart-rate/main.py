# heart-rate: show the live value of a Bluetooth heart rate sensor.
# Works with a chest strap, a watch that broadcasts its heart rate, or a phone
# app that acts as a heart rate sensor.  Connects only to the name you type.
# A display example, not a patient monitor: no alarm, nothing is saved.
# Guide: docs/development/bluetooth-python.md
import time

import bluetooth
import ui

HEART_RATE = '2a37'     # standard id of the heart rate value
SWITCH = '2902'         # its notification switch
QUIET_MS = 5000         # no value for this long: show none, not an old one

dev = None              # the open connection
handle = 0              # where the heart rate arrives
last = 0                # when the last value came
wait = 0                # idle rounds until the search starts
count = 0

app = ui.load(r'''
window "Heart rate" accent=red
  input #name "Sensor name (or part of it)" on=find
  row
    button #find "Connect" accent=blue
    button "Close" on=quit
  metric #bpm unit=bpm min=0 max=300 value=0
  label #status "Type the name of your sensor."
''')


def say(text):
    app.set('status', text[:60])


def drop(text):
    global dev
    if dev:
        dev.close()
    dev = None
    app.set('bpm', 0)
    say(text)


def beats(value):
    # Bit 0 of the first byte: the number has two bytes instead of one.
    if len(value) < 2 or (value[0] & 1 and len(value) < 3):
        return None
    return value[1] | value[2] << 8 if value[0] & 1 else value[1]


def connect(name):
    global dev, handle, last
    near = [d for d in bluetooth.scan(5)
            if d['connectable'] and name in d['name'].lower()]
    if not near:
        return say('No sensor with this name nearby.')
    best = max(near, key=lambda d: d['rssi'])
    dev = bluetooth.connect(best['addr'])
    # Find the value by its id: handles differ between products.
    rate = [c for c in dev.characteristics() if c['uuid'] == HEART_RATE]
    if not rate:
        return drop('This device has no heart rate value.')
    handle = rate[0]['handle']
    switch = [d for d in dev.descriptors(handle + 1, handle + 1)
              if d['uuid'] == SWITCH]
    if not switch:
        return drop('This device does not send live values.')
    dev.subscribe(switch[0]['handle'])
    last = time.ticks_ms()
    say('Connected to ' + best['name'])


def problem(e):
    code = e.args[0] if e.args else 0
    if isinstance(e, bluetooth.Denied):
        return 'Refused: pair the sensor first, or not allowed here.'
    if code == 19:
        return 'Bluetooth is off (bt status).'
    if code == 110:
        return 'The sensor did not answer.'
    return 'Bluetooth error ' + str(code)


@app.on('find')
def find(ev):
    global wait
    if not app.get('name'):
        return say('Type the name of your sensor.')
    drop('Looking for the sensor ...')
    wait = 5            # let the window show the line above first


def step():
    global wait, last, count
    try:
        if wait:
            wait -= 1
            if not wait:
                connect(app.get('name').lower())
        if not dev:
            return
        note = dev.notification()
        while note:
            if note[0] == handle:
                bpm = beats(note[1])
                if bpm is not None:
                    app.set('bpm', bpm)
                    last = time.ticks_ms()
                    count += 1
            note = dev.notification()
        if time.ticks_diff(time.ticks_ms(), last) > QUIET_MS:
            drop('No value for 5 seconds. Connect again.')
    except OSError as e:
        drop(problem(e))


app.idle(step)
try:
    app.run()
finally:
    if dev:
        dev.close()
print('heart-rate:', count, 'values received')
