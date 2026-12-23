# base64 - the RFC 4648 base64 functions of CPython's module, on `binascii`.
# No base32 / base85.
import binascii


def _raw(s):
    # str.encode does not exist in this port.
    return bytes(s, 'utf-8') if isinstance(s, str) else bytes(s)


def _swap(data, old, new):
    # MicroPython has no bytes.translate.
    out = bytearray(data)
    for i in range(len(out)):
        for k in range(len(old)):
            if out[i] == old[k]:
                out[i] = new[k]
                break
    return bytes(out)


def _altchars(altchars):
    alt = _raw(altchars)
    if len(alt) != 2:
        raise ValueError('altchars must be 2 characters')
    return alt


def b64encode(s, altchars=None):
    out = binascii.b2a_base64(s)[:-1]
    if altchars is not None:
        out = _swap(out, b'+/', _altchars(altchars))
    return out


def b64decode(s, altchars=None):
    s = _raw(s)
    if altchars is not None:
        s = _swap(s, _altchars(altchars), b'+/')
    return binascii.a2b_base64(s)


def standard_b64encode(s):
    return b64encode(s)


def standard_b64decode(s):
    return b64decode(s)


def urlsafe_b64encode(s):
    return b64encode(s, b'-_')


def urlsafe_b64decode(s):
    return b64decode(s, b'-_')
