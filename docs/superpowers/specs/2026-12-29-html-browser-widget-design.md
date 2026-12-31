# HTML browser widget for Python apps - design (2026-12-29)

Status: approved by the owner 2026-12-29.

## Intent

The owner asked for a "URL browser UI component" in the device's Python GUI
toolkit that "shows the HTML page": the page drawn with its formatting, not
only its text. Which pages and which users was not said; this design assumes
pages an organisation controls (help pages, handbooks, an intranet), first of
all local files and servers somebody has set up on the device.

## Goals

- `gui.Browser`, a widget an app places like any other, with an address bar,
  back / forward / reload, a scroll bar and clickable links.
- The page is laid out and drawn by our own renderer in the kernel.
- Input is a URL, a local file, or HTML the app already holds.
- What cannot be loaded or shown is said, never silently left out.

## Non-goals (first version)

JavaScript; forms, logins, cookies; flexbox, grid, floats and positioned
boxes (their content is stacked as blocks); web fonts, SVG, WebP, GIF,
video; downloads; zoom; text selection; CSS animation; right-to-left layout.

## Must not happen

- A way around the outbound rules: every page, picture and stylesheet goes
  through the same check. The widget never adds an allow-list entry or a pin.
- A hostile page that crashes, hangs or exhausts the kernel.
- A page that passes itself off as the device: the address bar is drawn by
  the widget and a page cannot draw outside its own area.
- Page text, addresses or titles in a log beyond what outbound requests
  already record.

## Approaches

| | Gives | Costs |
|---|---|---|
| A. Own renderer in the kernel | Same limits as the PDF and Word readers; no foreign code | Simple CSS only; modern sites look plain |
| B. Port an engine (NetSurf, litehtml) | More CSS | Much third-party C/C++ in the kernel on untrusted input |
| C. Chromium on another computer | Every site, JavaScript | A server that is always on and sees every page |

The owner picked A.

## What the app sees

```python
import gui
app = gui.App()
b = gui.Browser(0, 0, 1000, 700, url='https://intranet.example/help')
app.add(b)
app.run()
```

- `Browser(x, y, w, h, url=None, bar=True, on_navigate=None, on_load=None,
  scale=0)`; `scale` = screen pixels for one of the page, 0 = by screen size
  (added while building: 16 px text cannot be read on a 4K screen);
  `bar=False` hides the address bar for a fixed help screen.
- `open(source)`: an `https://` address or a file path.
  `show(html, base=None)`: HTML as str or bytes; `base` resolves its links.
- `back()`, `forward()`, `reload()`; read-only `url`, `title`, `error`.
- `on_navigate(url)` is called before every move a user starts: link, address
  bar, back, forward, reload. Returning `False` keeps the page. This is how
  an app limits where its users go. The app's own `open()` does not ask it.
- `on_load(browser)` is called after a page is shown or has failed.
- Keys: arrows, Page Up / Down, Home / End scroll; Tab moves between links
  and past the last one on to the next widget (Shift-Tab the other way),
  Enter follows; Backspace goes back. `App` takes Tab for itself today, so
  it first asks the focused widget (a class default keeps all others as is). Mouse and touch: click, drag, scroll bar.
- A failure is a plain page in the widget with the reason `pdf_fetch.rs`
  already words ("not on the outbound allow-list", ...) and a reload button.

## What is drawn

- **HTML:** headings, paragraphs, inline bold / italic / underline / code,
  links, lists, `pre`, `blockquote`, `hr`, tables with column and row spans,
  `img` (its `alt` text when it cannot be shown), `hidden`. Form fields are
  drawn disabled.
- **CSS:** `<style>`, `style=` and `<link rel=stylesheet>`. Selectors: type,
  class, id, `*`, lists, descendant and child; normal specificity and
  `!important`. Properties: colour, background colour, font size / weight /
  style / family (mono or not), text align and decoration, line height,
  white-space, margin, padding, border, width, max-width, `display`
  (`none`, `block`, `inline`, `inline-block`; table values only on real table
  elements, other elements with them are stacked as blocks), list style.
  Units: px, em, rem, %, pt. `@media` is taken for `screen` and simple
  min/max widths; everything unknown is ignored.
- **Pictures:** baseline JPEG (existing decoder, damaged files refused) and
  PNG (new decoder on the existing `inflate.rs`). At most 16 megapixels each.
