# `pdf` — text, tables and figures of a PDF file

- **Source:** `micropython_port/pdf.py`
- **Import:** `import pdf`
- **Native FFI:** `_pdf` (`src/kernel/pdf_ffi.rs`, parser `src/kernel/pdf_text.rs`)
- **Category:** Data

## Overview

Reads the text, tables and figures of a PDF file, page by page or whole. The
script must be allowed to read the file, as with `open()`. A `pdf.py` in the app's own folder or in
`/packages` is imported instead of this one.

Words inside pictures are not read (there is no OCR). A page with `images > 0`
and hardly any text is most likely a scan.

## Functions

| Call | Returns | Notes |
|---|---|---|
| `open(source, layout=False)` | `Document` | `source` is a path, an `https://` address, or the file as bytes, bytearray or memoryview |
| `text(source, layout=False)` | str | All pages in one call |
| `fetch(url)` | bytes | Downloads a PDF file, for example to save it |

`layout=True` places the text by its position on the page; without it the text
comes in the order the file draws it.

An address opens under these rules, else `OSError` says why:

- `https://` only, at most 16 MiB. A redirect is not followed.
- The script needs the right `NetworkOut`, and the server must be on the outbound
  allow-list, or the exact address must stand in the line a person typed to
  start the script.
- The server must be trusted (`server-pin`) and, on a default image, offer
  post-quantum TLS 1.3. Most public web servers do not yet: copy such a file to
  the device instead.

## Document

| Member | Meaning |
|---|---|
| `len(doc)` | Number of pages |
| `title` | Title in the file, or `None` |
| `doc[i]` | Page `i`, from 0; `doc[-1]` is the last one |
| `for page in doc` | All pages in order |
| `pages(first=1, last=None)` | A range of pages, counted from 1 |
| `text(first=1, last=None)` | Text of that range; `ValueError` when a page cannot be read |

## Page

| Member | Meaning |
|---|---|
| `number` | Page number, from 1 |
| `text` | The text |
| `images` | Pictures drawn on the page |
| `unmapped` | Symbols whose font names no character; shown as U+FFFD |
| `cut` | True when the page holds more than the reader takes |
| `error` | `None`, or why the page could not be read (`text` is then empty) |
| `tables()` | List of `Table` |
| `figures()` | List of `Figure` |
| `picture()` | The whole page as a `Picture` |

## Table

| Member | Meaning |
|---|---|
| `rows` | Lists of cells (str), all of the same length. A cell over several rows or columns stands in its first one, the others are empty |
| `caption` | The caption beside it, or empty |
| `ruled` | True when lines on the page mark its columns. **False = the columns are a guess** from the position of the words: check it |
| `area` | Left, bottom, right, top in points from the lower left corner |

A table over two pages comes as two tables.

## Figure

| Member | Meaning |
|---|---|
| `number` | From 1 on its page |
| `caption`, `area` | As for a table |
| `words` | The words in it that are text in the file |
| `picture()` | The figure as a `Picture` |
| `save(path)` | Writes that picture to a file and returns it |

## Picture

| Member | Meaning |
|---|---|
| `kind` | `'png'`, or `'jpg'` when the figure is one photo of the file, handed out unchanged |
| `width`, `height` | Pixels |
| `data` | The bytes of the picture file |
| `missing` | Pieces that are not in the picture: images in JPEG 2000, JBIG2 or fax format, damaged ones, color shadings. A page with more on it than the reader takes adds one |
| `save(path)` | Writes `data` to a file |

Letters in a drawn figure have the font of the device, not the one of the
file, and areas filled with a pattern are plain grey.

## Errors

| Exception | When |
|---|---|
| `ValueError` | Not a PDF, encrypted, damaged, too complex, or over 32 MiB |
| `OSError` | The file is missing or may not be read; an address cannot be opened |
| `IndexError` | No such page |
| `MemoryError` | Not enough free memory |

## Example

```python
import pdf

doc = pdf.open('/var/docs/sheet.pdf', layout=True)
print(doc.title, len(doc), 'pages')
for page in doc:
    if page.images and len(page.text) < 200:
        print('page', page.number, 'may be a scan')
    elif 'NPU' in page.text:
        print('page', page.number, 'names the NPU')
    for table in page.tables():
        print(table.caption, '' if table.ruled else '(columns guessed)')
        for row in table.rows:
            print(row)
    for figure in page.figures():
        figure.save('/sandbox/me/p%d-%d.png' % (page.number, figure.number))
```
