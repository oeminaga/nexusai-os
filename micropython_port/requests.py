# requests -- lightweight NexusAI OS stub for MicroPython bare-metal
# All network operations raise NotImplementedError on bare-metal NexusAI OS.
# Useful for building request/response payloads and testing HTTP-client code
# structures offline; real HTTP is unavailable without networking hardware.
# Constraints: no @property, no set(), no collections, no networking

_bstr        = str
_blist       = list
_blen        = len
_bdict       = dict
_bisinstance = isinstance

# ─── Exceptions ──────────────────────────────────────────────────────────────

class RequestException(Exception): pass
class HTTPError(RequestException): pass
class ConnectionError(RequestException): pass
class ProxyError(ConnectionError): pass
class SSLError(ConnectionError): pass
class Timeout(ConnectionError): pass
class ConnectTimeout(Timeout): pass
class ReadTimeout(Timeout): pass
class URLRequired(RequestException): pass
class TooManyRedirects(RequestException): pass
class MissingSchema(URLRequired): pass
class InvalidSchema(URLRequired): pass
class InvalidURL(URLRequired): pass
class InvalidHeader(RequestException): pass
class ChunkedEncodingError(RequestException): pass
class ContentDecodingError(RequestException): pass
class StreamConsumedError(RequestException): pass

class exceptions:
    RequestException      = RequestException
    HTTPError             = HTTPError
    ConnectionError       = ConnectionError
    ProxyError            = ProxyError
    SSLError              = SSLError
    Timeout               = Timeout
    ConnectTimeout        = ConnectTimeout
    ReadTimeout           = ReadTimeout
    URLRequired           = URLRequired
    TooManyRedirects      = TooManyRedirects
    MissingSchema         = MissingSchema
    InvalidSchema         = InvalidSchema
    InvalidURL            = InvalidURL
    InvalidHeader         = InvalidHeader
    ChunkedEncodingError  = ChunkedEncodingError


# ─── Structures ──────────────────────────────────────────────────────────────

class PreparedRequest:
    def __init__(self):
        self.method  = None
        self.url     = None
        self.headers = {}
        self.body    = None

    def prepare_url(self, url, params):
        self.url = _bstr(url)
        if params:
            qstr = '&'.join('{}={}'.format(k, v)
                            for k, v in _bdict(params).items())
            self.url = self.url + ('&' if '?' in self.url else '?') + qstr

    def prepare_body(self, data=None, files=None, json=None):
        if json is not None:
            self.body = _simple_json_dumps(json)
        elif data is not None:
            if _bisinstance(data, _bstr): self.body = data
            elif _bisinstance(data, _bdict):
                self.body = '&'.join('{}={}'.format(k, v)
                                     for k, v in data.items())
            else: self.body = _bstr(data)
        else:
            self.body = None

    def prepare_headers(self, headers):
        self.headers = _bdict(headers) if headers else {}

    def __repr__(self):
        return 'PreparedRequest({} {})'.format(self.method, self.url)


class Response:
    """An HTTP response object.  Can be constructed directly for test mocking."""

    def __init__(self):
        self.status_code  = 200
        self.url          = ''
        self.headers      = {}
        self.encoding     = 'utf-8'
        self._content     = b''
        self.elapsed      = None
        self.history      = []
        self.request      = None
        self.reason       = 'OK'
        self.cookies      = {}

    # convenience constructors for mocking
    def _from_values(self, status_code, body, headers=None, url=''):
        self.status_code  = status_code
        self.url          = url
        self.headers      = _bdict(headers or {})
        self._content     = body if _bisinstance(body, bytes) else body.encode('utf-8')
        self.reason       = _http_reason(status_code)
        return self

    def ok(self):
        return self.status_code < 400

    def raise_for_status(self):
        if self.status_code >= 400:
            raise HTTPError(
                '{} Client/Server Error: {} for url: {}'.format(
                    self.status_code, self.reason, self.url))

    def text(self):
        return self._content.decode(self.encoding or 'utf-8', 'replace')

    def content(self):
        return self._content

    def json(self):
        return _simple_json_loads(self.text())

    def iter_content(self, chunk_size=1):
        data = self._content
        i = 0
        while i < _blen(data):
            yield data[i:i + chunk_size]
            i += chunk_size

    def iter_lines(self, chunk_size=512, decode_unicode=False):
        for line in self.text().split('\n'):
            if line: yield line

    def __bool__(self):   return self.ok()
    def __repr__(self):   return '<Response [{}]>'.format(self.status_code)

    # Static factory — build a mock 200 response with JSON body
    def mock(status_code=200, json_body=None, text_body='', url='',
             headers=None):
        r = Response()
        body = _simple_json_dumps(json_body) if json_body is not None else text_body
        r._from_values(status_code, body, headers, url)
        return r