- **Fonts:** the installed UI font packs, in the sizes they hold, else the
  builtin font. The packs hold only line heights 16, 32, 48, 64 and 96 px, so
  other sizes are made by scaling the next larger one down; without that,
  most headings would look like body text. Italic is drawn slanted.
- **`#section` links** scroll within the page and do not load it again.

## Parts

1. `html_page.rs`, pure leaf with children for the tree, CSS, layout and
   paint. Reuses `doc_markup.rs` for tags, entities and character sets.
   Input: HTML, stylesheets, picture sizes and a viewport width. Output: a
   list of boxes with positions, link areas and the resources still wanted.
   Fonts come in through a trait, so host tests need no display.
2. `png_dec.rs`, pure leaf: all standard colour types and depths, alpha,
   checksums; interlaced files are refused and show their `alt` text.
3. `html_ffi.rs`, glue in the pattern of `pdf_ffi.rs` (no Python object made
   and no exception raised under Rust frames; `tick` for Ctrl-C and the
   watchdog). Laid-out pages are kept in the kernel behind numbered handles
   with a generation, at most 4, all dropped when the interpreter is reset.
   A scroll step paints the visible part into a buffer and hands it over
   with `vga::write_rows`; it does not lay the page out again.
4. `gui.Browser` in `gui.py`: address bar, history, focus, scroll bar, loading order.

## History

32 entries with address and scroll position. Back uses a kept layout when it
is still there (the last 4 pages), else loads the page again. A `show()` page
has no address: it can be gone back to only while its layout is kept, and its
HTML is not stored elsewhere. All of it is in memory only.

## Loading

- The page, then its stylesheets, then the first picture of it. The text is
  shown as soon as the stylesheets are in; pictures follow one at a time
  between GUI frames, with their space marked until then.
- The HTTPS client blocks. During one request the window does not react;
  the client's own time limits (10 s and 30 s) bound it, and Ctrl-C at the
  console stops it. The widget says "Loading" before each request. Between
  two requests the window works: the reload button is a stop button then, and
  another move ends the loading too (Escape closes the app, as everywhere).
  After one failed connection nothing more is asked of that server for this
  page, and pictures stop 60 s after the page came; the rest show `alt`. A
  non-blocking client is a separate project.
- Redirects are not followed, as today; the page says that it has moved, but
  not where to: the client hands over only status and body. For the same
  reason the character set comes from the page itself, not the HTTP header.
- Resources need `https://` or, for a local file, a path in or below that
  file's folder, read with the script's own `open()` so the file rules
  apply. An `https://` page never loads a local file.
- `pdf_fetch::exchange` is the only way out (allow-list, `server-pin`).
  `NetworkOut` and the refusal while patient records are held are checked by
  its callers, so `html_ffi.rs` does both, as `pdf_ffi.rs` does.
- An address in the line a person typed at the console is allowed for that
  line, as for `doc.open`. That holds for exactly the typed address; its
  pictures, stylesheets and links need their servers on the allow-list.
- An address typed into the widget's own bar gets no extra right.

## Setting up a server

No rule changes. An Admin needs up to three steps, which the guide lists and
the error page names one at a time: the name on the allow-list; for a server
with a private address (the usual intranet case) also its address range; and
trust with `server-pin`. A default image also needs a server that offers
post-quantum TLS 1.3. Local files need none of this and are built first.

## Limits

HTML 4 MiB, stylesheets 1 MiB together, 64 pictures and 64 MiB of decoded
pixels per page, 50,000 elements, 64 levels deep, 10,000 CSS rules, page
height 200,000 px. Past a limit the page is cut and says so. All large
buffers use `try_reserve`; nothing recurses on page content.

## Tests and documents

- Host tests: tree, cascade, layout positions, link areas, PNG files made by
  a script in this repository, damaged input, every limit; pinned pictures
  by sha256. Fuzz targets `html_page` and `png_dec`.
- QEMU `make test-gui-browser`: a page with CSS and pictures from a host
  HTTPS server, screenshot checks, link, back, scroll, refused server,
  broken page, local file.
- `docs/python_api/gui.md`, `feature-usage.md`, AGENTS.md, an example app in
  `examples/nxtools/`.
- A board run stays open until someone does it; no speed is promised.

## Left to the builder

Module split, box data layout, build order after local files, the default stylesheet, how spans share
column widths, colours of the bar, the slant of italics.
