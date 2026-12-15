"""
test_lxml.py - NexusAI OS lxml module tests
Pure-Python XML/HTML parser and serializer; no file I/O.
"""
from lxml import etree

# ── Element creation ──────────────────────────────────────────────────────────
root = etree.Element('root')
assert root.tag == 'root'
assert len(root) == 0

child = etree.SubElement(root, 'child', attrib={'id': '1'})
child.text = 'hello'
assert len(root) == 1
assert root[0].tag == 'child'
assert root[0].text == 'hello'
assert root[0].get('id') == '1'

# ── Attribute operations ──────────────────────────────────────────────────────
child.set('class', 'item')
assert child.get('class') == 'item'
assert 'id'    in child.keys()
assert 'class' in child.keys()
assert '1'     in child.values()
pairs = dict(child.items())
assert pairs['id'] == '1'

# ── Multiple children / search ────────────────────────────────────────────────
c2 = etree.SubElement(root, 'child', attrib={'id': '2'})
c2.text = 'world'
c3 = etree.SubElement(root, 'other')
c3.text = 'extra'

assert len(root) == 3
found = root.find('child')
assert found is not None
assert found.get('id') == '1'   # first matching child

all_children = root.findall('child')
assert len(all_children) == 2

assert root.findtext('other') == 'extra'
assert root.findtext('missing', 'default') == 'default'

# ── iter / itertext ───────────────────────────────────────────────────────────
all_els = list(root.iter())
assert len(all_els) == 4   # root + 3 children

tags = [el.tag for el in root.iter('child')]
assert tags == ['child', 'child']

texts = list(root.itertext())
assert 'hello' in texts
assert 'world' in texts

# ── Serializer ────────────────────────────────────────────────────────────────
xml_bytes = etree.tostring(child)
xml_str = xml_bytes if isinstance(xml_bytes, str) else xml_bytes.decode('utf-8')
assert '<child' in xml_str
assert 'hello'  in xml_str

xml_pp = etree.tostring(root, pretty_print=True)
assert isinstance(xml_pp, (str, bytes))

# ── fromstring (parser) ───────────────────────────────────────────────────────
src = '<note id="42"><to>Alice</to><from>Bob</from><body>Hi!</body></note>'
doc = etree.fromstring(src)
assert doc.tag == 'note'
assert doc.get('id') == '42'

to_el = doc.find('to')
assert to_el is not None
assert to_el.text == 'Alice'

from_el = doc.find('from')
assert from_el.text == 'Bob'

body_el = doc.find('body')
assert body_el.text == 'Hi!'

# round-trip text collection
all_text = list(doc.itertext())
assert 'Alice' in all_text
assert 'Bob'   in all_text
assert 'Hi!'   in all_text

# ── Nested element ────────────────────────────────────────────────────────────
nested_src = '<a><b><c>deep</c></b></a>'
a = etree.fromstring(nested_src)
c = list(a.iter('c'))
assert len(c) == 1
assert c[0].text == 'deep'

# ── html / objectify sub-namespaces exist ─────────────────────────────────────
from lxml import html, objectify
assert hasattr(html,       'fromstring')
assert hasattr(objectify,  'fromstring')

print("PASS: test_lxml")
