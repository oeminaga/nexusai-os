"""doc - text, tables and pictures of HTML, Word and PowerPoint files.

    import doc
    d = doc.open('/var/docs/plan.docx')       # a path, or the bytes of a file
    print(d.kind, d.title)                    # 'html', 'docx' or 'pptx'
    print(d.text())
    for table in d.tables():
        print(table.caption, table.rows)      # rows of cells, all str

    d = doc.open('/var/docs/talk.pptx')
    for slide in d:                           # one part for each slide
        print(slide.number, slide.title, slide.text)
    for picture in d.pictures():              # .docx and .pptx
        picture.save('/sandbox/me/p%d.%s' % (picture.number, picture.kind))

An HTML page and a Word file are one part.  An https:// address opens under
the rules of `pdf.open`: a trusted server on the outbound allow-list.

Charts and diagrams are counted (`objects`), not read.  Old .doc / .ppt files,
files with a password and files over 32 MiB raise ValueError.  The parser runs
in the kernel (src/kernel/doc_text.rs); Ctrl-C stops it.
"""
import _doc

MAX_FILE = 32 * 1024 * 1024
_open = open


class Table:
    """`rows` = lists of cells (str), all of the same length."""

    def __init__(self, caption, rows):
        self.caption = caption
        self.rows = rows

    def __repr__(self):
        return '<doc table %dx%d>' % (len(self.rows), len(self.rows[0]) if self.rows else 0)


class Picture:
    """A picture file inside the document, handed out unchanged."""

    def __init__(self, source, number, kind, size):
        self._source = source
        self.number = number    # from 1
        self.kind = kind        # 'png', 'jpeg', 'emf', ...
        self.size = size

    @property
    def data(self):
        return _doc.picture(self._source, self.number - 1)

    def save(self, path):
        data = self.data
        with _open(path, 'wb') as f:
            f.write(data)

    def __repr__(self):
        return '<doc picture %d %s>' % (self.number, self.kind)


class Part:
    """A slide, or the whole of a page or Word file."""

    def __init__(self, source, number):
        # Records and fields of src/kernel/doc_ffi.rs nexusai_doc_part.
        records = _doc.part(source, number - 1).split('\x1e')
        f = records[0].split('\x1f')
        self.number = number    # from 1, as the console counts
        self.images, self.objects, self.unmapped = int(f[1]), int(f[2]), int(f[3])
        self.cut = f[4] == '1'
        self.hidden = f[5] == '1'
        self.title = f[6]
        self.text = f[7]
        self.tables = []
        for r in records[1:]:
            f = r.split('\x1f')
            wide = int(f[2])
            cells = f[3:]
            self.tables.append(Table(f[1], [cells[i:i + wide] for i in range(0, len(cells), wide)]))

    def __repr__(self):
        return '<doc part %d>' % self.number


class Document:
    def __init__(self, source):
        if isinstance(source, str) and source[:8].lower().split('//')[0] in ('http:', 'https:'):
            source = _doc.fetch(source)
        elif isinstance(source, str):
            with _open(source, 'rb') as f:
                source = f.read()
        elif not isinstance(source, bytes):
            source = bytes(source)      # a copy: the caller may change it
        if len(source) > MAX_FILE:
            raise ValueError('larger than 32 MiB')
        self._data = source
        records = [r.split('\x1f') for r in _doc.info(source).split('\x1e')]
        self.kind = records[0][1]
        self._count = int(records[0][2])
        self.title = records[0][3] or None
        self._pictures = records[1:]

    def __len__(self):
        return self._count

    def __getitem__(self, i):
        """Part `i`, from 0; -1 is the last one."""
        if i < 0:
            i += self._count
        if not 0 <= i < self._count:
            raise IndexError('no such part')
        return Part(self._data, i + 1)

    def __iter__(self):
        for i in range(self._count):
            yield Part(self._data, i + 1)

    def text(self):
        """All text; ValueError when a slide cannot be read."""
        return '\n'.join([p.text for p in self])

    def tables(self):
        out = []
        for p in self:
            out.extend(p.tables)
        return out

    def pictures(self):
        """Picture files in a .docx or .pptx; an HTML page has none in it."""
        out = []
        for f in self._pictures:
            out.append(Picture(self._data, len(out) + 1, f[1], int(f[2])))
        return out


def open(source):
    return Document(source)


def fetch(url):
    """The bytes of the file at an https:// address."""
    return _doc.fetch(url)


def text(source):
    """All text of a file in one call."""
    return Document(source).text()
