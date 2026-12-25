# Message channels on the kernel's medical listeners (2026-12-06).
#
# The kernel owns the connection: the listener, TLS 1.3, the mandatory
# client certificate, framing and the protocol replies.  A script only
# reads whole messages and hands whole messages back.  Use it through
# mllp.open(), ieee11073.open() or dicom.open().
#
# An operator must enable the listener first (Admin sign-in, local console):
#     medstream enable mllp --by <user> <password> <code>
import _medchan
import time

MLLP = 0
IEEE11073 = 1
DICOM = 2
FHIR = 3  # change notices, not a listener (fhir.open())

_HEX = "0123456789abcdef"


def _hex(raw):
    out = []
    for b in raw:
        out.append(_HEX[b >> 4])
        out.append(_HEX[b & 15])
    return "".join(out)


class Message:
    """One whole protocol message.

    data -- bytes: HL7 message without MLLP framing, one 11073 APDU, or a
            DICOM stored-object notice (JSON: path, sop_class, sop_instance,
            size).
    peer -- str: SHA-256 fingerprint (64 hex chars) of the client
            certificate the kernel verified.
    conn -- int: handle of the peer's connection, for Channel.send().
    """

    def __init__(self, data, conn, peer):
        self.data = data
        self.conn = conn
        self.peer = peer

    def __repr__(self):
        return "Message(len=%d, peer=%s..., conn=%d)" % (
            len(self.data), self.peer[:8], self.conn)


class Channel:
    """A reader on one listener.  One reader per listener at a time."""

    def __init__(self, kind):
        _medchan.open(kind)
        self._kind = kind
        self._open = True

    def recv(self, timeout=None):
        """Next message, or None after ``timeout`` seconds.

        timeout=None waits until a message arrives (Ctrl-C interrupts);
        timeout=0 polls once.  On MLLP the kernel sends the sender its
        "accepted" (AA) at the moment this returns the message.
        """
        waited = 0
        limit = None if timeout is None else int(timeout * 1000)
        while True:
            got = _medchan.recv(self._kind)
            if got is not None:
                return Message(got[0], got[1], _hex(got[2]))
            if limit is not None and waited >= limit:
                return None
            time.sleep_ms(10)
            waited += 10

    def send(self, conn, data):
        """Send one whole message to a connected, authenticated peer.

        Raises OSError: EAGAIN (11) when the peer has not answered the
        previous message yet or an earlier send is still going out,
        EMSGSIZE (90) over 64 KiB, ENOTCONN (107) when the peer left.
        """
        if not isinstance(data, (bytes, bytearray)):
            data = str(data).encode("utf-8")
        _medchan.send(self._kind, conn, bytes(data))

    def peers(self):
        """[(conn, peer_fingerprint)] for the peers connected right now."""
        return [(c, _hex(p)) for (c, p) in _medchan.peers(self._kind)]

    def status(self):
        dropped, pending = _medchan.status(self._kind)
        return {"dropped": dropped, "pending": pending}

    def close(self):
        if self._open:
            self._open = False
            _medchan.close(self._kind)

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()
        return False


def open(kind):
    """Attach to a listener.  PermissionError when the operator has not
    enabled it; OSError(EBUSY) when another reader is attached;
    OSError(ENODEV) when the listener is not running."""
    return Channel(kind)


# ── The kernel's parsers and checkers (2026-12-12) ──────────────────────────
#
# _medchan.proto(op, data) runs the SAME code the listeners use, so a script
# never carries its own HL7 / DICOM / 11073 parser.  Replies are flat
# records: fields "key=value" separated by 0x1F, records by 0x1E.  A value
# never holds a control character (the kernel replaces them), so no escaping
# exists.  Used through fhir.py, hl7.py, dicom.py and ieee11073.py.

FHIR_PROFILE = 1
FHIR_VALIDATE = 2
HL7_PARSE = 3
DICOM_INFO = 4
PHD_DECODE = 5
HL7_KEPT = 6
PHD_KEPT = 7
DICOM_KEPT = 8
REMOTE_FHIR = 9
REMOTE_HL7 = 10
FHIR_KEPT = 11
APP_ASK = 12
APP_OFFERED = 13
APP_SEND = 14
APP_OPEN = 15

_INT_KEYS = (
    "ids_sent", "has_obr", "value_omitted", "value_len", "value_more", "age_s",
    "dataset_offset", "person", "handle", "code", "unit", "mantissa", "exponent",
    "event_type", "invoke_id", "confirmed", "skipped", "config", "more",
)


def proto(op, data=b""):
    """Raw reply bytes of one kernel operation."""
    if not isinstance(data, (bytes, bytearray)):
        data = bytes(str(data), "utf-8")
    return _medchan.proto(op, bytes(data))


def proto_remote(op, server, words, params):
    """Ask a hospital's server; used by fhir.py and hl7.py.  For a signed app
    with an Admin's approval of the right `search` (2026-12-24)."""
    parts = [server] + words
    for k in params:
        v = params[k]
        # A date range is two values of the same parameter.
        for one in (v if isinstance(v, (list, tuple)) else (v,)):
            parts.append("%s=%s" % (k, one))
    for p in parts:
        if "\x1f" in p:
            raise ValueError("control character in a search")
    raw = proto(op, "\x1f".join(parts))
    # The device says why it refused; a reply with records never starts so.
    if raw[:6] == b"t=none":
        why = "refused"
        for rec in records(raw):
            why = rec.get("reason") or why
        raise OSError(1, why)  # EPERM
    return raw


def records(raw):
    """Decode a flat-record reply into a list of dicts.  The record type is
    under "t".  Raises ValueError(reason) for a kernel refusal."""
    out = []
    if not raw:
        return out
    for rec in str(raw, "utf-8").split("\x1e"):
        d = {}
        for f in rec.split("\x1f"):
            i = f.find("=")
            if i < 0:
                continue
            k, v = f[:i], f[i + 1:]
            d[k] = int(v) if k in _INT_KEYS else v
        out.append(d)
    if out and out[0].get("t") == "error":
        raise ValueError(out[0].get("reason", "refused"))
    return out
