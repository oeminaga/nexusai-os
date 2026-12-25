"""Ask a hospital's records about one patient, in plain words.

    import records
    r = records.ask("Last potassium of Miller, born 1980-01-31?", server="ehr")
    r.answer, r.by, r.patient, r.records, r.notes

For a signed app only, one that an Admin of the hospital approved for this
server: ``medical app allow <app> ask server=<name>``.  The device's own model
picks the kind of record and words the answer; the device makes the look-ups
and checks the sentence against the records.  At its end the device writes the
time of each record it is about: ``(record of 2026-12-20 08:00 UTC)`` or
``(the record has no time)``.  Keep it: the value may be older than you think.

PATIENT DATA: never print, log or save what you are given, nor the question.
Show ``notes`` together with the answer.
"""
import medchan

_QUESTION_MAX = 1000


class NotAllowed(Exception):
    """This call may not be made.  The text is the reason and the next step;
    asking again does not help before somebody does that step."""


class Unavailable(Exception):
    """Not possible now: no model, a clinician's session, no server ..."""


class Answer:
    """What one question gave.

    answer   one sentence with the time of its record, or None
    by       "model" or "device": who worded it; None without an answer
    patient  the patient's record in one line, or None when none was found
    records  the records that were read, one line each
    notes    what was read, its limits and, without an answer, why
    """

    def __init__(self):
        self.answer = None
        self.by = None
        self.patient = None
        self.records = []
        self.notes = []

    def __repr__(self):
        # An answer that is printed by mistake must not put a patient on the
        # console.
        return "<records.Answer>"


def _raise(kind, reason):
    if kind == "cancelled":
        raise KeyboardInterrupt
    if kind == "not-allowed":
        raise NotAllowed(reason)
    raise Unavailable(reason)


def _reply(raw):
    out = Answer()
    for rec in medchan.records(raw):
        t = rec.get("t")
        if t == "none":
            _raise(rec.get("kind"), rec.get("reason", ""))
        elif t == "answer":
            out.answer = rec.get("text")
            out.by = rec.get("by")
            out.patient = rec.get("patient")
        elif t == "record":
            out.records.append(rec.get("text", ""))
        elif t == "note":
            out.notes.append(rec.get("text", ""))
    return out


def ask(question, server):
    """One question about one patient.  It stands alone and holds the
    patient's id (``patient=<id>``) or name and birth date
    (``born 1980-01-31``).  Blocks until answered; Ctrl-C stops it."""
    # Fixed texts: an exception is printed, a question must not be.
    for value, what in ((question, "question"), (server, "server")):
        if not isinstance(value, str) or not value.strip():
            raise ValueError(what + ": a text is needed")
        for c in value:
            if ord(c) < 32 or 127 <= ord(c) < 160:
                raise ValueError(what + ": one line, no control characters")
    if len(bytes(question, "utf-8")) > _QUESTION_MAX:
        raise ValueError("question: at most %d bytes" % _QUESTION_MAX)
    why = None
    try:
        raw = medchan.proto(medchan.APP_ASK, server + "\x1f" + question)
    except RuntimeError:
        # From inside the tick of a running model or voice call.
        why = "a model or voice call is running; ask when it has ended"
    except OSError as e:
        if e.args and e.args[0] == 19:  # ENODEV
            why = "not in this image (feature medical-remote)"
        else:
            why = "the device could not read the question"
    if why:
        raise Unavailable(why)
    return _reply(raw)
