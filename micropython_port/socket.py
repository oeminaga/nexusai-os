# socket.py – NexusAI OS MicroPython networking stub
#
# Provides a complete AF_INET / SOCK_STREAM socket API backed by an
# in-process loopback registry.  No real network hardware is required.
# When a virtio-net / smoltcp driver is available, the _SOCKS registry can
# be replaced with FFI calls into an in-kernel TCP stack.
#
# MicroPython bare-metal constraints honoured:
#   • @property banned  → all computed state stored as instance attrs
#   • No IOError        → error(OSError)
#   • No diamond MI     → timeout(error) → error(OSError), linear chain

# ── Constants ─────────────────────────────────────────────────────────────────
AF_INET    = 2
AF_INET6   = 10
SOCK_STREAM = 1
SOCK_DGRAM  = 2
SOL_SOCKET  = 1
SO_REUSEADDR= 2
SO_KEEPALIVE= 9
IPPROTO_TCP = 6
IPPROTO_UDP = 17
TCP_NODELAY = 1
SHUT_RD     = 0
SHUT_WR     = 1
SHUT_RDWR   = 2

# ── Exception hierarchy ───────────────────────────────────────────────────────
class error(OSError): pass
class timeout(error): pass
class herror(error): pass
class gaierror(error): pass

# ── Default timeout ───────────────────────────────────────────────────────────
_DEFAULT_TIMEOUT = [None]

def setdefaulttimeout(t):
    _DEFAULT_TIMEOUT[0] = t

def getdefaulttimeout():
    return _DEFAULT_TIMEOUT[0]

# ── Address helpers ───────────────────────────────────────────────────────────
def getaddrinfo(host, port, family=0, type=0, proto=0, flags=0):
    addr = host if (host and host != '') else '127.0.0.1'
    stype = type if type != 0 else SOCK_STREAM
    return [(AF_INET, stype, IPPROTO_TCP, '', (addr, port))]

def gethostname():
    return 'root'

def gethostbyname(hostname):
    return '127.0.0.1'

def inet_aton(ip_string):
    parts = ip_string.split('.')
    return bytes([int(p) for p in parts])

def inet_ntoa(packed):
    return '.'.join(str(b) for b in packed)

def create_connection(address, timeout=None, source_address=None):
    host, port = address
    s = socket(AF_INET, SOCK_STREAM)
    if timeout is not None:
        s.settimeout(timeout)
    s.connect((host, port))
    return s

# ── In-process loopback registry ──────────────────────────────────────────────
# _SOCKS : slot_id → {
#   'bound_port', 'listening', 'connected_to', 'rx', 'accept_queue', 'closed'
# }
_SOCKS   = {}   # int → dict
_SERVERS = {}   # port → socket-id of the listening socket
_NEXT_ID = [1]

def _new_sock_id():
    sid = _NEXT_ID[0]
    _NEXT_ID[0] += 1
    return sid

