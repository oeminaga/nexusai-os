# bt-scan: list the Bluetooth sensors near the device, the strongest first.
# Only listens; it connects to nothing.  Guide: docs/development/bluetooth-python.md
import bluetooth

SECONDS = 8

try:
    print('Listening for', SECONDS, 'seconds ...')
    found = bluetooth.scan(SECONDS)
    found.sort(key=lambda d: -d['rssi'])
    named = [d for d in found if d['name']]
    for d in named:
        note = '' if d['connectable'] else '  (does not accept connections)'
        print(d['addr'], str(d['rssi']) + ' dBm', d['name'] + note)
    print(len(named), 'with a name,', len(found) - len(named), 'without')
except bluetooth.Denied as e:
    print('Not allowed:', e.args[1])
except OSError as e:
    if e.args[0] == 19:
        print('Bluetooth is off or this image has no radio support (bt status).')
    else:
        print('Bluetooth error', e.args[0])
