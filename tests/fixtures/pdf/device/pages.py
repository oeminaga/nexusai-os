# test-pdf: the `pdf` module on the staged file.
import pdf

NAME = '/var/pdf/Demo Sheet.pdf'
d = pdf.open(NAME)
print('N', len(d), d.title, d[0].number, d[-1].number)
print('T', 'Quad Core' in d[0].text, d[1].images, d[0].unmapped, d[0].error)
print('I', [p.number for p in d], len(d.text()) > 50)
b = open(NAME, 'rb').read()
print('B', pdf.text(b) == d.text(), pdf.text(bytearray(b)) == d.text())
print('L', 'Cores      ' in pdf.text(NAME, layout=True))
