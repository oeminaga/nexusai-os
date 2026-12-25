# `webhook` — signed event delivery

- **Source:** `micropython_port/webhook.py`
- **Import:** `import webhook`
- **Native FFI:** `_webhook` (`src/kernel/webhook.rs`)
- **Category:** Networking

## Overview

Registers HTTPS endpoints and sends signed events to them. The kernel checks
the `NetworkOut` permission on register, unregister and send, and refuses to
send a payload that is, or may be, patient data unless the script has the
`PhiWrite` permission. That check blocks what it cannot classify, so a harmless
payload can be refused too. A refusal is a return value, never an exception.
A `webhook.py` in the app's own folder or in `/packages` is imported instead of
this one.

## Functions

| Call | Returns | Notes |
|---|---|---|
| `register(endpoint_id, url)` | `True` / `False` | `url` up to 512 bytes; `False` for an id that is registered (unregister it first) |
| `unregister(endpoint_id)` | `True` / `False` | |
| `count()` | int | Registered endpoints |
| `send(endpoint_id, event_type, payload, user_id=0)` | `True` / `False` | `payload`: bytes or text; a dict, list or tuple is sent as JSON |
| `sign(payload, user_id=0)` | 32 bytes or `None` | HMAC-SHA256 with the device's webhook key |
| `encrypt(payload, user_id=0)` | bytes or `None` | |
| `decrypt(data, user_id=0)` | bytes or `None` | |

`user_id` is the number written to the audit log.

## Example

```python
import webhook
if webhook.register(1, 'https://example.org/hook'):
    if not webhook.send(1, 'door', {'state': 'open'}):
        print('not sent')
```
