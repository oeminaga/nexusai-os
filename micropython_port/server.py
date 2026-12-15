# server.py – Minimal HTTP server for NexusAI OS Python environment
#
# Provides HTTPServer and BaseHTTPRequestHandler with an API compatible with
# CPython's http.server module.  Built entirely on the NexusAI OS socket.py
# loopback — no real network hardware required.

import socket as _socket

# ── Status-code lookup table ──────────────────────────────────────────────────
_STATUS = {
    100: 'Continue',
    101: 'Switching Protocols',
    200: 'OK',
    201: 'Created',
    204: 'No Content',
    206: 'Partial Content',
    301: 'Moved Permanently',
    302: 'Found',
    304: 'Not Modified',
    400: 'Bad Request',
    401: 'Unauthorized',
    403: 'Forbidden',
    404: 'Not Found',
    405: 'Method Not Allowed',
    408: 'Request Timeout',
    409: 'Conflict',
    410: 'Gone',
    413: 'Payload Too Large',
    422: 'Unprocessable Entity',
    429: 'Too Many Requests',
    500: 'Internal Server Error',
    501: 'Not Implemented',
    502: 'Bad Gateway',
    503: 'Service Unavailable',
}


# ── HTTPServer ────────────────────────────────────────────────────────────────
class HTTPServer:
    """Minimal synchronous HTTP server backed by socket.py loopback."""

    def __init__(self, server_address, RequestHandlerClass):
        self.server_address      = server_address
        self.RequestHandlerClass = RequestHandlerClass
        self._shutdown           = [False]

        self._sock = _socket.socket(_socket.AF_INET, _socket.SOCK_STREAM)
        self._sock.setsockopt(_socket.SOL_SOCKET, _socket.SO_REUSEADDR, 1)
        self._sock.bind(server_address)
        self._sock.listen(5)

    def server_bind(self):
        pass   # already bound in __init__

    def server_activate(self):
        pass   # already listening in __init__

    def handle_request(self):
        """Accept and handle exactly one request."""
        conn, addr = self._sock.accept()
        try:
            self.RequestHandlerClass(conn, addr, self)
        finally:
            conn.close()

    def serve_forever(self, poll_interval=0.5):
        """Serve until shutdown() is called."""
        self._shutdown[0] = False
        while not self._shutdown[0]:
            self.handle_request()

    def shutdown(self):
        self._shutdown[0] = True

    def server_close(self):
        self._sock.close()

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.server_close()

    def __repr__(self):
        return '<HTTPServer {}:{}>'.format(
            self.server_address[0], self.server_address[1])


