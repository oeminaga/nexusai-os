# `lxml` — lightweight XML element tree library (CPython lxml subset)

- **Source:** `micropython_port/lxml.py`
- **Import:** `import lxml`
- **Native FFI:** none — pure Python
- **Category:** Data

## Overview

A pure-Python, dependency-free subset of the CPython `lxml` API for the
MicroPython VM on NexusAI OS. It provides the `etree` namespace
(`Element`, `SubElement`, `fromstring`, `tostring`, `parse`, `XML`,
`XMLID`, `QName`, `ElementTree`, `Comment`, `ProcessingInstruction`),
plus minimal `objectify` and `html` sub-namespaces that reuse the same
in-memory tree. The file header notes it is written under MicroPython
constraints (`MICROPY_FLOAT_IMPL_FLOAT`, no `@property`, no `set()`, no
`collections`) and works around them by binding builtins to private
aliases (`_bstr`, `_blen`, …). There is no XPath — `find`/`findall` match
simple child tag names only, and the parser is a minimal hand-written
tokenizer with no DTD/namespace resolution. File I/O is unavailable on
bare metal: `parse`/`ElementTree.write` accept strings only and raise
`NotImplementedError` otherwise.

## Constants and module variables

| Name | Value / Type | Meaning |
|---|---|---|
| `etree` | `_Etree` instance | Sub-namespace mirroring the `etree` API; `lxml.etree.Element(...)` works as in CPython |
| `objectify` | `_Objectify` instance | Minimal stub sub-namespace (`fromstring`, `Element`, `ObjectPath`) |
| `html` | `_Html` instance | Minimal HTML sub-namespace reusing the etree parser (`fromstring`, `tostring`, `fragment_fromstring`) |

## Functions

### `Element(tag, attrib=None, **extra)`
- **Signature:** `Element(tag, attrib=None, **extra)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `tag` | str / convertible | — | Element tag name; coerced via `str()` |
  | `attrib` | dict | `None` | Attribute dict; merged with `**extra` |
  | `**extra` | str | — | Extra keyword attributes merged into `attrib` |

- **Returns:** new `_Element` instance
- **Errors:** none (coercion errors propagate from `str()`)
- Note: CPython-compatible factory; unlike CPython's keyword-only
  attributes, extra keywords are accepted positionally via `**extra`.

### `SubElement(parent, tag, attrib=None, **extra)`
- **Signature:** `SubElement(parent, tag, attrib=None, **extra)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `parent` | `_Element` | — | Parent element; the child is appended to it |
  | `tag` | str / convertible | — | Child tag name |
  | `attrib` | dict | `None` | Attribute dict; merged with `**extra` |
  | `**extra` | str | — | Extra keyword attributes |

- **Returns:** the new `_Element` child (already appended to `parent`)
- **Errors:** none

### `Comment(text="")`
- **Signature:** `Comment(text="")`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | str | `""` | Comment body; stored as the element's `text` |

- **Returns:** `_Element` with the synthetic tag `'!--comment--'`
- **Errors:** none
- Note: placeholder tag, not a real XML comment node; serialization is
  not comment-aware.

