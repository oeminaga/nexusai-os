"""pdf - text, tables and figures of a PDF file.

    import pdf
    doc = pdf.open('/var/docs/sheet.pdf')     # a path, or the bytes of a file
    print(doc.title, len(doc))
    print(doc[0].text)                        # first page
    for page in doc:
        print(page.number, page.text)
    everything = pdf.text('/var/docs/sheet.pdf')

    doc = pdf.open('https://example.org/sheet.pdf')
    for table in doc[0].tables():
        print(table.caption, table.rows)      # rows of cells, all str
    for figure in doc[0].figures():
        figure.save('/sandbox/me/fig%d.png' % figure.number)

`layout=True` places the text by its position on the page.

A table without lines between its columns has `ruled` = False: its columns
are a guess.  An address opens only when its server is trusted and on the
outbound allow-list, else OSError; a download may have 16 MiB.

Words inside pictures are not read (there is no OCR).  A page with
`images > 0` and hardly any text is most likely a scan.  Encrypted files and
files over 32 MiB raise ValueError.  The parser runs in the kernel
(src/kernel/pdf_text.rs); Ctrl-C stops it.
"""
import _pdf

MAX_FILE = 32 * 1024 * 1024
_open = open


class Table:
    """`rows` = lists of cells (str); `area` = left, bottom, right, top in
    points; `ruled` False = columns by the position of the words, a guess."""

    def __init__(self, area, ruled, caption, rows):
        self.area = area
        self.ruled = ruled
        self.caption = caption
        self.rows = rows

    def __repr__(self):
        return '<pdf table %dx%d>' % (len(self.rows), len(self.rows[0]) if self.rows else 0)


class Picture:
    """`data` = the bytes of a file of `kind` 'png' or 'jpg'.  `missing` =
    pieces in a format that is not decoded."""

    def __init__(self, row):
        self.kind, self.width, self.height, self.missing, self.data = row

    def save(self, path):
        with _open(path, 'wb') as f:
            f.write(self.data)


class Figure:
    """`words` = the text in it that is text in the file."""

    def __init__(self, page, number, area, caption, words):
        self._page = page
        self.number = number    # from 1 on its page
        self.area = area
        self.caption = caption
        self.words = words

    def picture(self):
        return self._page._draw(self.number - 1)

    def save(self, path):
        picture = self.picture()
        picture.save(path)
        return picture

    def __repr__(self):
        return '<pdf figure %d of page %d>' % (self.number, self._page.number)


class Page:
    """One page.  `error` is None, or why the page could not be read."""

    def __init__(self, data, number, row):
        self._data = data
        text, self.images, self.unmapped, self.cut, self.error = row
        self.number = number    # from 1, as the console counts
        self.text = text

    def _parts(self, kind):
        # Records and fields of src/kernel/pdf_ffi.rs nexusai_pdf_parts.
        for record in _pdf.parts(self._data, self.number - 1).split('\x1e'):
            f = record.split('\x1f')
            if f[0] == 'C':
                self.cut = True     # the page draws more than was read
            elif f[0] == kind:
                yield tuple([float(v) for v in f[1:5]]), f[5:]

    def tables(self):
        out = []
        for area, f in self._parts('T'):
            wide = int(f[2])
            cells = f[3:]
            rows = [cells[i:i + wide] for i in range(0, len(cells), wide)]
            out.append(Table(area, f[0] == '1', f[1], rows))
        return out

    def figures(self):
        out = []
        for area, f in self._parts('F'):
            out.append(Figure(self, len(out) + 1, area, f[0], f[1]))
        return out

    def picture(self):
        """The whole page, drawn with the letters of this device."""
        return self._draw(-1)

    def _draw(self, figure):
        return Picture(_pdf.picture(self._data, self.number - 1, figure))

    def __repr__(self):
        return '<pdf page %d>' % self.number


class Document:
    def __init__(self, source, layout=False):
        if isinstance(source, str) and source[:8].lower().split('//')[0] in ('http:', 'https:'):
            source = _pdf.fetch(source)
        elif isinstance(source, str):
            with _open(source, 'rb') as f:
                source = f.read()
        elif not isinstance(source, bytes):
            source = bytes(source)      # a copy: the caller may change it
        if len(source) > MAX_FILE:
            raise ValueError('larger than 32 MiB')
        self._data = source
        self.layout = bool(layout)
        self._count, self.title = _pdf.info(source)

    def __len__(self):
        return self._count

    def __getitem__(self, i):
        """Page `i`, from 0; -1 is the last one."""
        if i < 0:
            i += self._count
        if not 0 <= i < self._count:
            raise IndexError('no such page')
        return Page(self._data, i + 1, _pdf.read(self._data, i, 1, self.layout)[0])

    def pages(self, first=1, last=None):
        """Pages `first` to `last`, counted from 1.  Reads several at a time."""
        if last is None or last > self._count:
            last = self._count
        if first < 1:
            raise ValueError('pages count from 1')
        at = first - 1
        while at < last:
            rows = _pdf.read(self._data, at, min(16, last - at), self.layout)
            for row in rows:
                at += 1
                yield Page(self._data, at, row)

    def __iter__(self):
        return self.pages()

    def text(self, first=1, last=None):
        """The text of these pages; ValueError when one cannot be read."""
        parts = []
        for page in self.pages(first, last):
            if page.error:
                raise ValueError('page %d: %s' % (page.number, page.error))
            parts.append(page.text)
        return '\n'.join(parts)


def open(source, layout=False):
    return Document(source, layout)


def fetch(url):
    """The bytes of the PDF file at an https:// address."""
    return _pdf.fetch(url)


def text(source, layout=False):
    """All text of a file in one call."""
    return Document(source, layout).text()
