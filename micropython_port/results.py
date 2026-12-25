"""Send a device's readings to a patient's record in a hospital's EHR.

    import results
    for d in results.offered("ehr"):
        ...                      # d.device, d.label, d.readings, d.left_out
    out = results.send("ehr", patient="12345", family="Smith", birth="1980-01-31",
                       device=d.device, readings=[r.n for r in d.readings])
    out.outcome                  # "accepted", "refused", "not-sent", "unknown"

For a signed app only, one that an Admin of the hospital approved for this
server: ``medical app allow <app> send server=<name>``.  The device asks a
clinician to sign in, shows patient and values, and sends after a typed "yes".
With ``unattended=True`` nobody is asked: that needs its own approval
(``send-unattended``), and the message says that nobody checked the values.

PATIENT DATA: never print, log or save patient, name, birth date or values.
After "unknown" do not send again: a clinician checks the EHR first.
"""
import sys
import medchan

OUTCOMES = ("accepted", "refused", "not-sent", "unknown")
_DAYS = (31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31)


class NotAllowed(Exception):
    """This call may not be made.  The text is the reason and the next step;
    nothing was sent."""


class NotOffered(Exception):
    """A reading cannot be sent: too old, already sent, of another device, or
    named twice.  Nothing was sent; ask ``offered`` again."""


class Reading:
    """n: its number for ``send``; name, value: text; at: time (UTC);
    stamped: the measuring device's own time, not the time of receipt."""

    def __init__(self, rec):
        self.n = int(rec["n"])
        self.name = rec.get("name", "")
        self.value = rec.get("value", "")
        self.at = rec.get("at", "")
        self.stamped = rec.get("stamped") == "1"

    def __repr__(self):
        return "<results.Reading %d>" % self.n


class Device:
    """device: its id for ``send``; label: the Admin's name for it;
    readings: what can be sent; left_out: [(reason, how many)]."""

    def __init__(self, rec):
        self.device = rec.get("device", "")
        self.label = rec.get("label", "")
        self.readings = []
        self.left_out = []

    def __repr__(self):
        return "<results.Device %s>" % self.device


class Sent:
    """What became of one send.

    outcome    "accepted", "refused" (by the server), "not-sent", or "unknown":
               it may have arrived, and a clinician has to look
    reference  the message's own number, "" without one
    why        the reason in fixed words, "" when accepted
    n          number for ``medical send retry|discard``, only when "unknown"
    """

    def __init__(self, rec):
        self.outcome = rec.get("outcome")
        self.reference = rec.get("reference", "")
        self.why = rec.get("why", "")
        n = rec.get("n")
        self.n = int(n) if n else None
        if self.outcome not in OUTCOMES:
            # Never "not sent" by mistake: that invites a second send.
            self.outcome = "unknown"
            self.why = "the device's answer could not be read (medical send status)"

    def __repr__(self):
        return "<results.Sent %s>" % self.outcome


def _text(value, what):
    # Fixed texts: an exception is printed, a patient must not be.
    if not isinstance(value, str) or not value.strip():
        raise ValueError(what + ": a text is needed")
    for c in value:
        if ord(c) < 32 or 127 <= ord(c) < 160:
            raise ValueError(what + ": one line, no control characters")
    if len(bytes(value, "utf-8")) > 128:
        raise ValueError(what + ": at most 128 bytes")
    return value


def _day(value):
    _text(value, "birth")
    ok = len(value) == 10 and value[4] == "-" and value[7] == "-"
    digits = value[:4] + value[5:7] + value[8:]
    for c in digits:
        ok = ok and "0" <= c <= "9"
    if ok:
        y, m, d = int(value[:4]), int(value[5:7]), int(value[8:])
        leap = m == 2 and y % 4 == 0 and (y % 100 != 0 or y % 400 == 0)
        ok = 1 <= m <= 12 and 1 <= d <= _DAYS[m - 1] + (1 if leap else 0)
    if not ok:
        raise ValueError("birth: a day as YYYY-MM-DD is needed")
    return value


def _numbers(readings):
    if not isinstance(readings, (list, tuple)) or not readings:
        raise ValueError("readings: a list of reading numbers is needed")
    out = []
    for n in readings:
        if not isinstance(n, int) or isinstance(n, bool) or n < 0:
            raise ValueError("readings: a list of reading numbers is needed")
        if str(n) in out:
            raise ValueError("readings: the same number twice")
        out.append(str(n))
    return out


def _call(op, data):
    why = None
    try:
        raw = medchan.proto(op, data)
    except RuntimeError:
        # From inside the tick of a running model or voice call.
        why = "a model or voice call is running; try again when it has ended"
    except OSError as e:
        if e.args and e.args[0] == 19:  # ENODEV
            why = "not in this image (feature medical-send)"
        else:
            why = "the device could not read the call"
    if why:
        raise NotAllowed(why)
    recs = medchan.records(raw)
    for rec in recs:
        if rec.get("t") == "none":
            kind = NotOffered if rec.get("kind") == "not-offered" else NotAllowed
            raise kind(rec.get("reason", ""))
    return recs


def offered(server):
    """What could be sent to ``server`` now: a list of ``Device``."""
    out = []
    for rec in _call(medchan.APP_OFFERED, _text(server, "server")):
        t = rec.get("t")
        if t == "device":
            out.append(Device(rec))
        elif t == "reading" and out:
            out[-1].readings.append(Reading(rec))
        elif t == "left" and out:
            out[-1].left_out.append((rec.get("reason", ""), int(rec.get("count", "0"))))
    return out


def send(server, patient, family, birth, device, readings, unattended=False):
    """Send readings of one device to one patient's record.

    ``patient`` is the id in the hospital's system; ``family`` and ``birth``
    (YYYY-MM-DD) must be those of the same record.  Blocks until a clinician
    has answered on the device and the server has replied."""
    if unattended is not True and unattended is not False:
        raise ValueError("unattended: True or False")
    words = [_text(server, "server"), "unattended" if unattended else "confirm",
             _text(patient, "patient"), _text(family, "family"), _day(birth),
             _text(device, "device")] + _numbers(readings)
    # Made here: from the call on, no memory means that it may have been sent.
    data = bytes("\x1f".join(words), "utf-8")
    try:
        for rec in _call(medchan.APP_SEND, data):
            if rec.get("t") == "sent":
                return Sent(rec)
        return Sent({})
    except MemoryError:
        return Sent({"outcome": "unknown",
                     "why": "no memory for the device's answer (medical send status)"})
    finally:
        # The device's panel was on the screen.
        app = getattr(sys.modules.get("gui"), "_current_app", None)
        if app is not None:
            app.invalidate()


def unconfirmed():
    """How many sends of this device have no known outcome."""
    for rec in _call(medchan.APP_OPEN, ""):
        if rec.get("t") == "unconfirmed":
            return int(rec.get("n", "0"))
    return 0
