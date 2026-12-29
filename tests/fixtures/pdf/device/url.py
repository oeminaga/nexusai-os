# test-pdf: what a script may open by address.  /var/pdf/url holds it.
import pdf

URL = open('/var/pdf/url').read().strip()
for u in (URL, 'http://10.0.2.2/x.pdf', 'https://nowhere.example/x.pdf'):
    try:
        d = pdf.open(u)
        print('U', len(d), d[0].tables()[0].rows[1])
    except OSError as e:
        print('U', type(e).__name__, e)