def _http_reason(code):
    reasons = {
        200: 'OK', 201: 'Created', 204: 'No Content',
        301: 'Moved Permanently', 302: 'Found', 304: 'Not Modified',
        400: 'Bad Request', 401: 'Unauthorized', 403: 'Forbidden',
        404: 'Not Found', 405: 'Method Not Allowed',
        408: 'Request Timeout', 409: 'Conflict', 422: 'Unprocessable Entity',
        429: 'Too Many Requests', 500: 'Internal Server Error',
        502: 'Bad Gateway', 503: 'Service Unavailable', 504: 'Gateway Timeout',
    }
    return reasons.get(code, 'Unknown')


# ─── Minimal JSON helpers (no json module on bare-metal) ─────────────────────

def _simple_json_dumps(obj, indent=None):
    if obj is None:         return 'null'
    if obj is True:         return 'true'
    if obj is False:        return 'false'
    if _bisinstance(obj, (int, float)): return _bstr(obj)
    if _bisinstance(obj, _bstr):
        escaped = obj.replace('\\', '\\\\').replace('"', '\\"') \
                     .replace('\n', '\\n').replace('\r', '\\r') \
                     .replace('\t', '\\t')
        return '"' + escaped + '"'
    if _bisinstance(obj, (list, tuple)):
        parts = [_simple_json_dumps(v) for v in obj]
        return '[' + ', '.join(parts) + ']'
    if _bisinstance(obj, _bdict):
        parts = [_simple_json_dumps(_bstr(k)) + ': ' + _simple_json_dumps(v)
                 for k, v in obj.items()]
        sep = '\n  ' if indent else ' '
        return '{' + (', ' if not indent else ',\n  ').join(parts) + '}'
    return '"' + _bstr(obj) + '"'


def _simple_json_loads(s):
    """Best-effort JSON parser for bare-metal (handles flat objects/arrays)."""
    s = s.strip()
    if s == 'null':  return None
    if s == 'true':  return True
    if s == 'false': return False
    if s and s[0] == '"' and s[-1] == '"': return s[1:-1]
    try:
        if '.' in s: return float(s)
        return int(s)
    except ValueError: pass
    # Delegate to a naive recursive parser for objects/arrays
    return _parse_json(s, 0)[0]


def _parse_json(s, i):
    while i < _blen(s) and s[i] in ' \t\r\n': i += 1
    if i >= _blen(s): return None, i
    ch = s[i]
    if ch == '{':
        result = {}
        i += 1
        while i < _blen(s):
            while i < _blen(s) and s[i] in ' \t\r\n,': i += 1
            if s[i] == '}': return result, i + 1
            key, i = _parse_json(s, i)
            while i < _blen(s) and s[i] in ' \t\r\n:': i += 1
            val, i = _parse_json(s, i)
            result[key] = val
        return result, i
    if ch == '[':
        result = []
        i += 1
        while i < _blen(s):
            while i < _blen(s) and s[i] in ' \t\r\n,': i += 1
            if s[i] == ']': return result, i + 1
            val, i = _parse_json(s, i)
            result.append(val)
        return result, i
    if ch == '"':
        j = i + 1
        buf = []
        while j < _blen(s):
            c = s[j]
            if c == '\\' and j + 1 < _blen(s):
                nc = s[j + 1]
                buf.append({'n': '\n', 'r': '\r', 't': '\t',
                            '"': '"', '\\': '\\'}.get(nc, nc))
                j += 2
            elif c == '"': j += 1; break
            else: buf.append(c); j += 1
        return ''.join(buf), j
    # number or literal
    j = i
    while j < _blen(s) and s[j] not in ' \t\r\n,}]': j += 1
    tok = s[i:j]
    if tok == 'null':  return None, j
    if tok == 'true':  return True, j
    if tok == 'false': return False, j
    try:
        return (float(tok) if '.' in tok else int(tok)), j
    except ValueError:
        return tok, j


# ─── Auth helpers ─────────────────────────────────────────────────────────────

class AuthBase:
    def __call__(self, r): return r

class HTTPBasicAuth(AuthBase):
    def __init__(self, username, password):
        self.username = _bstr(username)
        self.password = _bstr(password)

    def __call__(self, r):
        import _base64_stub as _b64
        cred = self.username + ':' + self.password
        # bare-metal: store as header stub, no actual encoding
        r.headers['Authorization'] = 'Basic <encoded:{}>'.format(cred)
        return r

