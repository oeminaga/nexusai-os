# hashlib - SHA-256 on the kernel's own implementation (`_crypto`).
#
# Only SHA-256: there is one crypto implementation on the device, and md5 /
# sha1 are not offered.  `new('md5')` raises ValueError.
import _crypto

algorithms_available = ('sha256',)
algorithms_guaranteed = ('sha256',)

_HEX = '0123456789abcdef'


class _Sha256:
    name = 'sha256'
    digest_size = 32
    block_size = 64

    def __init__(self, state):
        self._state = state

    def update(self, data):
        if isinstance(data, str):
            raise TypeError("make bytes of the text first: bytes(text, 'utf-8')")
        self._state.update(data)

    def digest(self):
        return self._state.digest()

    def hexdigest(self):
        return ''.join([_HEX[b >> 4] + _HEX[b & 15] for b in self.digest()])

    def copy(self):
        return _Sha256(self._state.copy())


def sha256(data=b''):
    h = _Sha256(_crypto.sha256_new())
    h.update(data)
    return h


def new(name, data=b''):
    if name.lower().replace('-', '') != 'sha256':
        raise ValueError('unsupported hash type ' + name + ' (sha256 only)')
    return sha256(data)
