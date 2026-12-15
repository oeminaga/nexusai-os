"""
test_server.py – NexusAI OS Python server test suite

Tests:
  1. socket primitives  – bind / listen / connect / accept / send / recv
  2. SocketFile         – makefile() readline() / write()
  3. HTTPServer         – one-shot request / response round-trip
  4. SimpleHTTPRequestHandler – canned GET response
  5. parse_response      – helper parses raw HTTP bytes
  6. Custom handler      – do_POST, extra headers, error response
"""

import socket
import server

# ─── 1. Socket primitives ─────────────────────────────────────────────────────
PORT = 18800

srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
srv.bind(('127.0.0.1', PORT))
srv.listen(1)

cli = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
cli.connect(('127.0.0.1', PORT))

conn, addr = srv.accept()
assert addr[0] == '127.0.0.1'

# client → server
cli.send(b'ping')
data = conn.recv(64)
assert data == b'ping', repr(data)

# server → client
conn.send(b'pong')
reply = cli.recv(64)
assert reply == b'pong', repr(reply)

# sendall
cli.sendall(b'hello world')
data2 = conn.recv(128)
assert data2 == b'hello world', repr(data2)

conn.close()
cli.close()
srv.close()

# ─── Connection refused ────────────────────────────────────────────────────────
refused = False
try:
    bad = socket.socket()
    bad.connect(('127.0.0.1', 19999))
except socket.error:
    refused = True
assert refused, 'expected connection error for unused port'

# ─── 2. SocketFile / makefile ─────────────────────────────────────────────────
PORT2 = 18801

srv2 = socket.socket()
srv2.bind(('127.0.0.1', PORT2))
srv2.listen(1)

cli2 = socket.socket()
cli2.connect(('127.0.0.1', PORT2))
conn2, _ = srv2.accept()

# Send multi-line data before reading
cli2.send(b'line one\r\nline two\r\n')

rf = conn2.makefile('rb')
l1 = rf.readline()
l2 = rf.readline()
assert l1 == b'line one\r\n', repr(l1)
assert l2 == b'line two\r\n', repr(l2)
rf.close()

# wfile write
wf = conn2.makefile('wb')
wf.write(b'response\r\n')
wf.flush()

resp_bytes = cli2.recv(64)
assert resp_bytes == b'response\r\n', repr(resp_bytes)

conn2.close()
cli2.close()
srv2.close()

# ─── 3. HTTPServer + custom handler ──────────────────────────────────────────
PORT3 = 18802

class GreetHandler(server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b'Hello from NexusAI OS!'
        self.send_response(200)
        self.send_header('Content-Type', 'text/plain')
        self.send_header('Content-Length', str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get('content-length', 0))
        body_in = self.rfile.read(length) if length else b''
        body_out = b'Echo: ' + body_in
        self.send_response(200)
        self.send_header('Content-Type', 'text/plain')
        self.send_header('Content-Length', str(len(body_out)))
        self.end_headers()
        self.wfile.write(body_out)

httpd = server.HTTPServer(('127.0.0.1', PORT3), GreetHandler)

# ── GET request ───────────────────────────────────────────────────────────────
get_cli = socket.socket()
get_cli.connect(('127.0.0.1', PORT3))
get_cli.send(b'GET / HTTP/1.0\r\nHost: localhost\r\n\r\n')

httpd.handle_request()

raw_get = b''
while True:
    chunk = get_cli.recv(4096)
    if not chunk:
        break
    raw_get += chunk

get_cli.close()

resp_get = server.parse_response(raw_get)
assert resp_get.status == 200, 'GET status: {}'.format(resp_get.status)
assert b'Hello from NexusAI OS!' in resp_get.read(), repr(resp_get.read())

# ── POST request ──────────────────────────────────────────────────────────────
post_cli = socket.socket()
post_cli.connect(('127.0.0.1', PORT3))
request_body = b'world'
post_req = (
    b'POST /echo HTTP/1.0\r\n'
    b'Host: localhost\r\n'
    b'Content-Length: ' + str(len(request_body)).encode() + b'\r\n'
    b'\r\n' + request_body
)
post_cli.send(post_req)

httpd.handle_request()

raw_post = b''
while True:
    chunk = post_cli.recv(4096)
    if not chunk:
        break
    raw_post += chunk

post_cli.close()

resp_post = server.parse_response(raw_post)
assert resp_post.status == 200, 'POST status: {}'.format(resp_post.status)
assert b'Echo: world' in resp_post.read(), repr(resp_post.read())

# ─── 4. SimpleHTTPRequestHandler ─────────────────────────────────────────────
PORT4 = 18803

simple_httpd = server.HTTPServer(('127.0.0.1', PORT4),
                                  server.SimpleHTTPRequestHandler)

simple_cli = socket.socket()
simple_cli.connect(('127.0.0.1', PORT4))
simple_cli.send(b'GET / HTTP/1.0\r\nHost: localhost\r\n\r\n')

simple_httpd.handle_request()

raw_simple = b''
while True:
    chunk = simple_cli.recv(4096)
    if not chunk:
        break
    raw_simple += chunk

simple_cli.close()
simple_httpd.server_close()

resp_simple = server.parse_response(raw_simple)
assert resp_simple.status == 200, 'simple status: {}'.format(resp_simple.status)
assert b'NexusAI OS' in resp_simple.read()

# ─── 5. 404 error response ────────────────────────────────────────────────────
PORT5 = 18804

class NoMethodHandler(server.BaseHTTPRequestHandler):
    pass   # no do_GET → 501 Not Implemented

err_httpd = server.HTTPServer(('127.0.0.1', PORT5), NoMethodHandler)

err_cli = socket.socket()
err_cli.connect(('127.0.0.1', PORT5))
err_cli.send(b'GET / HTTP/1.0\r\n\r\n')

err_httpd.handle_request()

raw_err = b''
while True:
    chunk = err_cli.recv(4096)
    if not chunk:
        break
    raw_err += chunk

err_cli.close()
err_httpd.server_close()

resp_err = server.parse_response(raw_err)
assert resp_err.status == 501, 'expected 501, got {}'.format(resp_err.status)

# ─── 6. socket helpers ────────────────────────────────────────────────────────
assert socket.gethostname() == 'root'  # micropython_port/socket.py
assert socket.gethostbyname('localhost') == '127.0.0.1'
info = socket.getaddrinfo('localhost', 80)
assert len(info) == 1
assert info[0][0] == socket.AF_INET
assert info[0][4][1] == 80

packed = socket.inet_aton('192.168.1.1')
assert len(packed) == 4
assert socket.inet_ntoa(packed) == '192.168.1.1'

# ─── 7. context-manager syntax ───────────────────────────────────────────────
PORT6 = 18805
with server.HTTPServer(('127.0.0.1', PORT6), server.SimpleHTTPRequestHandler) as h:
    with socket.socket() as c:
        c.connect(('127.0.0.1', PORT6))
        c.send(b'GET / HTTP/1.0\r\n\r\n')
        h.handle_request()
        raw_ctx = b''
        while True:
            chunk = c.recv(4096)
            if not chunk:
                break
            raw_ctx += chunk

assert b'200' in raw_ctx

# ─── done ─────────────────────────────────────────────────────────────────────
print('PASS: test_server')