class HTTPDigestAuth(AuthBase):
    def __init__(self, username, password):
        self.username = _bstr(username)
        self.password = _bstr(password)

class BearerTokenAuth(AuthBase):
    def __init__(self, token):
        self.token = _bstr(token)
    def __call__(self, r):
        r.headers['Authorization'] = 'Bearer ' + self.token
        return r

class auth:
    AuthBase       = AuthBase
    HTTPBasicAuth  = HTTPBasicAuth
    HTTPDigestAuth = HTTPDigestAuth
    BearerTokenAuth = BearerTokenAuth


# ─── Adapters ────────────────────────────────────────────────────────────────

class BaseAdapter:
    def send(self, request, **kwargs):
        raise NotImplementedError(
            "HTTP adapters cannot send on bare-metal NexusAI OS.")
    def close(self): pass

class HTTPAdapter(BaseAdapter):
    def __init__(self, max_retries=0, pool_connections=10,
                 pool_maxsize=10):
        self.max_retries      = max_retries
        self.pool_connections = pool_connections
        self.pool_maxsize     = pool_maxsize

class adapters:
    BaseAdapter  = BaseAdapter
    HTTPAdapter  = HTTPAdapter
    DEFAULT_RETRIES = 0


# ─── Session ─────────────────────────────────────────────────────────────────

class Session:
    def __init__(self):
        self.headers   = {'User-Agent': 'python-requests/2.31.0 NexusAI OS'}
        self.auth      = None
        self.proxies   = {}
        self.params    = {}
        self.stream    = False
        self.verify    = True
        self.cert      = None
        self.cookies   = {}
        self.max_redirects = 30
        self._adapters = [('https://', HTTPAdapter()), ('http://', HTTPAdapter())]

    def mount(self, prefix, adapter):
        self._adapters.insert(0, (prefix, adapter))

    def request(self, method, url, **kwargs):
        raise NotImplementedError(
            "HTTP networking unavailable on bare-metal NexusAI OS. "
            "Use requests.Response.mock() to build test response objects.")

    def get(self, url, **kwargs):     return self.request('GET',     url, **kwargs)
    def post(self, url, **kwargs):    return self.request('POST',    url, **kwargs)
    def put(self, url, **kwargs):     return self.request('PUT',     url, **kwargs)
    def patch(self, url, **kwargs):   return self.request('PATCH',   url, **kwargs)
    def delete(self, url, **kwargs):  return self.request('DELETE',  url, **kwargs)
    def head(self, url, **kwargs):    return self.request('HEAD',    url, **kwargs)
    def options(self, url, **kwargs): return self.request('OPTIONS', url, **kwargs)

    def prepare_request(self, req):
        p = PreparedRequest()
        p.method = req.method
        p.prepare_url(req.url, req.params if hasattr(req, 'params') else None)
        p.prepare_headers(req.headers if hasattr(req, 'headers') else {})
        p.prepare_body(req.data if hasattr(req, 'data') else None,
                       json=req.json if hasattr(req, 'json') else None)
        return p

    def send(self, prepared_request, **kwargs):
        raise NotImplementedError(
            "HTTP networking unavailable on bare-metal NexusAI OS.")

    def close(self): pass
    def __enter__(self): return self
    def __exit__(self, *_): self.close()


# ─── Module-level convenience functions ──────────────────────────────────────

def request(method, url, **kwargs):
    raise NotImplementedError(
        "HTTP networking unavailable on bare-metal NexusAI OS. "
        "Use requests.Response.mock() to build test response objects.")

def get(url, params=None, **kwargs):
    raise NotImplementedError(
        "HTTP GET unavailable on bare-metal NexusAI OS.")

def post(url, data=None, json=None, **kwargs):
    raise NotImplementedError(
        "HTTP POST unavailable on bare-metal NexusAI OS.")

def put(url, data=None, **kwargs):
    raise NotImplementedError("HTTP PUT unavailable on bare-metal NexusAI OS.")

def patch(url, data=None, **kwargs):
    raise NotImplementedError("HTTP PATCH unavailable on bare-metal NexusAI OS.")

def delete(url, **kwargs):
    raise NotImplementedError("HTTP DELETE unavailable on bare-metal NexusAI OS.")

def head(url, **kwargs):
    raise NotImplementedError("HTTP HEAD unavailable on bare-metal NexusAI OS.")

def options(url, **kwargs):
    raise NotImplementedError("HTTP OPTIONS unavailable on bare-metal NexusAI OS.")
