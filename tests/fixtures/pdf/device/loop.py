# test-pdf: Ctrl-C ends the parser.
import pdf

b = open('/var/pdf/Demo Sheet.pdf', 'rb').read()
print('GO')
while True:
    pdf.text(b)
