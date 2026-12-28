"""pdf - the text of a PDF file.

    import pdf
    doc = pdf.open('/var/docs/sheet.pdf')     # a path, or the bytes of a file
    print(doc.title, len(doc))
    print(doc[0].text)                        # first page
    for page in doc:
        print(page.number, page.text)
    everything = pdf.text('/var/docs/sheet.pdf')

`layout=True` places the text by its position on the page: use it for tables.

Words inside pictures are not read (there is no OCR).  A page with
`images > 0` and hardly any text is most likely a scan.  Encrypted files and
files over 32 MiB raise ValueError.  The parser runs in the kernel
(src/kernel/pdf_text.rs); Ctrl-C stops it.
"""
import _pdf

MAX_FILE = 32 * 1024 * 1024
_open = open


class Page:
    """One page.  `error` is None, or why the page could not be read."""

    def __init__(self, number, row):
        text, self.images, self.unmapped, self.cut, self.error = row
        self.number = number    # from 1, as the console counts
        self.text = text

    def __repr__(self):
        return '<pdf page %d>' % self.number


class Document:
    def __init__(self, source, layout=False):
        if isinstance(source, str):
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
        return Page(i + 1, _pdf.read(self._data, i, 1, self.layout)[0])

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
                yield Page(at, row)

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


def text(source, layout=False):
    """All text of a file in one call."""
    return Document(source, layout).text()
