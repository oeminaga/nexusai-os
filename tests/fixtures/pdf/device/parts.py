# test-pdf: tables and figures from the `pdf` module.
import binascii
import pdf

p = pdf.open('/var/pdf/parts.pdf')[0]
a, b = p.tables()
print('A', a.ruled, a.caption, a.rows, [round(v) for v in a.area])
print('G', b.ruled, b.rows)
f, = p.figures()
q = f.save('/sandbox/fig.png')
print('F', f, f.caption, q.kind, q.width, q.height, q.missing, open('/sandbox/fig.png', 'rb').read() == q.data)
print('PNG', binascii.hexlify(q.data).decode())
w = p.picture()
print('P', w.kind, w.width, w.height)
for i in range(30):
    p.picture()         # nothing is kept from one call to the next
for k in (7, -2):
    try:
        p._draw(k)
    except ValueError as e:
        print('E', e)
