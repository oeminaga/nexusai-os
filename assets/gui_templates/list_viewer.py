import ui


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# The newest lines of the file that fit; the path is quoted into the document.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
_DOC += '  label ' + _q('{{path}}') + '\n'
_DOC += '  list #lines src=' + _q('{{path}}') + ' rows=16 size=s\n'
app = ui.load(_DOC)
app.run()
