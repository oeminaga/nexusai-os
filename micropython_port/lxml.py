# lxml -- lightweight NexusAI OS stub for MicroPython bare-metal
# Provides: lxml.etree  (Element, SubElement, parse, tostring, fromstring)
# Constraints: MICROPY_FLOAT_IMPL_FLOAT, no @property, no set(), no collections

_bstr        = str
_blist       = list
_blen        = len
_brange      = range
_bisinstance = isinstance
_bdict       = dict
_border      = ord
_bchr        = chr

# ─── Element ──────────────────────────────────────────────────────────────────

class _Element:
    def __init__(self, tag, attrib=None, text=None, tail=None):
        self.tag      = _bstr(tag)
        self.attrib   = _bdict(attrib) if attrib else {}
        self.text     = text
        self.tail     = tail
        self._children = []

    # Child access
    def append(self, child):         self._children.append(child)
    def remove(self, child):         self._children.remove(child)
    def insert(self, index, child):  self._children.insert(index, child)
    def __len__(self):               return _blen(self._children)
    def __iter__(self):              return iter(self._children)
    def __getitem__(self, idx):      return self._children[idx]

    # Attribute access
    def get(self, key, default=None): return self.attrib.get(key, default)
    def set(self, key, value):        self.attrib[key] = _bstr(value)
    def keys(self):                   return _blist(self.attrib.keys())
    def values(self):                 return _blist(self.attrib.values())
    def items(self):                  return _blist(self.attrib.items())

    # Search
    def find(self, path):
        """Find first child matching tag (simple name only, no XPath)."""
        for child in self._children:
            if child.tag == path: return child
        return None

    def findall(self, path):
        return [c for c in self._children if c.tag == path]

    def findtext(self, path, default=None):
        child = self.find(path)
        if child is None: return default
        return child.text if child.text is not None else default

    def iter(self, tag=None):
        if tag is None or self.tag == tag:
            yield self
        for child in self._children:
            for el in child.iter(tag):
                yield el

    def itertext(self):
        if self.text:  yield self.text
        for child in self._children:
            for t in child.itertext():
                yield t
        if self.tail:  yield self.tail

    def __repr__(self):
        return "<Element '{}' at 0x0>".format(self.tag)


# ─── etree module helpers ─────────────────────────────────────────────────────

def Element(tag, attrib=None, **extra):
    a = _bdict(attrib) if attrib else {}
    a.update(extra)
    return _Element(tag, a)

def SubElement(parent, tag, attrib=None, **extra):
    child = Element(tag, attrib, **extra)
    parent.append(child)
    return child

def Comment(text=""):
    el = _Element("!--comment--")
    el.text = text
    return el

def ProcessingInstruction(target, text=None):
    el = _Element("?" + _bstr(target))
    el.text = text
    return el

# ─── Serializer (tostring) ────────────────────────────────────────────────────

def _escape(s, attr=False):
    out = []
    for ch in _bstr(s):
        if   ch == '&':  out.append('&amp;')
        elif ch == '<':  out.append('&lt;')
        elif ch == '>':  out.append('&gt;')
        elif attr and ch == '"': out.append('&quot;')
        elif attr and ch == "'": out.append('&apos;')
        else: out.append(ch)
    return ''.join(out)

def _indent_lines(el, indent, level):
    pad = indent * level
    parts = []
    # open tag
    attrs = ''
    for k, v in _blist(el.attrib.items()):
        attrs += ' {}="{}"'.format(k, _escape(v, attr=True))
    if not _blen(el._children) and not el.text:
        parts.append('{}<{}{}/>'.format(pad, el.tag, attrs))
    else:
        parts.append('{}<{}{}>'.format(pad, el.tag, attrs))
        if el.text:
            parts.append('{}{}{}'.format(pad + indent, _escape(el.text), ''))
        for child in el._children:
            parts.extend(_indent_lines(child, indent, level + 1))
        parts.append('{}</{}>'.format(pad, el.tag))
    if el.tail:
        parts.append(_escape(el.tail))
    return parts

def tostring(el, encoding='unicode', xml_declaration=False, pretty_print=False,
             indent=None):
    _indent = indent if indent else ('  ' if pretty_print else '')
    if pretty_print or indent:
        lines = _indent_lines(el, _indent, 0)
        body  = '\n'.join(lines)
    else:
        def _ser(e):
            attrs = ''.join(' {}="{}"'.format(k, _escape(v, attr=True))
                            for k, v in _blist(e.attrib.items()))
            if not _blen(e._children) and not e.text:
                s = '<{}{}/>'.format(e.tag, attrs)
            else:
                inner = ((_escape(e.text) if e.text else '') +
                         ''.join(_ser(c) for c in e._children))
                s = '<{}{}>{}</{}>'.format(e.tag, attrs, inner, e.tag)
            if e.tail: s += _escape(e.tail)
            return s
        body = _ser(el)
    if xml_declaration:
        body = '<?xml version="1.0" encoding="UTF-8"?>\n' + body
    if encoding == 'unicode':
        return body
    return body.encode('utf-8') if encoding in ('utf-8', 'UTF-8') else body

