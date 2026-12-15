import ui

_MIN = {{minutes}}


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# A countdown of whole minutes (1..25); the line under it says when the
# time is up.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
_DOC += '  label ' + _q('{{label}}') + '\n'
_DOC += '  timer #left seconds=' + str(_MIN * 60) + ' on=done\n'
_DOC += '  label #status "" accent=amber\n'
_DOC += '  button "Close" on=quit\n'
app = ui.load(_DOC)


def _done(ev):
    app.set('status', 'Time is up.')


app.on('done')(_done)
app.run()
