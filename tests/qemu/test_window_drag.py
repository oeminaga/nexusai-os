import sys
import gui

app = gui.App("Window Drag Test")

win = gui.Window(100, 100, 400, 300, "Test Window")
app.add(win)

btn = gui.Button(150, 200, 100, 40, "Click Me")
win.add(btn)

print("Starting app...")
def force_drag(_timer):
    # Simulate a left press on the title bar
    app._mx, app._my = 150, 110
    app._btns = 1 # Left button down
    print("Pressing at 150, 110...")
    # App loop does this internally, let's just let it run
    app._loop_step()
    print("Moved mouse to 160, 120...")
    app._mx, app._my = 160, 120
    app._loop_step()
    print(f"Window pos: {win.x}, {win.y}")
    sys.exit(0)

gui.set_timer(100, force_drag, False)

# Override App._loop_step for testing
def loop_step(self):
    now = gui.ticks_ms()
    moved = (self._mx != self._prev_mx or self._my != self._prev_my)
    lb = (self._btns & 1) != 0
    prev_lb = (self._prev_btns & 1) != 0

    left_press = lb and not prev_lb
    left_release = not lb and prev_lb

    if left_press:
        hit = self._hit_widget(self._mx, self._my)
        if hit:
            self._drag_wid = hit
            self._drag_ox = self._mx - hit.x
            self._drag_oy = self._my - hit.y
            print(f"Drag start on {hit.__class__.__name__}, ox={self._drag_ox}, oy={self._drag_oy}")
            if hasattr(hit, 'on_press'): hit.on_press(self._mx, self._my)
            if hasattr(hit, 'on_click'): hit.on_click(self._mx, self._my)

    if lb and moved and self._drag_wid:
        print(f"Dragging {self._drag_wid.__class__.__name__} to {self._mx}, {self._my}")
        if hasattr(self._drag_wid, 'on_drag'):
            self._drag_wid.on_drag(self._mx, self._my, self._drag_ox, self._drag_oy)

    self._prev_mx, self._prev_my, self._prev_btns = self._mx, self._my, self._btns

gui.App._loop_step = loop_step
app.run()
