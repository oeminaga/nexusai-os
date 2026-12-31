# help-browser: the help pages of an app or a ward on the display.
#
# START is the first page: a file on the device, or an https:// address of a
# server that is set up on it (docs/python_api/gui.md, "Browser").  People can
# go to pages in the same folder and nowhere else.
#
# The pages in help/ beside this file go to /sandbox/help-browser/help/.  An
# image that carries only this file shows the short page below instead.
import gui

START = '/sandbox/help-browser/help/index.html'

NO_PAGES = '''<title>No help pages yet</title>
<h1>No help pages yet</h1>
<p>Copy your pages to the folder <code>/sandbox/help-browser/help</code>.
The first one is <code>index.html</code>.</p>
<ul><li>Text, links, lists, tables, PNG and JPEG pictures and simple CSS work.
<li>JavaScript and forms do not.</ul>'''

FOLDER = START[:START.rfind('/') + 1]


def allowed(url):
    return url.startswith(FOLDER)


app = gui.App('Help')
w, h = gui.screen_size()
page = gui.Browser(0, 0, w, h, on_navigate=allowed)
try:
    if not START.startswith('https://'):
        open(START, 'rb').close()
    page.open(START)
except OSError:
    page.show(NO_PAGES)
app.add(page)
app.set_focus(page)
app.run()
