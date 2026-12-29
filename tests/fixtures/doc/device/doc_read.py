# test-pdf: the `doc` module on the staged files.
import doc


def t(name, f):
    try:
        f()
        print(name, 'no error')
    except Exception as e:
        print(name, type(e).__name__, e)


w = doc.open('/var/pdf/Pump report.docx')
pics = [(p.kind, p.data[1:4] == b'PNG' and len(p.data) == p.size) for p in w.pictures()]
print('W', w.kind, w.title, len(w), w.tables()[0].rows[1], pics)
s = doc.open('/var/pdf/demo.pptx')
print('S', len(s), s[0].title, s[0].hidden, s[-1].hidden, len(s[1].tables))
raw = open('/var/pdf/demo.html', 'rb').read()
h = doc.open(bytearray(raw))
print('H', h.kind, h.title, h[0].tables[0].caption, h.pictures(), h.text() == doc.text('/var/pdf/demo.html'))
t('E1', lambda: doc.open(b'nothing'))
t('E2', lambda: s[2])
t('E3', lambda: doc.open('/var/pdf/none.docx'))
t('E4', lambda: doc.open('/var/pdf/Demo Sheet.pdf'))
t('E5', lambda: doc.open('/var/pdf/closed.pdf'))
print('end')
