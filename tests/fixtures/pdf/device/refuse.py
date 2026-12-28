# test-pdf: what the `pdf` module refuses, and with which exception.
import pdf


def t(name, f):
    try:
        f()
        print(name, 'no error')
    except Exception as e:
        print(name, type(e).__name__, e)


t('R1', lambda: pdf.open(b'no pdf'))
t('R2', lambda: pdf.open(b''))
t('R3', lambda: pdf.open('/var/pdf/none.pdf'))
t('R4', lambda: pdf.open('/var/pdf/Demo Sheet.pdf')[2])
t('R5', lambda: pdf.open(7.5))
t('R6', lambda: pdf.open('/var/pdf/closed.pdf'))
print('after')
