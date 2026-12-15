"""
test_requests.py - NexusAI OS requests module tests
Tests Response mock construction, JSON helpers, PreparedRequest, and
verifies all network functions raise NotImplementedError.
"""
import requests

# ── Exception hierarchy ───────────────────────────────────────────────────────
assert issubclass(requests.HTTPError,       requests.RequestException)
assert issubclass(requests.ConnectionError, requests.RequestException)
assert issubclass(requests.Timeout,         requests.RequestException)
assert issubclass(requests.ConnectTimeout,  requests.ConnectionError)
assert issubclass(requests.ConnectTimeout,  requests.Timeout)

# exceptions namespace mirrors top-level
assert requests.exceptions.HTTPError       is requests.HTTPError
assert requests.exceptions.ConnectionError is requests.ConnectionError

# ── Response mock ─────────────────────────────────────────────────────────────
r200 = requests.Response.mock(200, json_body={'key': 'value'}, url='https://example.com')
assert r200.status_code == 200
assert r200.ok()
assert r200.url == 'https://example.com'
assert r200.reason == 'OK'
text = r200.text()
assert 'key' in text

parsed = r200.json()
assert isinstance(parsed, dict)
assert parsed.get('key') == 'value'

raw = r200.content()
assert isinstance(raw, bytes)
assert len(raw) > 0

r200.raise_for_status()   # should not raise

# ── 4xx raises HTTPError ──────────────────────────────────────────────────────
r404 = requests.Response.mock(404, text_body='Not Found', url='https://example.com/gone')
assert not r404.ok()
assert r404.status_code == 404
assert r404.reason == 'Not Found'
try:
    r404.raise_for_status()
    assert False, "expected HTTPError"
except requests.HTTPError as e:
    assert '404' in str(e)

# ── 5xx raises HTTPError ──────────────────────────────────────────────────────
r500 = requests.Response.mock(500, text_body='Error')
assert r500.status_code == 500
try:
    r500.raise_for_status()
    assert False, "expected HTTPError"
except requests.HTTPError:
    pass

# ── iter_content / iter_lines ─────────────────────────────────────────────────
r_text = requests.Response.mock(200, text_body='line1\nline2\nline3')
lines = list(r_text.iter_lines())
assert 'line1' in lines
assert 'line3' in lines

chunks = list(r_text.iter_content(chunk_size=4))
assert b''.join(chunks) == r_text.content()

# ── PreparedRequest ───────────────────────────────────────────────────────────
pr = requests.PreparedRequest()
pr.method = 'GET'
pr.prepare_url('https://api.example.com/data', {'page': '1', 'limit': '10'})
assert 'https://api.example.com/data' in pr.url
assert 'page=1' in pr.url or 'limit=10' in pr.url

pr2 = requests.PreparedRequest()
pr2.method = 'POST'
pr2.prepare_body(json={'name': 'Alice', 'age': 30})
assert isinstance(pr2.body, str)
assert 'Alice' in pr2.body

pr2.prepare_headers({'Content-Type': 'application/json', 'Accept': 'application/json'})
assert pr2.headers['Content-Type'] == 'application/json'

# ── BearerTokenAuth ───────────────────────────────────────────────────────────
auth_obj = requests.auth.BearerTokenAuth('my-secret-token')
pr3 = requests.PreparedRequest()
pr3.prepare_headers({})
auth_obj(pr3)
assert 'Authorization' in pr3.headers
assert 'Bearer my-secret-token' == pr3.headers['Authorization']

# ── HTTPBasicAuth ─────────────────────────────────────────────────────────────
basic = requests.auth.HTTPBasicAuth('user', 'pass')
assert basic.username == 'user'
assert basic.password == 'pass'

# ── Session ───────────────────────────────────────────────────────────────────
sess = requests.Session()
assert 'User-Agent' in sess.headers
try:
    sess.get('https://example.com')
    assert False, "expected NotImplementedError"
except NotImplementedError:
    pass

with requests.Session() as s:
    try:
        s.post('https://api.example.com', json={'data': 1})
        assert False, "expected NotImplementedError"
    except NotImplementedError:
        pass

# ── Module-level network calls raise ─────────────────────────────────────────
for fn_name in ('get', 'post', 'put', 'patch', 'delete', 'head', 'options'):
    fn = getattr(requests, fn_name)
    try:
        fn('https://example.com')
        assert False, "expected NotImplementedError for requests.{}".format(fn_name)
    except NotImplementedError:
        pass

# ── _simple_json_dumps round-trip ─────────────────────────────────────────────
from requests import _simple_json_dumps, _simple_json_loads
cases = [
    (None,        'null'),
    (True,        'true'),
    (False,       'false'),
    (42,          '42'),
    ('hello',     '"hello"'),
]
for val, expected in cases:
    assert _simple_json_dumps(val) == expected, \
        "dumps({!r}) = {!r}, want {!r}".format(val, _simple_json_dumps(val), expected)

assert _simple_json_loads('null')  is None
assert _simple_json_loads('true')  is True
assert _simple_json_loads('false') is False
assert _simple_json_loads('42')    == 42
assert _simple_json_loads('"hi"')  == 'hi'

print("PASS: test_requests")
