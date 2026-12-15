import ui
import _os

_PATH = '/sandbox/stock-count/stock.txt'
_ITEMS = ['Gloves', 'Masks', 'Syringes', 'Swabs']
_counts = {}
for _name in _ITEMS:
    _counts[_name] = 0

# One line per item, "Gloves=12".  A line that does not fit is ignored, so a
# damaged file gives zero counts instead of a window that will not open.
try:
    for _line in _os.read_text(_PATH).split(chr(10)):
        _name, _eq, _value = _line.partition('=')
        if _name in _counts:
            try:
                _counts[_name] = max(0, min(99999, int(_value.strip())))
            except ValueError:
                pass
except Exception:
    pass

app = ui.load(r'''
window "Stock count" accent=blue
  select #item "Item" options="Gloves,Masks,Syringes,Swabs" value=Gloves
  metric #count value=0 min=0 max=99999
  row
    button #minus "-"
    button #plus "+"
  row
    button "Save" accent=blue
    button "Close" on=quit
  label #status
''')


def _item():
    name = app.get('item')
    return name if name in _counts else _ITEMS[0]


def _show():
    app.set('count', _counts[_item()])


@app.on('item')
def _picked(ev):
    _show()
    app.set('status', '')


@app.on('minus')
def _minus(ev):
    name = _item()
    _counts[name] = max(0, _counts[name] - 1)
    _show()


@app.on('plus')
def _plus(ev):
    name = _item()
    _counts[name] = min(99999, _counts[name] + 1)
    _show()


@app.on('save')
def _save(ev):
    data = ''
    for name in _ITEMS:
        data = data + name + '=' + str(_counts[name]) + chr(10)
    try:
        _os.write_text(_PATH, data)
        app.set('status', ('Saved -> ' + _PATH)[:60])
    except Exception as e:
        app.set('status', ('Save error: ' + str(e))[:60])


_show()
app.run()