# ─── Parser (fromstring / parse) ─────────────────────────────────────────────

def _tokenize(text):
    """Minimal XML tokenizer. Returns list of (type, value) pairs.
    Types: 'open', 'close', 'self', 'text', 'decl', 'comment'."""
    tokens = []
    i = 0
    n = _blen(text)
    while i < n:
        if text[i] == '<':
            j = i + 1
            while j < n and text[j] != '>': j += 1
            raw = text[i+1:j]
            i = j + 1
            if raw.startswith('!--'):
                tokens.append(('comment', raw[3:]))
            elif raw.startswith('?'):
                tokens.append(('decl', raw))
            elif raw.startswith('/'):
                tokens.append(('close', raw[1:].strip()))
            elif raw.endswith('/'):
                tokens.append(('self', raw[:-1].strip()))
            else:
                tokens.append(('open', raw.strip()))
        else:
            j = i
            while j < n and text[j] != '<': j += 1
            tokens.append(('text', text[i:j]))
            i = j
    return tokens

def _parse_attrs(raw):
    """Parse 'tag k="v" k2="v2"' into (tag, {k: v})."""
    parts = raw.split()
    tag   = parts[0] if parts else ''
    attrs = {}
    i = 1
    while i < _blen(parts):
        chunk = parts[i]
        if '=' in chunk:
            k, _, v = chunk.partition('=')
            v = v.strip('"\'')
            attrs[k] = v
        i += 1
    return tag, attrs

def fromstring(text):
    tokens = _tokenize(_bstr(text))
    stack  = []
    root   = None
    for typ, val in tokens:
        if typ == 'open':
            tag, attrs = _parse_attrs(val)
            el = _Element(tag, attrs)
            if stack: stack[-1].append(el)
            else:     root = el
            stack.append(el)
        elif typ == 'close':
            if stack: stack.pop()
        elif typ == 'self':
            tag, attrs = _parse_attrs(val)
            el = _Element(tag, attrs)
            if stack: stack[-1].append(el)
            elif root is None: root = el
        elif typ == 'text':
            clean = val.strip()
            if clean and stack:
                if stack[-1].text is None:
                    stack[-1].text = clean
                else:
                    # tail text of last child, or add to existing text
                    if stack[-1]._children:
                        stack[-1]._children[-1].tail = (
                            (stack[-1]._children[-1].tail or '') + clean)
                    else:
                        stack[-1].text += clean
        elif typ == 'decl':
            pass  # skip <?xml ...?>
    return root

def XML(text):     return fromstring(text)
def XMLID(text):
    root = fromstring(text)
    ids  = {}
    for el in root.iter():
        eid = el.get('id')
        if eid: ids[eid] = el
    return (root, ids)

class _ElementTree:
    def __init__(self, root):
        self._root = root
    def getroot(self):     return self._root
    def find(self, path):  return self._root.find(path)
    def findall(self, p):  return self._root.findall(p)
    def write(self, f, encoding='unicode', xml_declaration=False,
              pretty_print=False):
        raise NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")

def parse(source):
    """Parse from string (file I/O not available on bare metal)."""
    if _bisinstance(source, _bstr):
        return _ElementTree(fromstring(source))
    raise NotImplementedError("File I/O unavailable on bare-metal NexusAI OS")

# ─── Namespace handling ───────────────────────────────────────────────────────

def QName(tag, namespace=None):
    if namespace:
        return '{' + _bstr(namespace) + '}' + _bstr(tag)
    return _bstr(tag)

def register_namespace(prefix, uri):
    pass  # namespace registry not needed for bare-metal use

# ─── etree sub-namespace (users do `import lxml; lxml.etree.Element(...)`) ───

class _Etree:
    Element              = staticmethod(Element)
    SubElement           = staticmethod(SubElement)
    Comment              = staticmethod(Comment)
    ProcessingInstruction= staticmethod(ProcessingInstruction)
    tostring             = staticmethod(tostring)
    fromstring           = staticmethod(fromstring)
    parse                = staticmethod(parse)
    XML                  = staticmethod(XML)
    XMLID                = staticmethod(XMLID)
    ElementTree          = _ElementTree
    QName                = staticmethod(QName)
    register_namespace   = staticmethod(register_namespace)

etree = _Etree()

# ─── objectify sub-namespace (minimal stub) ──────────────────────────────────

class _Objectify:
    def fromstring(self, text):
        return fromstring(text)
    def Element(self, tag, **kw):
        return Element(tag)
    def ObjectPath(self, path):
        return lambda el: el.findtext(path)

objectify = _Objectify()

# ─── html sub-namespace (reuse etree parser for HTML fragments) ──────────────

class _Html:
    def fromstring(self, text):
        return fromstring(text)
    def tostring(self, el, encoding='unicode'):
        return tostring(el, encoding=encoding)
    def fragment_fromstring(self, text):
        return fromstring('<_root>' + text + '</_root>')

html = _Html()
