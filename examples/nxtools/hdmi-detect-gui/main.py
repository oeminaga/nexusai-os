# hdmi-detect-gui: the HDMI input, live, over the whole screen, with the
# results of the background detector and segmenter drawn over it.
#
# The picture is the same fast path as `hdmi-overlay-gui` (a gui.LiveView
# the kernel shows by itself).  The models run in the kernel's detection
# service.  This app STARTS it with the two models beside this file
# (`cv2.detect_on`), reads the newest results ten times a second and turns
# them into overlay shapes; the detection ends with the app.  Run it with
#
#   hdmi-detect-gui
#
# A person can also start the detector at the local console and the app
# then only shows its results: `detect app hdmi-detect-gui` (arguments in
# the `detect.args` file beside this script), or by hand `camera hdmi`,
# `detect on ...`, `hdmi-detect-gui`, `detect off`.
#
# `source='view'` = analyse the picture this app shows (the HDMI input has
# one owner, so the detector takes the frames after the viewer).
# `run='core'` = the models run on a worker core and the picture never
# waits for them.
#
# THE MODELS BESIDE THIS FILE HAVE RANDOM WEIGHTS.  Their boxes and regions
# mean nothing; they only show that the pipeline runs.  Not a finding, not a
# diagnosis.  (tools/gen_standin_vision_models.py makes stand-ins of about
# 40 million parameters to rehearse a model of realistic size.)
import camera
import cv2
import gui
from time import ticks_ms, ticks_diff

if camera.hdmi_connected():
    cap = camera.open_hdmi()
    source = 'HDMI input'
else:
    cap = camera.VideoCapture(0).open()
    source = 'camera'

info = cap.info()
FW = info.get('cam_width', 0) or 1
FH = info.get('cam_height', 0) or 1

# The app's own models.  Nothing is started when a person's detection is
# already running (`detect app`, `detect on`).
HERE = '/sandbox/hdmi-detect-gui/'
start_note = None
if cv2.detect_status()['state'] == 'off':
    try:
        cv2.detect_on(HERE + 'det_tiny.nxg', source='view', run='core',
                      segmodel=HERE + 'seg_tiny.nxg')
    except (RuntimeError, ValueError) as e:
        # A text takes 64 bytes and the strip puts the source before it.
        start_note = str(e)[:50]

app = gui.App('Live input with detection')
view = gui.LiveView()          # no size = the whole screen
app.add(view)

# The overlay takes 64 shapes: the strip, the boxes, then the mask.
MAX_BOXES = 6
MAX_SHAPES = 61
BOX_COLORS = ('#ff8800', '#00d0ff', '#ff40c0', '#a0ff40')
SEG_COLORS = (None, '#00ff60', '#ffd000', '#ff3030')   # class 0 = background
GRID_W, GRID_H = 16, 9         # mask cells drawn (the map itself is 160x90)

start = ticks_ms()
last = {'det': 0, 'seg': 0, 'boxes': 0}


def mask_shapes(seg, room):
    """The class map as tinted cells: one cell per 10x10 map pixels, cells
    of one class in a row joined, the widest runs first when room is short.
    (The map covers the model's letterboxed input; for a 16:9 picture that
    is the picture itself.)"""
    cls = seg['classes']
    mw, mh = seg['w'], seg['h']
    runs = []
    for gy in range(GRID_H):
        row = (gy * mh // GRID_H + mh // (2 * GRID_H)) * mw
        gx = 0
        while gx < GRID_W:
            c = cls[row + gx * mw // GRID_W + mw // (2 * GRID_W)]
            x0 = gx
            gx += 1
            while (gx < GRID_W and
                   cls[row + gx * mw // GRID_W + mw // (2 * GRID_W)] == c):
                gx += 1
            if c and c < len(SEG_COLORS):
                runs.append((gx - x0, x0, gy, c))
    runs.sort(reverse=True)
    out = []
    for n, x0, gy, c in runs[:room]:
        out.append(('fill', x0 * 1000 // GRID_W, gy * 1000 // GRID_H,
                    min(1000, n * 1000 // GRID_W + 1), 1000 // GRID_H + 1,
                    SEG_COLORS[c], 28))
    return out


def shapes():
    out = []
    st = cv2.detect_status()
    det = cv2.detections()
    seg = cv2.segmentation()
    boxes = []
    if det is not None:
        last['det'] = det['seq']
        bs = sorted(det['boxes'], key=lambda b: -b[5])[:MAX_BOXES]
        last['boxes'] = len(det['boxes'])
        for i, (x, y, w, h, c, score) in enumerate(bs):
            col = BOX_COLORS[c % len(BOX_COLORS)]
            px, py = x * 1000 // FW, y * 1000 // FH
            pw, ph = max(8, w * 1000 // FW), max(8, h * 1000 // FH)
            boxes.append(('rect', px, py, pw, ph, col, 3))
            ly = py - 45 if py >= 45 else py + 4
            # The label stays whole at the right edge, and dark enough to
            # read over a bright picture.
            lx = min(px, 850)
            boxes.append(('fill', lx, ly, 150, 40, '#000000', 80))
            boxes.append(('text', lx + 6, ly + 4,
                          'class %d  %d%%' % (c, int(score * 100)), col, 2))
    else:
        last['boxes'] = 0      # no result = no count of an old one
    if seg is not None:
        last['seg'] = seg['seq']
        out += mask_shapes(seg, MAX_SHAPES - len(boxes) - 3)
    out += boxes

    # The strip: what the models are doing right now (a text takes at most
    # 64 bytes, so it is two of them).
    state = st['state']
    if state == 'running':
        if det is None and seg is None:
            note, col = 'AI RUNNING - no result under 500 ms', '#ffcc00'
        else:
            # No running number here (a result's age): the drawing
            # should change only when a result does.
            note, col = 'AI ON', '#60ff80'
    elif state == 'off':
        note, col = start_note or 'AI OFF', '#ff6060'
    else:
        note, col = 'AI PAUSED', '#ffcc00'
    out.append(('fill', 0, 900, 1000, 100, '#000000', 80))
    out.append(('text', 15, 910, '%s   %s' % (source, note), col, 2))
    out.append(('text', 15, 955,
                'analysed %d  boxes %d  STAND-IN MODEL - NOT A FINDING'
                % (st['detected'], last['boxes']), '#ffffff', 2))
    return out


shown = [None]


def update(timer):
    # Hand the kernel a drawing only when it differs from the one on
    # screen: an unchanged drawing costs the picture nothing.
    new = shapes()
    if new != shown[0]:
        shown[0] = new
        view.overlay(new)


update(None)
app.add_timer(gui.Timer(100, update, repeat=True))
try:
    app.run()
finally:
    cv2.detect_off()           # only what this app started
    view.dispose()
    cap.release()
