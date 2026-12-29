"""What this app keeps across a crash or a restart, and its sign of life.

    from app import restore, save, alive

    old = restore()              # None at the first start
    state = old.state if old else {"bed": 2}
    if old:
        print("from before the restart:", old.when)     # always show the time

    save(state)                  # whole or not at all
    alive()                      # only with `on-hang` in app.profile

What is allowed says the file ``app.profile`` beside ``main.py``:
``state none|memory <KiB>|disk <KiB>`` and ``on-hang <seconds>``.  It works in
``app run <name>`` and in the startup app, not at the Python prompt.

A restored value is an OLD value.  Never show it as a live measurement: show
``old.when`` with it until a new one has arrived.
"""
import json
import sys

import _app

_NONE = (
    "no state is kept for this run: start it with `app run <name>` and put "
    "`state memory <KiB>` or `state disk <KiB>` into its app.profile"
)


class NotKept(Exception):
    """The state was not saved; the one saved before is still there."""


class Restored:
    """state: what ``save`` got; saved_at: Unix seconds or None when the clock
    was not set; age: seconds since then or None; when: both as text."""

    def __init__(self, state, saved_at, age):
        self.state = state
        self.saved_at = saved_at
        self.age = age
        self.when = _when(saved_at, age)

    def __repr__(self):
        return "<app.Restored, saved %s>" % self.when


def _when(saved_at, age):
    if saved_at is None and age is None:
        return "at an unknown time"
    parts = []
    if saved_at is not None:
        days, rest = divmod(saved_at, 86400)
        # Civil date from days since 1970 (Howard Hinnant's algorithm).
        z = days + 719468
        era = z // 146097
        doe = z - era * 146097
        yoe = (doe - doe // 1460 + doe // 36524 - doe // 146096) // 365
        doy = doe - (365 * yoe + yoe // 4 - yoe // 100)
        mp = (5 * doy + 2) // 153
        month = mp + 3 if mp < 10 else mp - 9
        year = yoe + era * 400 + (1 if month <= 2 else 0)
        parts.append("%04d-%02d-%02d %02d:%02d:%02d UTC" % (
            year, month, doy - (153 * mp + 2) // 5 + 1,
            rest // 3600, rest // 60 % 60, rest % 60))
    if age is not None:
        parts.append("%d s ago" % age if age < 120 else "%d min ago" % (age // 60))
    return ", ".join(parts)


def _call(op, data=b""):
    try:
        return _app.call(op, data)
    except OSError as e:
        code = e.args[0] if e.args else 0
        if code == 27:
            raise NotKept("the state is larger than app.profile allows")
        if code == 28:
            raise NotKept("the device keeps the state of 16 apps already")
        if code == 13:
            raise NotKept("not for a script of the agent")
        if code == 19:
            raise NotKept(_NONE)
        raise


def save(state):
    """Keep ``state`` (anything ``json.dumps`` takes) in place of the last one.

    In memory at once; with ``state disk`` also on storage, at most every 5
    seconds and when the app ends.  Raises NotKept."""
    _call(0, json.dumps(state).encode())


def restore():
    """The state saved last, as Restored, or None.  Also None after the app's
    code changed, and after a state was set aside."""
    try:
        raw = _call(1)
    except NotKept:
        return None
    if not raw:
        return None
    at = int.from_bytes(raw[:8], "little")
    # All ones = unknown; as a number that does not fit this Python's integers.
    age = None if raw[8:16] == b"\xff" * 8 else int.from_bytes(raw[8:16], "little")
    return Restored(json.loads(raw[16:].decode()), at or None, age)


def alive():
    """Say that the app still works.  With ``on-hang 30`` the device stops the
    startup app after 30 seconds without this and starts it again.  Call it
    where the real work is done, not in a timer of its own.

    With `main` lines in app.profile every entry that runs has to call it: the
    device hears of it when all have, so one entry cannot hide a stuck one."""
    mains = sys.modules.get("_appmains")
    if mains is None or mains.alive():
        _call(2)


def forget():
    """Delete the saved state, for example when a patient is discharged."""
    _call(3)
