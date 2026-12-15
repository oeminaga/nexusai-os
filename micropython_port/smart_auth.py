import _smart_auth


def _b(value):
    if isinstance(value, bytes):
        return value
    if isinstance(value, bytearray):
        return bytes(value)
    text = str(value)
    try:
        return text.encode("utf-8")
    except AttributeError:
        return bytes(text, "utf-8")


def build_jwt_assertion(iss, sub, aud, jti, exp, private_key_bytes):
    key = private_key_bytes if isinstance(private_key_bytes, bytes) else bytes(private_key_bytes)
    if len(key) != 32:
        raise ValueError("private_key_bytes must be exactly 32 bytes")
    return _smart_auth.build_jwt_assertion(
        _b(iss),
        _b(sub),
        _b(aud),
        _b(jti),
        int(exp),
        key,
    )


def build_token_request_body(assertion, scope):
    return _smart_auth.build_token_request_body(_b(assertion), _b(scope))


def _to_text(value):
    if value is None:
        return None
    if isinstance(value, str):
        return value
    if isinstance(value, (bytes, bytearray)):
        chars = []
        for b in value:
            chars.append(chr(b))
        return "".join(chars)
    try:
        return value.decode("utf-8")
    except AttributeError:
        return str(value)


def parse_access_token(json_body):
    value = _smart_auth.parse_access_token(_b(json_body))
    return _to_text(value)


def parse_token_type(json_body):
    value = _smart_auth.parse_token_type(_b(json_body))
    return _to_text(value)


def parse_expires_in(json_body):
    return _smart_auth.parse_expires_in(_b(json_body))
