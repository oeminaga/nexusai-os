# audit - the device's audit log (`_audit`).
#
# A script may only write the agent action names in ACTIONS; the kernel drops
# any other name without a word, so log() refuses it here instead.  Only a
# checksum of `resource` is stored.  Never put patient data in it.
import struct
import _audit

ACTIONS = (
    'agent_request',
    'agent_tool_created',
    'agent_tool_reused',
    'agent_tool_rejected',
    'agent_tool_hash_mismatch',
    'agent_tool_write_failed',
    'agent_tool_tampered',
    'agent_tool_run',
    'agent_tool_removed',
)

RESULTS = ('success', 'failure', 'denied')


def log(action, resource, ok=True):
    # The kernel accepts a reason after agent_tool_rejected.
    if action not in ACTIONS and not action.startswith('agent_tool_rejected'):
        raise ValueError('not an action a script may log: ' + str(action))
    if len(bytes(resource, 'utf-8')) > 256:
        raise ValueError('resource is longer than 256 bytes')
    _audit.log(action, resource, 1 if ok else 0)


def count():
    return _audit.count()


def export(max_entries=64):
    # The newest entries as dicts; None when refused (needs the RbacChange
    # permission) or when there is nothing to export.
    raw = _audit.export(max_entries)
    if raw is None:
        return None
    rows = []
    for i in range(0, len(raw), 16):
        tick, user, crc, action, result = struct.unpack('<IIIBB', raw[i:i + 14])
        rows.append({
            'tick': tick,
            'user_id': user,
            'data_hash': crc,
            'action': action,
            'result': RESULTS[result] if result < len(RESULTS) else result,
        })
    return rows
