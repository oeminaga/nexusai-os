import ui
import _gui

_TICK = {{interval}}


def _q(s):
    return '"' + s.replace('\\', '\\\\').replace('"', '\\"') + '"'


# The facts are read once; the clock is the live part.
_DOC = 'window ' + _q('{{title}}') + ' accent=blue\n'
_DOC += '  label ' + _q('Screen: ' + str(_gui.screen_w()) + ' x ' + str(_gui.screen_h())) + '\n'
_DOC += '  label ' + _q('Outputs: ' + str(_gui.screen_count())) + '\n'
_DOC += '  label "Uptime"\n'
_DOC += '  clock interval=' + str(_TICK) + '\n'
app = ui.load(_DOC)
app.run()
