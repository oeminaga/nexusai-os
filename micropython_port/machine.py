"""machine — I2C and SPI on the board's header buses (stock MicroPython subset).

    from machine import I2C, SPI
    i2c = I2C(1, freq=400_000)          # bus 'i2c1'; the operator must `bus enable i2c1`
    i2c.scan()                          # -> [0x48, ...] 7-bit addresses that ACK
    i2c.readfrom_mem(0x48, 0x00, 2)     # register read (repeated start)
    i2c.writeto_mem(0x48, 0x01, b'\\x60\\xa0')
    spi = SPI(4, baudrate=1_000_000, polarity=0, phase=0, cs=0)
    spi.write_readinto(b'\\x9f\\x00\\x00\\x00', buf)

Only `I2C` and `SPI` are provided (no `Pin`, `freq`, `reset`), so code that
needs more fails at import instead of pretending.  `cs=` is a NexusAI
extension: the controller's native chip-select line, asserted for the length
of one call (stock MicroPython drives CS with a `Pin`).  `bits` and
`firstbit` are accepted only at their defaults (8, MSB).

Errors raise OSError with stock errno values: ENODEV (19) no such bus, bus
not enabled, kernel-owned bus, or no ACK on the address; EIO (5) a data byte
was not ACKed; ETIMEDOUT (110); EBUSY (16); EPERM (1) the script may not use
a bus (sandbox capability, or the agent autonomy tier for agent-written
scripts: open/read need Staged, any write or SPI transfer needs Full).
Bad arguments raise ValueError.  Transfers are capped at 4096 bytes.

Bus objects hold no lock between calls; every call re-checks that the bus
is still enabled, so `bus disable` takes effect on the next call, and each
call carries the object's own freq / baudrate / mode / cs, so two objects on
one bus never borrow each other's settings.  Each bus open is written to
the audit log (HW_BUS_ACCESS); objects are valid for the script that opened
them (and for a background GUI app it started).
"""
import _machine

_MAX_XFER = 4096
# Same bounds as the kernel (hw_bus_policy I2C_MAX_HZ / SPI_MAX_HZ); checked
# here so a bad value is a ValueError before any call down.
_I2C_MAX_HZ = 1000000
_SPI_MAX_HZ = 100000000


def _bus_name(kind, id):
    if isinstance(id, int):
        if id < 0:
            raise ValueError('bad bus id')
        return '%s%d' % (kind, id)
    if isinstance(id, str):
        return id.lower()
    raise ValueError('bus id must be an int or a name')


def _check_len(n):
    if n < 0 or n > _MAX_XFER:
        raise ValueError('buffer too large (max %d bytes)' % _MAX_XFER)


def _memaddr(memaddr, addrsize):
    if addrsize == 8:
        if not 0 <= memaddr <= 0xFF:
            raise ValueError('memaddr out of range for addrsize=8')
        return bytes((memaddr,))
    if addrsize == 16:
        if not 0 <= memaddr <= 0xFFFF:
            raise ValueError('memaddr out of range for addrsize=16')
        return bytes(((memaddr >> 8) & 0xFF, memaddr & 0xFF))
    raise ValueError('addrsize must be 8 or 16')


def _addr(addr):
    if not 0 <= addr <= 0x7F:
        raise ValueError('I2C address must be 7-bit (0..0x7f)')
    return addr


def _stop(stop):
    if not stop:
        raise ValueError('stop=False is not supported')


