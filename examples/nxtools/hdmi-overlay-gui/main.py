# hdmi-overlay-gui: the HDMI input, live, over the whole screen, with a
# drawing over it - written with the `gui` toolkit.
#
# `hdmi-overlay` is the same picture written with NXUI (`ui`).  Here a
# gui.LiveView widget shows the open camera; the kernel paints the shapes
# given to view.overlay() into every frame.  Positions are thousandths of
# the picture (0 = left / top, 1000 = right / bottom), so nothing depends
# on the screen mode or the input's resolution.
#
# The moving box is a stand-in for a result of your own (a detection, a
# measurement).  It is animation, not analysis of the picture.
import camera
import gui
from time import ticks_ms, ticks_diff

# HDMI input when a source is connected, else whatever camera there is
# (on QEMU: the driver's test pattern, marked NO SIGNAL on the picture).
if camera.hdmi_connected():
    cap = camera.open_hdmi()
    source = 'HDMI input'
else:
    cap = camera.VideoCapture(0).open()
    source = 'camera'

app = gui.App('Live input with overlay')
view = gui.LiveView()          # no size = the whole screen
app.add(view)

start = ticks_ms()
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


def update(timer):
    # Ten updates a second are plenty for a drawing; the picture itself
    # runs at the widget's own rate.
    tick[0] += 1
    view.overlay(shapes(ticks_diff(ticks_ms(), start)))


update(None)
app.add_timer(gui.Timer(100, update, repeat=True))
try:
    app.run()
finally:
    view.dispose()
    cap.release()
