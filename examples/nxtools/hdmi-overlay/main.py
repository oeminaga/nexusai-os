# hdmi-overlay: the HDMI input, live, over the whole screen, with a drawing
# over it.
#
# The kernel shows the open camera in the `camera src=live` widget frame by
# frame; this script only says WHAT is drawn over the picture, a few times a
# second, with app.overlay().  Positions are thousandths of the picture
# (0 = left / top, 1000 = right / bottom), so nothing here depends on the
# screen mode or the input's resolution.
#
# The moving box is a stand-in for a result of your own (a detection, a
# measurement).  It is animation, not analysis of the picture.
import camera
import ui
from time import ticks_ms, ticks_diff

# HDMI input when a source is connected, else whatever camera there is
# (on QEMU: the driver's test pattern, marked NO SIGNAL on the picture).
if camera.hdmi_connected():
    cap = camera.open_hdmi()
    source = 'HDMI input'
else:
    cap = camera.VideoCapture(0).open()
    source = 'camera'

# `full=on`: the picture is the whole screen (bars only where the input's
# shape differs from the screen's); nothing else of the window is drawn.
# ESC closes.
DOC = '''
window "Live input with overlay"
  camera #cam src=live full=on
'''
app = ui.load(DOC)

start = ticks_ms()
last = [start - 1000]
tick = [0]


def shapes(t_ms):
    out = []
    # Thirds and a centre cross.
    for p in (333, 667):
        out.append(('line', p, 0, p, 1000, '#ffffff', 1))
        out.append(('line', 0, p, 1000, p, '#ffffff', 1))
    out.append(('line', 470, 500, 530, 500, '#ffcc00', 3))
    out.append(('line', 500, 450, 500, 550, '#ffcc00', 3))
    # A box that walks across the picture and back.
    span = 700
    step = (t_ms // 12) % (2 * span)
    x = 50 + (step if step < span else 2 * span - step)
    y = 300 + (t_ms // 40) % 200
    out.append(('rect', x, y, 200, 250, '#ff8800', 4))
    out.append(('fill', x, y - 60, 200, 55, '#000000', 60))
    out.append(('text', x + 10, y - 55, 'box %d' % (x // 10), '#ff8800', 2))
    out.append(('fill', 0, 930, 1000, 70, '#000000', 55))
    out.append(('text', 15, 945,
                '%s   %d s   update %d   ESC closes'
                % (source, t_ms // 1000, tick[0]),
                '#ffffff', 2))
    return out


def update():
    # Ten updates a second are plenty for a drawing; the picture itself
    # runs at the input's rate without this script.
    now = ticks_ms()
    if ticks_diff(now, last[0]) < 100:
        return
    last[0] = now
    tick[0] += 1
    app.overlay('cam', shapes(ticks_diff(now, start)))


app.idle(update)
try:
    app.run()
finally:
    cap.release()
