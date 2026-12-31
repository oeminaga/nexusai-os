"""CPython checks of gui.Browser with a stand-in for the kernel's pages and for
the screen (2026-12-29).  The device side is `make test-gui-browser`."""
import importlib.util
import sys
import tempfile
import types
import unittest
from pathlib import Path

SRC = Path(__file__).resolve().parents[2] / "micropython_port" / "gui.py"
A, B = "https://a.example/one", "https://b.example/two"
clock = [0]


class Screen(types.ModuleType):
    """Takes every drawing call; remembers the words."""

    def __init__(self):
        super().__init__("_gui")
        self.words = []

    def draw_text(self, x, y, text, *rest):
        self.words.append(text)

    def screen_info(self):
        return 1000, 700

    def ticks_ms(self):
        return clock[0]

    def is_key_down(self, code):
        return False

    def __getattr__(self, name):
        if name in ("text_width", "keys_at_open") or name.startswith("__"):
            raise AttributeError(name)
        return lambda *a: 0


class Pages(types.ModuleType):
    """`_html` for pages written as `title|height|link,link|sheet,..|picture,..`"""

    def __init__(self):
        super().__init__("_html")
        self.reset()

    def reset(self):
        self.pages, self.next, self.asked, self.net = {}, 1, [], {}
        self.set, self.drawn = [], []

    def page(self, n):
        if n not in self.pages:
            raise ValueError("this page is no longer kept")
        return self.pages[n]

    def call(self, op, n, data, text, *k):
        if op == 0:
            f = (data.decode().replace("\ufeff", "").split("|") + [""] * 5)[:5]
            if data.startswith(b"<title>Not"):
                f = ["", "50", "#", "", ""]
            p = dict(title=f[0], height=int(f[1] or 100), base=text, text=data.decode(),
                     links=[x for x in f[2].split(",") if x], sheets=[x for x in f[3].split(",") if x],
                     pics=[x for x in f[4].split(",") if x])
            if p["title"] == "bad":
                raise OSError("this is not a page")
            self.pages[self.next] = p
            self.next += 1
            while len(self.pages) > 4:
                del self.pages[min(self.pages)]
            return self.next - 1, ""
        if op == 10:
            base, rel = text.split("\x1f")
            return (1, rel) if rel.startswith("https://") else (0, "")
        if op == 11:
            self.pages.pop(n, None)
            return 0, ""
        p = self.page(n)
        if op == 1:
            return int(p["title"] == "cut"), "%d\x1f%s" % (len(p["links"]), p["title"])
        if op == 2:
            rows = ["3\x1f%d\x1f%s\x1e" % x for x in enumerate(p["sheets"])]
            return 0, "".join(rows + ["4\x1f%d\x1f%s\x1e" % x for x in enumerate(p["pics"])])
        if op in (3, 4):
            self.set.append((op, k[0], bytes(data)))
            return int(bool(data)), ""
        if op == 5:
            return p["height"], ""
        if op == 6:
            self.drawn.append((p["title"], k[4], k[5]))
            return int(p["title"] == "slow"), ""
        if op == 7:
            return (k[1] // 10 + 1 if k[1] // 10 < len(p["links"]) else 0), ""
        if op == 8:
            to = p["links"][k[0]]
            if to.startswith("#"):
                to = p["base"] + to
            dead = to == "dead"
            return int(not dead), "%d\x1f8\x1f%s" % (k[0] * 10, "" if dead else to)
        if op == 9:
            return (301 if text == "part" else 0), ""
        raise AssertionError(op)

    def fetch(self, url, kind):
        self.asked.append(url)
        got = self.net.get(url, "the server answered 404")
        if isinstance(got, str):
            raise OSError(got)
        return got


pages, screen = Pages(), Screen()


def load_gui():
    sys.modules["_html"], sys.modules["_gui"] = pages, screen
    spec = importlib.util.spec_from_file_location("nx_gui_browser", SRC)
    mod = importlib.util.module_from_spec(spec)
    old, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec.loader.exec_module(mod)
    finally:
        sys.dont_write_bytecode = old
    mod.ticks_ms = lambda: clock[0]
    mod.ticks_diff = lambda a, b: a - b
    return mod


gui = load_gui()


class App:
    """As much of gui.App as the widget sees."""

    def __init__(self):
        self.timers, self.caps_lock = [], False

    def add_timer(self, t):
        self.timers.append(t)

    def invalidate_widget(self, w):
        pass


class Browsing(unittest.TestCase):
    def setUp(self):
        pages.reset()
        clock[0] = 0
        gui._current_app = self.app = App()
        self.news = []
        pages.net = {
            A: b"One|2000|" + (B + ",dead," + "#part").encode(),
            B: b"Two|900|" + A.encode(),
        }

    def new(self, *a, **k):
        k.setdefault("on_load", lambda b: self.news.append((b.url, b.error)))
        return gui.Browser(0, 0, 800, 600, *a, **k)

    def step(self, b):
        b.draw()
        clock[0] += 1
        for t in self.app.timers[:]:
            t._check(clock[0])
            if not t.active:
                self.app.timers.remove(t)

    def run_all(self, b):
        for _ in range(50):
            self.step(b)
            if b._job is None and not self.app.timers:
                b.draw()
                return
        self.fail("still loading")

    def ready(self, *a, **k):
        b = self.new(*a, **k)
        self.run_all(b)
        return b

    def tap(self, b, x, y):
        b.on_press(x, y)
        b.on_click(x, y)
        b.on_release(x, y)

    def link(self, b, n):
        x, y, _, _ = b._area
        self.tap(b, x + 5, y + n * 10 + 5 - b._scroll)

    def button(self, b, n):
        b.draw()
        self.tap(b, b._buttons[n][0] + 1, b.y + 10)

    def test_nothing_is_asked_before_loading_is_on_the_screen(self):
        b = self.new(A)
        self.assertEqual(pages.asked, [])
        screen.words.clear()
        b.draw()
        self.assertIn("Loading", screen.words)
        self.assertEqual(pages.asked, [])
        self.run_all(b)
        self.assertEqual((b.url, b.title, b.error, self.news), (A, "One", "", [(A, "")]))

    def test_history(self):
        b = self.ready(A)
        b._scroll_to(700)
        b._scroll_to(0)
        self.link(b, 0)
        self.run_all(b)
        self.assertEqual(b.title, "Two")
        b.back()
        self.run_all(b)
        self.assertEqual((b.title, b.url), ("One", A))
        b.forward()
        self.run_all(b)
        self.assertEqual(b.title, "Two")
        # Both were still kept: asked for once each.
        self.assertEqual(pages.asked, [A, B])
        # A new move from the middle drops what was ahead.
        b.back()
        b.open(A)
        self.run_all(b)
        b.forward()
        self.run_all(b)
        self.assertEqual((b.title, len(b._hist)), ("One", 2))

    def test_back_keeps_the_place_and_loads_what_is_gone(self):
        b = self.ready(A)
        b._scroll_to(500)
        b.open(B)
        self.run_all(b)
        pages.pages = {n: p for n, p in pages.pages.items() if p["title"] != "One"}
        b.back()
        self.run_all(b)
        self.assertEqual((b.title, b._scroll, pages.asked), ("One", 500, [A, B, A]))

    def test_history_is_bounded(self):
        b = self.new()
        for i in range(40):
            b.open(A if i % 2 else B)
            self.run_all(b)
        self.assertEqual((len(b._hist), b._at), (32, 31))
        self.assertLessEqual(len(pages.pages), 4)

    def test_a_section_is_not_loaded_again(self):
        b = self.ready(A)
        self.link(b, 2)
        self.assertEqual((b.url, b._scroll, pages.asked), (A + "#part", 300, [A]))
        b.back()
        self.run_all(b)
        self.assertEqual((b.url, b._scroll, pages.asked), (A, 0, [A]))

    def test_the_app_can_keep_its_users_in(self):
        asked = []

        def only_a(url):
            asked.append(url)
            return url == A

        b = self.ready(A, on_navigate=only_a)
        self.link(b, 0)
        self.assertIsNone(b._job)
        b._field.text = "b.example/two"
        b._typed(b._field)
        self.assertIsNone(b._job)
        self.assertEqual(asked, [B, B])
        # The app itself is not asked; its user on the way forward is.
        b.open(B)
        self.run_all(b)
        self.button(b, 0)
        self.run_all(b)
        self.assertEqual((b.title, asked[2:]), ("One", [A]))
        self.button(b, 1)
        self.run_all(b)
        self.assertEqual((b.title, asked[3:]), ("One", [B]))
        self.button(b, 2)
        self.run_all(b)
        self.assertEqual(asked[4:], [A])

    def test_a_broken_guard_lets_nobody_out(self):
        b = self.ready(A, on_navigate=lambda url: 1 // 0)
        self.link(b, 0)
        self.assertIsNone(b._job)

    def test_dead_link_and_typed_nonsense(self):
        b = self.ready(A)
        self.link(b, 1)
        screen.words.clear()
        b.draw()
        self.assertIn("This link cannot be opened here.", screen.words)
        for text in ("http://a.example/", "/etc/passwd", "file:///x"):
            b._field.text = text
            b._typed(b._field)
            self.assertIsNone(b._job, text)

    def test_failure_and_try_again(self):
        good = pages.net.pop(A)
        b = self.ready(A)
        self.assertEqual(b.error, "the server answered 404")
        self.assertEqual(self.news, [(A, "the server answered 404")])
        page = pages.page(b._page)["text"]
        self.assertIn("the server answered 404", page)
        pages.net[A] = good
        self.link(b, 0)
        self.run_all(b)
        self.assertEqual((b.error, b.title, len(b._hist)), ("", "One", 1))

    def test_an_address_cannot_write_into_the_page_of_a_failure(self):
        b = self.ready("https://x.example/<img src=y>")
        self.assertNotIn("<img", pages.page(b._page)["text"])

    def test_sheets_first_then_pictures(self):
        pages.net[A] = b"One|2000||https://a.example/s|https://a.example/p,https://a.example/q"
        pages.net["https://a.example/s"] = b"css"
        pages.net["https://a.example/q"] = b"png"
        b = self.new(A)
        self.run_all(b)
        self.assertEqual(pages.set, [(3, 0, b"css"), (4, 0, b""), (4, 1, b"png")])
        screen.words.clear()
        b.draw()
        self.assertTrue(any("not loaded: 1" in w for w in screen.words))

    def test_a_silent_server_is_asked_once(self):
        far = ["https://c.example/%d" % i for i in range(5)]
        pages.net.update({u: "no connection to the server" for u in far})
        pages.net[A] = ("One|2000|||" + ",".join(far)).encode()
        self.ready(A)
        self.assertEqual(pages.asked, [A, far[0]])
        self.assertEqual(len(pages.set), 5)

    def test_a_server_that_answers_is_asked_for_the_rest(self):
        pics = ["https://c.example/%d" % i for i in range(4)]
        pages.net.update({pics[0]: "the answer is too large",
                          pics[1]: "the answer was cut short",
                          pics[2]: "the server answered 404", pics[3]: b"png"})
        pages.net[A] = ("One|2000|||" + ",".join(pics)).encode()
        b = self.ready(A)
        self.assertEqual(pages.asked, [A] + pics)
        self.assertEqual(b._status, "Pictures or stylesheets not loaded: 3")

    def test_on_load_can_open_another_page_after_back(self):
        far = "https://c.example/three"
        pages.net[far] = b"Three|100"
        b = self.ready(A)
        b.open(B)
        self.run_all(b)
        b.on_load = lambda x: x.open(far) if x.url == A else None
        b.back()
        self.run_all(b)
        self.assertEqual((b.title, b.url), ("Three", far))

    def test_a_section_ends_the_loading_of_another_page(self):
        b = self.ready(A)
        b.open(B)
        self.link(b, 2)
        self.run_all(b)
        self.assertEqual((b.title, b.url, pages.asked), ("One", A + "#part", [A]))
        self.assertEqual([e[0] for e in b._hist], [A, A + "#part"])

    def test_the_guard_may_close_the_widget(self):
        for link in (0, 2):
            b = self.ready(A)
            b.on_navigate = lambda url: b.dispose()
            self.link(b, link)
            self.assertEqual((b._job, b._hist), (None, []))

    def test_a_page_that_takes_too_long_to_draw_says_so(self):
        pages.net[A] = b"slow|2000"
        b = self.ready(A)
        self.assertIn("This page is too large: a part of it is missing.", screen.words)

    def test_no_picture_after_a_minute(self):
        pics = ["https://a.example/%d" % i for i in range(5)]
        pages.net.update({u: b"png" for u in pics})
        pages.net[A] = ("One|2000|||" + ",".join(pics)).encode()
        b = self.new(A)
        while pics[1] not in pages.asked:
            self.step(b)
        clock[0] += 61000
        self.run_all(b)
        self.assertEqual(pages.asked, [A] + pics[:2])

    def test_stop(self):
        pages.net[A] = b"One|2000||https://a.example/s|https://a.example/p"
        b = self.ready(B)
        b.open(A)
        b.stop()
        self.run_all(b)
        self.assertEqual((b.title, b._field.text, pages.asked), ("Two", B, [B]))
        # With the page there, it is shown without what is missing.
        b.open(A)
        while A not in pages.asked:
            self.step(b)
        self.button(b, 2)
        self.run_all(b)
        self.assertEqual((b.title, pages.asked), ("One", [B, A]))

    def test_another_move_ends_the_loading(self):
        pics = ["https://a.example/%d" % i for i in range(5)]
        pages.net[A] = ("One|2000|||" + ",".join(pics)).encode()
        b = self.new(A)
        while pics[0] not in pages.asked:
            self.step(b)
        b.open(B)
        self.run_all(b)
        self.assertEqual((b.title, pages.asked[-1], len(pages.asked)), ("Two", B, 3))

    def test_tab_goes_through_the_links_and_on(self):
        b = self.ready(A)
        b.focused = True
        seen = []
        while b.takes_tab(False):
            seen.append(b._sel)
        # Page (-2), address bar, the links that lead somewhere, next widget.
        self.assertEqual((seen, b._sel), ([-1, 0, 2], -2))
        self.assertFalse(b.takes_tab(True))
        b.takes_tab(False), b.takes_tab(False)
        b.draw()
        self.assertEqual(pages.drawn[-1], ("One", 0, 0))
        b.on_key(gui.KEY_ENTER, True)
        self.run_all(b)
        self.assertEqual(b.title, "Two")
        b.on_key(gui.KEY_BACKSPACE, True)
        self.run_all(b)
        self.assertEqual(b.title, "One")
        self.assertFalse(gui.Label(0, 0, "x").takes_tab(False))

    def test_no_bar(self):
        b = self.ready(A, bar=False)
        self.assertEqual(b._area[1], 0)
        self.assertTrue(b.takes_tab(False))
        self.assertEqual(b._sel, 0)

    def test_scrolling_stays_on_the_page(self):
        b = self.ready(B)
        most = 900 - b._area[3]
        for code, want in ((gui.KEY_END, most), (gui.KEY_PGDN, most), (gui.KEY_HOME, 0), (gui.KEY_UP, 0)):
            b.on_key(code, True)
            self.assertEqual(b._scroll, want)
        x, y, _, _ = b._area
        b.on_press(x + 5, y + 5)
        b.on_click(x + 5, y + 5)
        b.on_drag(x + 5, y - 60, 5, 5)
        b.on_release(x + 5, y + 5)
        # Moved by a link, not followed.
        self.assertEqual((b._scroll, b._job), (65, None))

    def test_shown_page(self):
        b = self.new()
        b.show("Mine|100|" + B)
        self.run_all(b)
        self.assertEqual((b.title, b.url), ("Mine", ""))
        b.reload()
        self.assertIsNone(b._job)
        self.link(b, 0)
        self.run_all(b)
        pages.pages = {b._page: pages.pages[b._page]}
        b.back()
        self.run_all(b)
        self.assertEqual(b.error, "This page is no longer kept.")

    def test_a_page_lost_while_shown_is_not_loaded_by_itself(self):
        b = self.ready(A)
        pages.pages.clear()
        screen.words.clear()
        b.draw()
        b.draw()
        self.assertIn("this page is no longer kept", screen.words)
        self.assertEqual((b._job, pages.asked), (None, [A]))

    def test_files(self):
        with tempfile.TemporaryDirectory() as d:
            (Path(d) / "h.html").write_text("Local|100")
            b = self.ready(d + "/h.html#part")
            self.assertEqual((b.title, b.error, b._place), ("Local", "", "#part"))
            b.open(d + "/none.html")
            self.run_all(b)
            self.assertEqual(b.error, "there is no such file")
            b.open("help.html")
            self.run_all(b)
            self.assertIn("full paths", b.error)

    def test_cut_page_says_so_and_dispose_closes(self):
        pages.net[A] = b"cut|100"
        b = self.ready(A)
        screen.words.clear()
        b.draw()
        self.assertTrue(any("too large" in w for w in screen.words))
        b.dispose()
        self.assertEqual(pages.pages, {})


if __name__ == "__main__":
    unittest.main()