# ── socket class ─────────────────────────────────────────────────────────────
class socket:
    def __init__(self, family=AF_INET, type=SOCK_STREAM, proto=0):
        self._id      = _new_sock_id()
        self._family  = family
        self._type    = type
        self._timeout = _DEFAULT_TIMEOUT[0]
        _SOCKS[self._id] = {
            'bound_port':   None,
            'listening':    False,
            'connected_to': None,
            'rx':           bytearray(),
            'accept_queue': [],
            'closed':       False,
        }

    def _state(self):
        return _SOCKS[self._id]

    # ── socket options ────────────────────────────────────────────────────────
    def setsockopt(self, level, optname, value):
        pass   # no-op on loopback

    def getsockopt(self, level, optname, buflen=None):
        return 0

    def settimeout(self, t):
        self._timeout = t

    def gettimeout(self):
        return self._timeout

    def setblocking(self, flag):
        self._timeout = None if flag else 0.0

    def fileno(self):
        return self._id

    # ── bind / listen / accept ────────────────────────────────────────────────
    def bind(self, address):
        st = self._state()
        if st['closed']:
            raise error('socket is closed')
        _, port = address
        st['bound_port'] = port

    def listen(self, backlog=1):
        st = self._state()
        if st['bound_port'] is None:
            raise error('socket must be bound before listen()')
        st['listening'] = True
        _SERVERS[st['bound_port']] = self._id

    def accept(self):
        st = self._state()
        if not st['listening']:
            raise error('socket is not listening')
        if not st['accept_queue']:
            raise timeout('accept: no pending connections')
        peer_id = st['accept_queue'].pop(0)
        # Wrap the pre-allocated peer slot in a socket object
        conn = object.__new__(socket)
        conn._id      = peer_id
        conn._family  = self._family
        conn._type    = self._type
        conn._timeout = self._timeout
        peer_addr = ('127.0.0.1', 0)
        return conn, peer_addr

    # ── connect ───────────────────────────────────────────────────────────────
    def connect(self, address):
        _, port = address
        st = self._state()
        if st['closed']:
            raise error('socket is closed')
        if port not in _SERVERS:
            raise error('Connection refused: no server on port {}'.format(port))
        server_id = _SERVERS[port]
        server_st = _SOCKS[server_id]
        if not server_st['listening']:
            raise error('Connection refused')

        # Create the server-side connection slot immediately so send/recv work
        # before accept() is called.
        peer_id = _new_sock_id()
        _SOCKS[peer_id] = {
            'bound_port':   None,
            'listening':    False,
            'connected_to': self._id,   # peer can write back to us
            'rx':           bytearray(),
            'accept_queue': [],
            'closed':       False,
        }
        # Link client → peer
        st['connected_to'] = peer_id
        # Enqueue peer into server's accept queue for accept() to claim
        server_st['accept_queue'].append(peer_id)

    def connect_ex(self, address):
        try:
            self.connect(address)
            return 0
        except error as e:
            return 111   # ECONNREFUSED

    # ── send / recv ───────────────────────────────────────────────────────────
    def send(self, data):
        st = self._state()
        if st['closed']:
            raise error('send: socket is closed')
        peer_id = st['connected_to']
        if peer_id is None:
            raise error('send: socket not connected')
        peer_st = _SOCKS.get(peer_id)
        if peer_st is None or peer_st['closed']:
            raise error('send: peer is closed')
        peer_st['rx'].extend(data)
        return len(data)

    def sendall(self, data):
        self.send(data)

    def sendto(self, data, address):
        return self.send(data)

    def recv(self, bufsize):
        st = self._state()
        if st['closed']:
            return b''
        if not st['rx']:
            peer_id = st['connected_to']
            peer_closed = (peer_id is None or
                           _SOCKS.get(peer_id, {}).get('closed', True))
            if peer_closed:
                return b''
            return b''   # no data yet (non-blocking semantics)
        n    = min(bufsize, len(st['rx']))
        data = bytes(st['rx'][:n])
        st['rx'] = st['rx'][n:]
        return data

    def recv_into(self, buf, nbytes=None):
        if nbytes is None:
            nbytes = len(buf)
        data = self.recv(nbytes)
        n = len(data)
        buf[:n] = data
        return n

    def recvfrom(self, bufsize):
        data = self.recv(bufsize)
        return data, ('127.0.0.1', 0)

    # ── shutdown / close ──────────────────────────────────────────────────────
    def shutdown(self, how):
        pass   # loopback: no-op

    def close(self):
        st = self._state()
        st['closed'] = True
        port = st['bound_port']
        if port is not None and _SERVERS.get(port) == self._id:
            del _SERVERS[port]

    def detach(self):
        sid = self._id
        self._id = -1
        return sid

    # ── makefile ──────────────────────────────────────────────────────────────
    def makefile(self, mode='rb', buffering=None):
        return _SocketFile(self, mode)

    # ── context manager ───────────────────────────────────────────────────────
    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()

    def __repr__(self):
        return '<socket fd={} family={} type={}>'.format(
            self._id, self._family, self._type)


# ── File-like wrapper ─────────────────────────────────────────────────────────
class _SocketFile:
    """Minimal file-like wrapper around a socket for buffered line I/O."""

    def __init__(self, sock, mode='rb'):
        self._sock   = sock
        self._mode   = mode
        self._buf    = bytearray()
        self._closed = False

    def read(self, n=-1):
        if n == -1:
            data = bytearray(self._buf)
            self._buf = bytearray()
            while True:
                chunk = self._sock.recv(4096)
                if not chunk:
                    break
                data.extend(chunk)
            return bytes(data)
        # Fixed-size read: drain buffer first, then socket
        while len(self._buf) < n:
            chunk = self._sock.recv(n - len(self._buf))
            if not chunk:
                break
            self._buf.extend(chunk)
        result = bytes(self._buf[:n])
        self._buf = self._buf[n:]
        return result

    def readline(self):
        while True:
            idx = self._buf.find(b'\n')
            if idx >= 0:
                line = bytes(self._buf[:idx + 1])
                self._buf = self._buf[idx + 1:]
                return line
            chunk = self._sock.recv(1024)
            if not chunk:
                line = bytes(self._buf)
                self._buf = bytearray()
                return line
            self._buf.extend(chunk)

    def readlines(self):
        lines = []
        while True:
            line = self.readline()
            if not line:
                break
            lines.append(line)
        return lines

    def write(self, data):
        if isinstance(data, str):
            data = data.encode('latin-1')
        return self._sock.send(data)

    def flush(self):
        pass

    def close(self):
        self._closed = True

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()