class I2C:
    """I2C controller `id` ('i2c<id>') at `freq` Hz (max 1 MHz)."""

    def __init__(self, id, freq=400000):
        self._name = _bus_name('i2c', id)
        if not 0 < freq <= _I2C_MAX_HZ:
            raise ValueError('freq must be 1..%d Hz' % _I2C_MAX_HZ)
        self.freq = freq
        self._h = _machine.i2c_open(self._name, freq)

    def __repr__(self):
        return 'I2C(%s, freq=%d)' % (self._name, self.freq)

    def scan(self):
        return list(_machine.i2c_scan(self._h, self.freq))

    def readfrom(self, addr, nbytes, stop=True):
        _stop(stop)
        _check_len(nbytes)
        buf = bytearray(nbytes)
        if nbytes:
            _machine.i2c_xfer(self._h, self.freq, _addr(addr), None, buf)
        return bytes(buf)

    def readfrom_into(self, addr, buf, stop=True):
        _stop(stop)
        _check_len(len(buf))
        if len(buf):
            _machine.i2c_xfer(self._h, self.freq, _addr(addr), None, buf)

    def writeto(self, addr, buf, stop=True):
        _stop(stop)
        _check_len(len(buf))
        _machine.i2c_xfer(self._h, self.freq, _addr(addr), buf, None)
        return len(buf)

    def readfrom_mem(self, addr, memaddr, nbytes, addrsize=8):
        _check_len(nbytes)
        buf = bytearray(nbytes)
        if nbytes:
            _machine.i2c_xfer(self._h, self.freq, _addr(addr), _memaddr(memaddr, addrsize), buf)
        return bytes(buf)

    def readfrom_mem_into(self, addr, memaddr, buf, addrsize=8):
        _check_len(len(buf))
        if len(buf):
            _machine.i2c_xfer(self._h, self.freq, _addr(addr), _memaddr(memaddr, addrsize), buf)

    def writeto_mem(self, addr, memaddr, buf, addrsize=8):
        wr = _memaddr(memaddr, addrsize) + bytes(buf)
        _check_len(len(wr))
        _machine.i2c_xfer(self._h, self.freq, _addr(addr), wr, None)


class SPI:
    """SPI controller `id` ('spi<id>'), full duplex, native chip-select `cs`."""

    MSB = 0
    LSB = 1

    def __init__(self, id, baudrate=1000000, polarity=0, phase=0, bits=8,
                 firstbit=0, cs=0):
        self._name = _bus_name('spi', id)
        if bits != 8:
            raise ValueError('only bits=8 is supported')
        if firstbit != SPI.MSB:
            raise ValueError('only firstbit=SPI.MSB is supported')
        if polarity not in (0, 1) or phase not in (0, 1):
            raise ValueError('polarity and phase must be 0 or 1')
        if not 0 < baudrate <= _SPI_MAX_HZ:
            raise ValueError('baudrate must be 1..%d Hz' % _SPI_MAX_HZ)
        if cs not in (0, 1):
            raise ValueError('cs must be 0 or 1')
        self.baudrate = baudrate
        self.polarity = polarity
        self.phase = phase
        self.cs = cs
        self._mode = (polarity << 1) | phase
        self._h = _machine.spi_open(self._name, baudrate, self._mode, cs)

    def __repr__(self):
        return 'SPI(%s, baudrate=%d, polarity=%d, phase=%d, cs=%d)' % (
            self._name, self.baudrate, self.polarity, self.phase, self.cs)

    def deinit(self):
        # Nothing to release in the kernel (no lock is held between calls);
        # a later call on this object fails with OSError(EINVAL).
        self._h = -1

    def read(self, nbytes, write=0x00):
        _check_len(nbytes)
        buf = bytearray(nbytes)
        if nbytes:
            _machine.spi_xfer(self._h, self.baudrate, self._mode, self.cs, None, buf, nbytes, write & 0xFF)
        return bytes(buf)

    def readinto(self, buf, write=0x00):
        _check_len(len(buf))
        if len(buf):
            _machine.spi_xfer(self._h, self.baudrate, self._mode, self.cs, None, buf, len(buf), write & 0xFF)

    def write(self, buf):
        _check_len(len(buf))
        if len(buf):
            _machine.spi_xfer(self._h, self.baudrate, self._mode, self.cs, buf, None, len(buf), 0)

    def write_readinto(self, write_buf, read_buf):
        n = len(write_buf)
        if len(read_buf) != n:
            raise ValueError('buffers must be the same length')
        _check_len(n)
        if n:
            _machine.spi_xfer(self._h, self.baudrate, self._mode, self.cs, write_buf, read_buf, n, 0)
