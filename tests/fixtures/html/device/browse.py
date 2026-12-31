# test-gui-browser: a gui.Browser over the whole screen.  The first page is the
# line in /var/browse/start; every change is printed for the harness.
import gui

start = open('/var/browse/start').read().strip()
app = gui.App('Browse')
w, h = gui.screen_size()


def navigate(url):
    return 'forbidden' not in url


b = gui.Browser(0, 0, w, h, on_navigate=navigate, scale=1)
if start == 'show':
    b.show('<title>Shown</title><p>café <b>&lt;bold&gt;</b>')
elif start == 'hostile':
    b.show('<title>Deep</title>' + '<table><tr><td>' * 3000 + 'x' * 100000)
else:
    b.open(start)
app.add(b)
app.set_focus(b, show=True)
last = [None]


def look(t):
    now = (b.title, b.error, b._scroll, b._sel, b._job is None)
    if now != last[0]:
        last[0] = now
        print('B', now)
    return False


app.add_timer(gui.Timer(30, look))
app.run()
print('browse done')
