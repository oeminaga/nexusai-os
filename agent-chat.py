import gui

app = gui.App("Label Updater")

pad  = gui.sc(24)
sw   = app._screen_w
sh   = app._screen_h

panel_w = gui.sc(400)
panel_h = gui.sc(160)
px = (sw - panel_w) // 2
py = (sh - panel_h) // 2

panel = gui.Panel(px, py, panel_w, panel_h, style='raised', bg=gui.WINDOW_BG)

lbl = gui.Label(
    px + gui.sc(12),
    py + gui.sc(14),
    "Enter text and press Update",
    fg=gui.COL_TEXT,
    scale=gui.ui_scale(),
    w=panel_w - gui.sc(24),
    align=gui.Label.ALIGN_CENTER,
)

field = gui.InputField(
    px + gui.sc(12),
    py + gui.sc(52),
    panel_w - gui.sc(24),
    gui.sc(36),
    placeholder="Type something...",
)

def on_update(_btn):
    lbl.text = field.text

btn = gui.Button(
    px + (panel_w - gui.sc(120)) // 2,
    py + gui.sc(104),
    gui.sc(120),
    gui.sc(36),
    "Update",
    callback=on_update,
)

app.add(panel)
app.add(lbl)
app.add(field)
app.add(btn)
app.run()