# ── BaseHTTPRequestHandler ────────────────────────────────────────────────────
class BaseHTTPRequestHandler:
    """
    Base handler.  Sub-class and define do_GET / do_POST / do_* methods.

    Lifecycle (called by __init__):
        setup() → handle() → finish()
    """

    server_version = 'NexusAI OS/0.1'
    http_version   = 'HTTP/1.0'
    default_request_version = 'HTTP/0.9'

    def __init__(self, conn, client_address, server):
        self.connection     = conn
        self.client_address = client_address
        self.server         = server
        self.setup()
        try:
            self.handle()
        finally:
            self.finish()

    # ── I/O setup ─────────────────────────────────────────────────────────────
    def setup(self):
        self.rfile = self.connection.makefile('rb')
        self.wfile = self.connection.makefile('wb')

    def finish(self):
        self.wfile.flush()
        self.wfile.close()
        self.rfile.close()

    # ── Request handling ───────────────────────────────────────────────────────
    def handle(self):
        self.handle_one_request()

    def handle_one_request(self):
        try:
            raw = self.rfile.readline()
        except Exception:
            return
        if not raw:
            return
        requestline = raw.decode('latin-1').rstrip('\r\n')
        if not requestline:
            return
        parts = requestline.split()
        if len(parts) == 3:
            self.command, self.path, self.request_version = parts
        elif len(parts) == 2:
            self.command, self.path = parts
            self.request_version = self.default_request_version
        else:
            self.send_error(400, 'Bad request syntax')
            return

        # Read headers
        self.headers = {}
        while True:
            line = self.rfile.readline().decode('latin-1').rstrip('\r\n')
            if not line:
                break
            if ':' in line:
                k, v = line.split(':', 1)
                self.headers[k.strip().lower()] = v.strip()

        method_fn = getattr(self, 'do_' + self.command, None)
        if method_fn:
            method_fn()
        else:
            self.send_error(501, 'Unsupported method')

    # ── Response helpers ───────────────────────────────────────────────────────
    def send_response(self, code, message=None):
        if message is None:
            message = _STATUS.get(code, 'Unknown')
        status = '{} {} {}\r\n'.format(self.http_version, code, message)
        self.wfile.write(status.encode('latin-1'))
        self.send_header('Server', self.server_version)

    def send_header(self, keyword, value):
        line = '{}: {}\r\n'.format(keyword, value)
        self.wfile.write(line.encode('latin-1'))

    def end_headers(self):
        self.wfile.write(b'\r\n')

    def send_error(self, code, message=None):
        if message is None:
            message = _STATUS.get(code, 'Error')
        self.send_response(code, message)
        self.send_header('Content-Type', 'text/html')
        self.end_headers()
        body = '<h1>{} {}</h1>\n'.format(code, message)
        self.wfile.write(body.encode('latin-1'))

    def send_response_only(self, code, message=None):
        if message is None:
            message = _STATUS.get(code, 'Unknown')
        status = '{} {} {}\r\n'.format(self.http_version, code, message)
        self.wfile.write(status.encode('latin-1'))

    # ── Logging (silent on bare metal) ────────────────────────────────────────
    def log_request(self, code='-', size='-'):
        pass

    def log_error(self, fmt, *args):
        pass

    def log_message(self, fmt, *args):
        pass


# ── SimpleHTTPRequestHandler ──────────────────────────────────────────────────
class SimpleHTTPRequestHandler(BaseHTTPRequestHandler):
    """Serves a static HTML page for any GET request."""

    _body = b'<html><body><h1>NexusAI OS Python HTTP Server</h1></body></html>'

    def do_GET(self):
        self.send_response(200)
        self.send_header('Content-Type', 'text/html')
        self.send_header('Content-Length', str(len(self._body)))
        self.end_headers()
        self.wfile.write(self._body)

    def do_HEAD(self):
        self.send_response(200)
        self.send_header('Content-Type', 'text/html')
        self.send_header('Content-Length', str(len(self._body)))
        self.end_headers()


# ── HTTPResponse (client-side helper) ─────────────────────────────────────────
class HTTPResponse:
    """Minimal HTTP response object for urlopen-style consumers."""

    def __init__(self, status, reason, headers, body):
        self.status  = status
        self.reason  = reason
        self.headers = headers
        self._body   = body if isinstance(body, (bytes, bytearray)) else \
                       body.encode('latin-1')

    def read(self, n=-1):
        if n == -1:
            return self._body
        return self._body[:n]

    def getheader(self, name, default=None):
        return self.headers.get(name.lower(), default)

    def __repr__(self):
        return '<HTTPResponse {} {}>'.format(self.status, self.reason)


# ── Convenience: parse a raw response bytes object ────────────────────────────
def parse_response(raw):
    """Parse raw HTTP response bytes into an HTTPResponse object."""
    if isinstance(raw, bytearray):
        raw = bytes(raw)
    sep = raw.find(b'\r\n\r\n')
    if sep < 0:
        sep = raw.find(b'\n\n')
        body = raw[sep + 2:] if sep >= 0 else b''
        header_block = raw[:sep] if sep >= 0 else raw
    else:
        body = raw[sep + 4:]
        header_block = raw[:sep]

    lines = header_block.decode('latin-1').split('\r\n')
    if not lines:
        return HTTPResponse(0, '', {}, body)
    status_line = lines[0]
    parts = status_line.split(None, 2)
    code = int(parts[1]) if len(parts) > 1 else 0
    reason = parts[2] if len(parts) > 2 else ''
    headers = {}
    for line in lines[1:]:
        if ':' in line:
            k, v = line.split(':', 1)
            headers[k.strip().lower()] = v.strip()
    return HTTPResponse(code, reason, headers, body)
