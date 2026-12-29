# `doc` — text, tables and pictures of HTML, Word and PowerPoint files

- **Source:** `micropython_port/doc.py`
- **Import:** `import doc`
- **Native FFI:** `_doc` (`src/kernel/doc_ffi.rs`, parser `src/kernel/doc_text.rs`)
- **Category:** Data

## Overview

Reads `.html`, `.docx` and `.pptx` files. The script must be allowed to read the
file, as with `open()`. A `doc.py` in the app's own folder or in `/packages` is
imported instead of this one. For PDF files use [`pdf`](pdf.md).

A presentation has one part for each slide; an HTML page and a Word file are one
part. What is read and what is left out is listed in
[feature-usage.md](../development/feature-usage.md).

## Functions

| Call | Returns | Notes |
|---|---|---|
| `open(source)` | `Document` | `source` is a path, an `https://` address, or the file as bytes, bytearray or memoryview |
| `text(source)` | str | All text in one call |
| `fetch(url)` | bytes | Downloads a file; the rules are those of [`pdf.fetch`](pdf.md) |

## Document

| Member | Meaning |
|---|---|
| `kind` | `'html'`, `'docx'` or `'pptx'` |
| `title` | Title in the file, or `None` |
| `len(d)`, `d[i]`, `for part in d` | The parts, from 0; `d[-1]` is the last one |
| `text()` | All text |
| `tables()` | List of `Table`, all parts |
| `pictures()` | List of `Picture`; empty for HTML, which only links to its pictures |

## Part

| Member | Meaning |
|---|---|
| `number` | From 1 |
| `title` | Title of the slide, else empty |
| `text` | The text; a table row is one line, `HR \| 50 \| 120` |
| `tables` | List of `Table` |
| `images` | Pictures shown in it |
| `objects` | Charts, diagrams and embedded objects: not read |
| `unmapped` | Symbols without a known character, shown as U+FFFD |
| `cut` | True when not all of it was read (over 4 MiB of text, 100,000 cells, or a damaged piece) |
| `hidden` | True for a slide the presentation skips |

## Table

| Member | Meaning |
|---|---|
| `rows` | Lists of cells (str), all of the same length. A cell over several rows or columns stands in its first one, the others are empty |
| `caption` | Caption of an HTML table, else empty |

## Picture

| Member | Meaning |
|---|---|
| `number` | From 1 in the file |
| `kind` | Ending of its name: `'png'`, `'jpeg'`, `'emf'`, ... |
| `size`, `data` | Size, and the bytes as they are in the file |
| `save(path)` | Writes `data` to a file |

## Errors

| Exception | When |
|---|---|
| `ValueError` | Another kind of file, an old `.doc` / `.ppt`, a password, damaged, or over 32 MiB |
| `OSError` | The file is missing or may not be read; an address cannot be opened |
| `IndexError` | No such part |
| `MemoryError` | Not enough free memory |

## Example

```python
import doc

talk = doc.open('/var/docs/training.pptx')
for slide in talk:
    print(slide.number, slide.title, '(hidden)' if slide.hidden else '')
    for table in slide.tables:
        for row in table.rows:
            print(row)
for picture in talk.pictures():
    picture.save('/sandbox/me/p%d.%s' % (picture.number, picture.kind))
```
