import ui
import _os

_PATH = '/sandbox/hand-hygiene/hygiene.txt'
_LABELS = ['Remove rings and watch', 'Wet hands, apply soap', 'Rub for 20 seconds', 'Rinse and dry']
_N = len(_LABELS)


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# One check box per label (ids c1..c4), a bar and a line that count what is
# done; every tick rewrites the file, so there is no Save to forget.
_DOC = 'window ' + _q('Hand hygiene') + ' accent=blue\n'
for _i in range(_N):
    _DOC += '  check #c' + str(_i + 1) + ' ' + _q(_LABELS[_i]) + ' on=tick\n'
_DOC += '  progress #bar value=0\n'
_DOC += '  label #status ' + _q('0 of ' + str(_N) + ' done') + '\n'
_DOC += '  button "Close" on=quit\n'
app = ui.load(_DOC)


def _tick(ev):
    done = 0
    data = ''
    for i in range(_N):
        on = app.get('c' + str(i + 1)) == 'on'
        if on:
            done += 1
        data = data + _LABELS[i] + '=' + ('1' if on else '0') + chr(10)
    app.set('bar', done * 100 // _N)
    msg = str(done) + ' of ' + str(_N) + ' done'
    try:
        _os.write_text(_PATH, data)
    except Exception as e:
        msg = 'Save error: ' + str(e)
    app.set('status', msg[:60])


app.on('tick')(_tick)
app.run()
