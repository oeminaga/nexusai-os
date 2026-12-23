# webhook - signed event delivery over TLS (`_webhook`).
#
# register / unregister / send return True or False and never raise for a
# refusal: the kernel checks the NetworkOut permission and blocks a payload
# that is, or may be, patient data.  sign / encrypt / decrypt return bytes, or
# None on failure.
import _webhook


def _bytes(value):
    if isinstance(value, str):
        return bytes(value, 'utf-8')  # no str.encode in this port
    if isinstance(value, (dict, list, tuple)):
        import json
        return bytes(json.dumps(value), 'utf-8')
    return value


def register(endpoint_id, url):
    return _webhook.register(endpoint_id, _bytes(url)) == 0


def unregister(endpoint_id):
    return _webhook.unregister(endpoint_id) == 0


def count():
    return _webhook.count()


def send(endpoint_id, event_type, payload, user_id=0):
    # A dict, list or tuple payload is sent as JSON.
    return _webhook.send(endpoint_id, _bytes(event_type), _bytes(payload), user_id) == 0


def sign(payload, user_id=0):
    return _webhook.sign(_bytes(payload), user_id)


def encrypt(payload, user_id=0):
    return _webhook.encrypt(_bytes(payload), user_id)


def decrypt(data, user_id=0):
    return _webhook.decrypt(data, user_id)
