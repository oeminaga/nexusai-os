# `pdf` — text of a PDF file

- **Source:** `micropython_port/pdf.py`
- **Import:** `import pdf`
- **Native FFI:** `_pdf` (`src/kernel/pdf_ffi.rs`, parser `src/kernel/pdf_text.rs`)
- **Category:** Data

## Overview

Reads the text of a PDF file, page by page or whole. The script must be allowed
to read the file, as with `open()`. A `pdf.py` in the app's own folder or in
`/packages` is imported instead of this one.

Words inside pictures are not read (there is no OCR). A page with `images > 0`
and hardly any text is most likely a scan.

## Functions

| Call | Returns | Notes |
|---|---|---|
| `open(source, layout=False)` | `Document` | `source` is a path, or the file as bytes, bytearray or memoryview |
| `text(source, layout=False)` | str | All pages in one call |

`layout=True` places the text by its position on the page. Use it for tables;
without it the text comes in the order the file draws it.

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
| `cut` | True when the page has more text than the reader takes |
| `error` | `None`, or why the page could not be read (`text` is then empty) |

## Errors

| Exception | When |
|---|---|
| `ValueError` | Not a PDF, encrypted, damaged, too complex, or over 32 MiB |
| `OSError` | The file is missing or may not be read |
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
```