### `ProcessingInstruction(target, text=None)`
- **Signature:** `ProcessingInstruction(target, text=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `target` | str / convertible | — | PI target; prefixed with `'?'` to form the tag |
  | `text` | str | `None` | PI body; stored as the element's `text` |

- **Returns:** `_Element` with tag `'?<target>'`
- **Errors:** none
- Note: placeholder representation, same caveat as `Comment`.

### `tostring(el, encoding='unicode', xml_declaration=False, pretty_print=False, indent=None)`
- **Signature:** `tostring(el, encoding='unicode', xml_declaration=False, pretty_print=False, indent=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `el` | `_Element` | — | Root element to serialize |
  | `encoding` | str | `'unicode'` | `'unicode'` returns a str; `'utf-8'`/`'UTF-8'` returns UTF-8 bytes; any other value returns the str unchanged |
  | `xml_declaration` | bool | `False` | Prepend `<?xml version="1.0" encoding="UTF-8"?>` |
  | `pretty_print` | bool | `False` | Pretty-print with 2-space indentation |
  | `indent` | str | `None` | Custom indent string; overrides the `pretty_print` default when truthy |

- **Returns:** `str` (or `bytes` when `encoding='utf-8'`) containing the serialized XML
- **Errors:** none
- Note: escapes `& < >` in text and additionally `"` `'` in attribute
  values. Unknown encodings silently fall through to a str return.

### `fromstring(text)`
- **Signature:** `fromstring(text)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | str / convertible | — | XML document text; coerced via `str()` |

- **Returns:** root `_Element`, or `None` if the document contains no element
- **Errors:** none — the parser is forgiving by design
- Note: minimal tokenizer (`_tokenize`); text tokens are whitespace-
  stripped; interleaved text after a child becomes that child's `tail`.
  Comments are skipped, `<?...?>` declarations are skipped. Malformed
  input (unbalanced tags, unclosed quotes) is not detected — `close`
  tokens silently pop the stack.

### `XML(text)`
- **Signature:** `XML(text)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | str | — | XML document text |

- **Returns:** root `_Element` (alias of `fromstring`)
- **Errors:** same as `fromstring`

### `XMLID(text)`
- **Signature:** `XMLID(text)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `text` | str | — | XML document text |

- **Returns:** tuple `(root, ids)` — the root `_Element` and a dict
  mapping every element's `id` attribute value to the element
- **Errors:** none

### `parse(source)`
- **Signature:** `parse(source)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `source` | str | — | XML document text (file paths/objects not supported) |

- **Returns:** `_ElementTree` wrapping the parsed root
- **Errors:** raises `NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")` if `source` is not a `str`
- Note: file I/O is unavailable on bare metal; strings only.

### `QName(tag, namespace=None)`
- **Signature:** `QName(tag, namespace=None)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `tag` | str / convertible | — | Local tag name |
  | `namespace` | str / convertible | `None` | Namespace URI |

- **Returns:** `'{' + namespace + '}' + tag` when `namespace` is truthy, else `str(tag)`
- **Errors:** none
- Note: returns a plain string, not a QName object as in CPython lxml.

### `register_namespace(prefix, uri)`
- **Signature:** `register_namespace(prefix, uri)`
- **Parameters:**

  | Name | Type | Default | Description |
  |---|---|---|---|
  | `prefix` | str | — | Namespace prefix |
  | `uri` | str | — | Namespace URI |

- **Returns:** `None`
- **Errors:** none
- **STUB:** body is `pass` — the namespace registry is not implemented
  (comment: "namespace registry not needed for bare-metal use").

## Classes

### `_Element`
Element node of the in-memory XML tree. (Name is underscore-prefixed in
the source but it is the concrete type every public factory returns and
operates on, so its public interface is documented here.)

Constructor: `_Element(tag, attrib=None, text=None, tail=None)`

| Name | Type | Default | Description |
|---|---|---|---|
| `tag` | str / convertible | — | Tag name; coerced via `str()` |
| `attrib` | dict | `None` | Attribute dict (copied via `dict()` if given) |
| `text` | str / None | `None` | Text content before the first child |
| `tail` | str / None | `None` | Text content after the element's closing tag |

Public attributes: `tag`, `attrib`, `text`, `tail`.

#### `append(child)`
- **Signature:** `append(child)`
- **Parameters:** `child` (`_Element`) — element to append as last child
- **Returns:** `None`
- **Errors:** none

#### `remove(child)`
- **Signature:** `remove(child)`
- **Parameters:** `child` (`_Element`) — existing child to remove
- **Returns:** `None`
- **Errors:** propagates `list.remove` `ValueError` if `child` is not present

#### `insert(index, child)`
- **Signature:** `insert(index, child)`
- **Parameters:** `index` (int) — position in the child list; `child` (`_Element`) — element to insert
- **Returns:** `None`
- **Errors:** none

#### `__len__()`
- **Signature:** `len(el)` / `el.__len__()`
- **Returns:** number of child elements (int)
- **Errors:** none

#### `__iter__()`
- **Signature:** `iter(el)` / `for child in el`
- **Returns:** iterator over child elements
- **Errors:** none

#### `__getitem__(idx)`
- **Signature:** `el[idx]`
- **Parameters:** `idx` (int) — child index
- **Returns:** the `_Element` child at `idx`
- **Errors:** `IndexError` if out of range

#### `get(key, default=None)`
- **Signature:** `get(key, default=None)`
- **Parameters:** `key` (str) — attribute name; `default` — value returned when absent
- **Returns:** attribute value (`str`) or `default`
- **Errors:** none

#### `set(key, value)`
- **Signature:** `set(key, value)`
- **Parameters:** `key` (str) — attribute name; `value` (convertible) — stored as `str(value)`
- **Returns:** `None`
- **Errors:** none

#### `keys()`
- **Signature:** `keys()`
- **Returns:** `list` of attribute names
- **Errors:** none

#### `values()`
- **Signature:** `values()`
- **Returns:** `list` of attribute values
- **Errors:** none

#### `items()`
- **Signature:** `items()`
- **Returns:** `list` of `(name, value)` attribute tuples
- **Errors:** none

#### `find(path)`
- **Signature:** `find(path)`
- **Parameters:** `path` (str) — simple child tag name (no XPath)
- **Returns:** first matching child `_Element`, or `None`
- **Errors:** none
- Note: direct-children only; `'.'`/`'//'` paths are not supported.

#### `findall(path)`
- **Signature:** `findall(path)`
- **Parameters:** `path` (str) — simple child tag name
- **Returns:** `list` of all matching children (possibly empty)
- **Errors:** none

#### `findtext(path, default=None)`
- **Signature:** `findtext(path, default=None)`
- **Parameters:** `path` (str) — child tag name; `default` — returned if no match or the match has no text
- **Returns:** child's `text` if present and not `None`, else `default`
- **Errors:** none

#### `iter(tag=None)`
- **Signature:** `iter(tag=None)`
- **Parameters:** `tag` (str) — optional filter; only elements with this tag are yielded
- **Returns:** generator yielding `self` first (when `tag` is `None` or matches), then all descendants in document order
- **Errors:** none

#### `itertext()`
- **Signature:** `itertext()`
- **Returns:** generator yielding all text: `text`, each descendant's
  text recursively, then `tail`
- **Errors:** none

#### `__repr__()`
- **Signature:** `repr(el)`
- **Returns:** `"<Element 'tag' at 0x0>"` — the address is a literal
  placeholder, not the real pointer.
- **Errors:** none

### `_ElementTree`
Thin wrapper around a root `_Element` returned by `parse`.

Constructor: `_ElementTree(root)`

| Name | Type | Default | Description |
|---|---|---|---|
| `root` | `_Element` | — | Root element of the tree |

#### `getroot()`
- **Signature:** `getroot()`
- **Returns:** the root `_Element`
- **Errors:** none

#### `find(path)`
- **Signature:** `find(path)`
- **Parameters:** `path` (str) — simple child tag name
- **Returns:** delegates to `self._root.find(path)`; first match or `None`
- **Errors:** none

#### `findall(p)`
- **Signature:** `findall(p)`
- **Parameters:** `p` (str) — simple child tag name
- **Returns:** delegates to `self._root.findall(p)`; list of matches
- **Errors:** none

#### `write(f, encoding='unicode', xml_declaration=False, pretty_print=False)`
- **Signature:** `write(f, encoding='unicode', xml_declaration=False, pretty_print=False)`
- **Parameters:** `f` — file object (unused); `encoding`, `xml_declaration`, `pretty_print` — as in `tostring`
- **Returns:** never returns
- **Errors:** always raises `NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")`
- **STUB:** file output is not implemented on bare metal; serialize with
  `tostring` and write through other kernel storage APIs instead.

### `_Etree`
Sub-namespace object exposed as the module-level `etree` variable. Not
intended for direct construction; use `lxml.etree`.

Constructor: takes no arguments.

Public attributes (each a bound copy of the corresponding module-level
function/class): `Element`, `SubElement`, `Comment`,
`ProcessingInstruction`, `tostring`, `fromstring`, `parse`, `XML`,
`XMLID`, `ElementTree` (the `_ElementTree` class), `QName`,
`register_namespace`. This mirrors the CPython usage
`lxml.etree.Element(...)`.

### `_Objectify`
Minimal stub sub-namespace exposed as the module-level `objectify`
variable. Not intended for direct construction.

Constructor: takes no arguments.

#### `fromstring(text)`
- **Signature:** `fromstring(text)`
- **Parameters:** `text` (str) — XML text
- **Returns:** root `_Element` (delegates to module-level `fromstring`)
- **Errors:** none
- Note: unlike CPython `lxml.objectify`, no attribute-type coercion is
  performed.

#### `Element(tag, **kw)`
- **Signature:** `Element(tag, **kw)`
- **Parameters:** `tag` — tag name; `**kw` — accepted but ignored
- **Returns:** module-level `Element(tag)` — attributes in `**kw` are dropped
- **Errors:** none
- **STUB / partial:** keyword attributes are silently discarded.

#### `ObjectPath(path)`
- **Signature:** `ObjectPath(path)`
- **Parameters:** `path` (str) — simple tag name
- **Returns:** a lambda taking an element and returning
  `el.findtext(path)`
- **Errors:** none
- Note: path is not compiled; only a single tag-name lookup, not the
  CPython dotted `ObjectPath` syntax.

### `_Html`
Minimal HTML sub-namespace exposed as the module-level `html` variable.
Reuses the etree parser for HTML fragments. Not intended for direct
construction.

Constructor: takes no arguments.

#### `fromstring(text)`
- **Signature:** `fromstring(text)`
- **Parameters:** `text` (str) — HTML/XML text
- **Returns:** root `_Element` (delegates to module-level `fromstring`)
- **Errors:** none
- Note: no HTML-specific parsing — the input must be well-formed enough
  for the XML tokenizer.

#### `tostring(el, encoding='unicode')`
- **Signature:** `tostring(el, encoding='unicode')`
- **Parameters:** `el` (`_Element`) — element to serialize; `encoding` — as in `tostring`
- **Returns:** serialized document (delegates to module-level `tostring` with `encoding` only)
- **Errors:** none

#### `fragment_fromstring(text)`
- **Signature:** `fragment_fromstring(text)`
- **Parameters:** `text` (str) — HTML fragment text
- **Returns:** root `_Element` with tag `'_root'` whose children are the
  parsed fragment nodes
- **Errors:** none
- Note: wraps the fragment in a synthetic `<_root>…</_root>` so
  multiple top-level nodes parse; the caller typically iterates
  `root` children.

## Example

```python
import lxml

root = lxml.etree.Element("device", id="op5b")
name = lxml.etree.SubElement(root, "name")
name.text = "Orange Pi 5B"
lxml.etree.SubElement(root, "net", iface="eth0")

print(lxml.etree.tostring(root, pretty_print=True))
# <?xml ... omitted; indented <device id="op5b"> tree

# Round-trip through the parser
tree = lxml.etree.parse('<device id="op5b"><name>NexusAI</name></device>')
r = tree.getroot()
print(r.findtext("name"))          # "NexusAI"
print(r.get("id"))                 # "op5b"

# Namespace helpers
tag = lxml.etree.QName("Patient", "http://hl7.org/fhir")
print(tag)                         # "{http://hl7.org/fhir}Patient"
```
