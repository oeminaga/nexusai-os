import ui

_lines = []

app = ui.load(r'''
window "Celsius to Fahrenheit" accent=blue
  label "Type a temperature in Celsius. ENTER converts, ESC quits."
  row
    input #text "Celsius" on=show
    button "Show"
  label #status
  list #lines rows=12 size=s
''')


def _tenths(text):
    # '37.5' -> 375, '-4' -> -40.  Whole tenths only, so the arithmetic
    # stays in integers; anything else is not a temperature.
    t = text.strip().replace(',', '.')
    neg = t.startswith('-')
    if neg or t.startswith('+'):
        t = t[1:]
    # str.partition is not in the device's MicroPython build (AttributeError
    # on the device, QEMU 2026-12-08); find + slices are.
    at = t.find('.')
    dot = at >= 0
    whole, frac = (t[:at], t[at + 1:]) if dot else (t, '')
    if not whole.isdigit() or (dot and not (len(frac) == 1 and frac.isdigit())):
        return None
    value = int(whole) * 10 + (int(frac) if frac else 0)
    return -value if neg else value


def _fmt(tenths):
    sign = '-' if tenths < 0 else ''
    tenths = abs(tenths)
    return sign + str(tenths // 10) + '.' + str(tenths % 10)


def _to_fahrenheit(c10):
    # F = C * 9 / 5 + 32, in tenths, rounded half away from zero.
    n = c10 * 18
    return (n + 5) // 10 + 320 if n >= 0 else -((-n + 5) // 10) + 320


def _show(ev):
    t = app.get('text')
    if not t:
        return
    c10 = _tenths(t)
    if c10 is None or abs(c10) > 99999:
        app.set('status', 'Not a temperature. Use digits, like 37.5')
        return
    _lines.append(_fmt(c10) + ' C = ' + _fmt(_to_fahrenheit(c10)) + ' F')
    app.set('lines', '\n'.join(_lines[-12:]))
    app.set('text', '')
    app.set('status', '')


app.on('show')(_show)
app.run()
