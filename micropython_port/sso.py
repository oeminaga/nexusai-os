"""sso - people sign in to an app with the account of their organisation.

    import sso
    user = sso.sign_in('https://login.example.org', client_id='my-app')
    if user:
        print(user.name, user.email, user.groups)

The screen shows a QR code and a short code; the person signs in on the phone.
The app gets the name, never the password.  OpenID Connect with the device
flow (RFC 8628); there is no SAML here, a sign-in server such as Keycloak
connects SAML organisations.

This is the app's own sign-in: it gives no rights on the device.  Guide:
docs/python_api/sso.md.  Nothing here prints: the console is logged.
"""
import base64
import json
import time

_GRANT = 'urn:ietf:params:oauth:grant-type:device_code'
_ESC = 1
_SAFE = b'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~'


class Error(Exception):
    """The sign-in could not be done; the text says why."""


def _clean(v, limit=256):
    """Text of the server without control characters."""
    if not isinstance(v, str):
        return ''
    return ''.join(c for c in v if ord(c) >= 32 and ord(c) != 127)[:limit]


class User:
    """`name`, `email`, `groups` as the sign-in server gave them, '' or []
    when it gave none.  `subject` is the one that never changes for a person:
    store that, not the email.  `claims` holds everything the server said."""

    def __init__(self, claims):
        self.claims = claims
        self.subject = claims['sub']
        self.name = _clean(claims.get('name') or claims.get('preferred_username'))
        self.email = _clean(claims.get('email'))
        groups = claims.get('groups') or []
        if isinstance(groups, str):
            groups = [groups]
        self.groups = [_clean(g) for g in groups if isinstance(g, str)]

    def __repr__(self):
        return '<sso user>'


def _form(fields):
    out = []
    for k, v in fields:
        out.append(k + '=' + ''.join(chr(b) if b in _SAFE else '%%%02X' % b for b in v.encode()))
    return '&'.join(out)


def _ask(url, fields=()):
    """-> (status, the JSON object of the answer)"""
    import _sso
    status, body = _sso.ask(url, _form(fields))
    try:
        got = json.loads(body.decode())
    except ValueError:
        got = None
    if not isinstance(got, dict):
        raise Error('the sign-in server gave no usable answer (%d)' % status)
    return status, got


def _claims(token, issuer, client_id):
    """What the ID token says.  It came straight from the token endpoint over
    checked TLS, which stands for its signature (OpenID Connect Core 3.1.3.7)."""
    try:
        part = token.split('.')[1]
        c = json.loads(base64.urlsafe_b64decode(part + '=' * (-len(part) % 4)).decode())
        aud = c['aud']
        several = isinstance(aud, list) and len(aud) > 1
        good = (c['iss'] == issuer
                and (client_id in aud if isinstance(aud, list) else aud == client_id)
                and c.get('azp', None if several else client_id) == client_id
                and isinstance(c['sub'], str) and c['sub'] != ''
                and c['exp'] > time.time())
    except (ValueError, KeyError, IndexError, TypeError, AttributeError):
        good = False
    if not good:
        raise Error('the answer of the sign-in server is not for this app, or is out of date')
    return c


def _screen(title, url, code, link):
    import _gui
    w, h = _gui.screen_w(), _gui.screen_h()

    def line(y, text, size, color=0xFF000000):
        while size > 1 and _gui.text_width(text, size) > w - 16:
            size -= 1
        _gui.draw_text(max(0, (w - _gui.text_width(text, size)) // 2), y, text, color, 0, size)

    _gui.begin_frame()
    try:
        _gui.clear(0xFFFFFFFF)
        line(16, title, 3)
        line(76, 'Scan with your phone, or open ' + url, 2)
        line(112, 'Code: ' + code, 4)
        side = min(w - 64, h - 240)
        _gui.draw_barcode((w - side) // 2, 188, side, side, 'qr', link)
        line(h - 40, 'ESC to cancel', 2, 0xFF606060)
    finally:
        _gui.end_frame()


def _cancelled(ms):
    """Wait `ms`; True when ESC was pressed."""
    import _gui
    start = time.ticks_ms()
    while time.ticks_diff(time.ticks_ms(), start) < ms:
        ev = _gui.pop_key()
        while ev is not None:
            if ev[0] == _ESC and ev[1]:
                return True
            ev = _gui.pop_key()
        _gui.idle_wait(50, 0, 0, 0)
    return False


def _number(v, default, low, high):
    return min(max(v, low), high) if isinstance(v, int) else default


def sign_in(issuer, client_id, scope='openid profile email', title='Sign in'):
    """Show the sign-in screen and wait.  Returns a `User`, or None when the
    person pressed ESC, said no on the phone, or took too long.  Raises
    `Error` when it cannot work.  Draw your own screen again afterwards."""
    if time.time() == 0:
        raise Error('the clock of this device is not set')
    try:
        return _sign_in(issuer, client_id, scope, title)
    except OSError as e:
        raise Error(e.args[0] if e.args else 'the sign-in server cannot be reached')


def _sign_in(issuer, client_id, scope, title):
    import _gui
    status, server = _ask(issuer.rstrip('/') + '/.well-known/openid-configuration')
    if status != 200 or server.get('issuer') != issuer:
        raise Error('no sign-in server with exactly this address')
    start_at, token_at = server.get('device_authorization_endpoint'), server.get('token_endpoint')
    if not isinstance(start_at, str) or not isinstance(token_at, str):
        raise Error('this sign-in server does not offer the device flow')
    status, go = _ask(start_at, (('client_id', client_id), ('scope', scope)))
    if status != 200:
        raise Error('the sign-in server refused this app: ' + _clean(go.get('error'), 64))
    # Some servers still use the older name of the address.
    url = go.get('verification_uri') or go.get('verification_url')
    link = go.get('verification_uri_complete') or url
    code, secret = _clean(go.get('user_code'), 32), go.get('device_code')
    for u in (url, link):
        if not isinstance(u, str) or not u.startswith('https://') or _clean(u, 512) != u:
            raise Error('the sign-in server gave no usable address')
    if not code or not isinstance(secret, str):
        raise Error('the sign-in server gave no usable code')
    wait = _number(go.get('interval'), 5, 1, 60)
    left = _number(go.get('expires_in'), 600, 1, 1800) * 1000
    _gui.keys_at_open(True)
    _screen(_clean(title, 64), url, code, link)
    failed, last = 0, time.ticks_ms()
    while True:
        if _cancelled(wait * 1000):
            return None
        now = time.ticks_ms()
        left -= time.ticks_diff(now, last)
        last = now
        if left <= 0:
            return None
        try:
            status, got = _ask(token_at, (('grant_type', _GRANT), ('device_code', secret),
                                          ('client_id', client_id)))
            failed = 0
        except OSError:
            # A short gap in the network does not end a sign-in.
            failed += 1
            if failed == 3:
                raise
            continue
        if status == 200:
            return User(_claims(got.get('id_token'), issuer, client_id))
        why = got.get('error')
        if why == 'slow_down':
            wait += 5
        elif why in ('access_denied', 'expired_token'):
            return None
        elif why != 'authorization_pending':
            raise Error('the sign-in server refused: ' + _clean(why, 64))
