# `audit` — the device's audit log

- **Source:** `micropython_port/audit.py`
- **Import:** `import audit`
- **Native FFI:** `_audit`
- **Category:** System

## Overview

Counts and exports audit entries and adds the few entries a script may write.
A script can write **only** the agent action names in `audit.ACTIONS`; this is
not a general application log. An `audit.py` in the app's own folder or in
`/packages` is imported instead of this one.

## Constants

| Name | Meaning |
|---|---|
| `ACTIONS` | The action names `log` accepts |
| `RESULTS` | `('success', 'failure', 'denied')` |

## Functions

### `log(action, resource, ok=True)`

Adds an entry. `action` is one of `ACTIONS`, or `agent_tool_rejected` followed
by a reason; anything else raises `ValueError`. `resource` is text of at most
256 bytes. Only its CRC32 is stored; never put patient data in it.

### `count()`

Number of entries logged.

### `export(max_entries=64)`

The most recent entries, 1 to 4096, as a list of dicts:

| Key | Meaning |
|---|---|
| `tick` | Order counter, not a clock time |
| `user_id` | User the entry belongs to |
| `data_hash` | CRC32 stored with the entry |
| `action` | Action number |
| `result` | One of `RESULTS` |

Returns `None` when there is nothing to export or the script lacks the
`RbacChange` permission, which a normal script does not have.

## Example

```python
import audit
audit.log('agent_tool_run', 'report-builder', ok=True)
print(audit.count())
```
