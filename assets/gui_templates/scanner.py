import ui
import _os
import barcode
import camera

_PATH = '{{save_path}}'
_TAB = chr(9)
_NL = chr(10)

# Scanner (2026-11-30): live camera picture (the NXUI `camera` widget, fed
# with `app.frame`) and a read of Code 128 / EAN-13 / UPC-A / QR on every
# third frame.  The same label is not recorded twice while it stays in view;
# it counts again once the camera has looked away for a moment.
app = ui.load(r'''
window "{{title}}" accent=blue
  label #status "Opening the camera"
  camera #cam h=240
  label #code "-"
  label #count "Scanned: 0"
  row
    button "Again"
    button "Close" on=quit
''')

_S = {'last': '', 'miss': 0, 'n': 0, 'cap': None, 'w': 0, 'h': 0, 'tick': 0, 'show': True}


def _say(msg):
    app.set('status', msg[:60])


def _save(fmt, text):
    if not _PATH:
        return ''
    try:
        try:
            old = _os.read_text(_PATH)
        except Exception:
            old = ''
        _os.write_text(_PATH, old + text + _TAB + fmt + _NL)
        return ' (saved)'
    except Exception as e:
        return ' (save error: ' + str(e) + ')'


def _open():
    try:
        cap = camera.VideoCapture(0).open()
        _S['cap'] = cap
        _S['w'] = int(cap.get(3))
        _S['h'] = int(cap.get(4))
        _say('Hold a barcode in front of the camera.')
    except Exception as e:
        _S['cap'] = False
        _say('No camera: ' + str(e))


def _idle():
    if _S['cap'] is None:
        _open()
    cap = _S['cap']
    if not cap:
        return
    ok, frame = cap.read()
    if not ok or frame is None:
        return
    w = _S['w']
    h = _S['h']
    if w <= 0 or h <= 0:
        # Size from the byte count when the camera does not say.
        n = len(frame) // 3
        w = 640 if n == 640 * 480 else (1280 if n == 1280 * 720 else 0)
        h = n // w if w else 0
        if w == 0:
            _say('Unknown frame size.')
            return
    if _S['show']:
        try:
            app.frame('cam', frame, w, h)
        except ValueError:
            # Larger than the widget takes: scan without a picture.
            _S['show'] = False
    _S['tick'] += 1
    if _S['tick'] % 3 != 0:
        return
    try:
        res = barcode.scan(frame, w, h)
    except ValueError:
        _say('Unexpected frame size.')
        return
    if res is None:
        _S['miss'] += 1
        if _S['miss'] > 10:
            _S['last'] = ''
        return
    _S['miss'] = 0
    fmt = res[0]
    text = res[1]
    if text == _S['last']:
        return
    _S['last'] = text
    _S['n'] += 1
    app.set('code', text)
    app.set('count', 'Scanned: ' + str(_S['n']))
    _say('Read ' + fmt + _save(fmt, text))


def _again(ev):
    _S['last'] = ''
    _S['miss'] = 0
    app.set('code', '-')
    _say('Hold a barcode in front of the camera.')


app.on('again')(_again)
app.idle(_idle)
app.run()
