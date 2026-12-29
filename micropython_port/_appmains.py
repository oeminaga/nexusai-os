"""The `main` entries of app.profile (2026-12-29); not for apps to import.

    main monitor            when it ends, the app ends (on-exit / on-crash)
    main logger restart     starts again by itself
    main greeting stop      may end, the others go on

The kernel adds `_appmains.run()` after the last line of the app's main.py
(`app_state::with_mains`).  Each entry is `async def main()` in its own file.
They take turns on ONE thread: an entry that never awaits holds up all others.
"""
import asyncio
import sys

import _app

try:
    from time import ticks_ms as _ticks, ticks_diff as _tdiff
except ImportError:  # CPython (host tests)
    _ticks = asyncio._ticks
    _tdiff = asyncio._tdiff

_SECOND = 1000          # ms; shorter in the host tests
_FIRST_WAIT = 5         # seconds until an entry starts again, doubled up to
_LONGEST_WAIT = 60      # this; a run at least this long starts from 5 again

_parts = []


class _Part:
    """One entry and every task that was started by it."""

    def __init__(self, name, rule):
        self.name = name
        self.rule = rule
        self.start = None
        self.tasks = []
        self.on = False
        self.seen = False

    def adopt(self, task):
        self.tasks = [t for t in self.tasks if not t.done()]
        self.tasks.append(task)


def alive():
    """`app.alive()` was called.  True = every running entry has called it since
    the last True.  A call from outside the entries counts for none."""
    if not _parts:
        return True             # still in main.py
    task = asyncio.current_task()
    part = task._part if task is not None else None
    if part is None:
        return False
    part.seen = True
    for p in _parts:
        if p.on and not p.seen:
            return False
    for p in _parts:
        p.seen = False
    return True


def _say(part, text, error=None):
    print("app: main", part.name, text)
    if error is not None:
        show = getattr(sys, "print_exception", None)
        if show:
            show(error)
        else:
            print(repr(error))


async def _stop(part):
    """Cancel what is left of the entry; False = something would not end."""
    for _ in range(200):
        left = [t for t in part.tasks if not t.done()]
        if not left:
            return True
        for t in left:
            t._watched = True
            t.cancel()
        await asyncio.sleep_ms(_SECOND // 100)
    return False


async def _once(part):
    """Run the entry to its end; the error it ended with, or None."""
    coro = part.start()
    if not asyncio._is_coro(coro):
        raise TypeError("%s.py: main() must be `async def main()`" % part.name)
    part.seen = False
    part.on = True
    task = asyncio.create_task(coro, name=part.name)
    task._part = part
    task._watched = True
    part.adopt(task)
    await asyncio._until_done(task)
    part.on = False
    if not await _stop(part):
        # A second start would leave two of them at work.
        raise RuntimeError("main %s: a task of it does not stop when cancelled" % part.name)
    return None if task.cancelled() else task._exception


async def _pause(seconds):
    for _ in range(seconds):
        if not any(p.on for p in _parts):
            # Nobody is there to call alive(), and nothing hangs.
            _app.call(2, b"")
        await asyncio.sleep_ms(_SECOND)


async def _keep(part):
    """An entry by its rule.  Returns when it stays ended, with its error."""
    wait = _FIRST_WAIT
    while True:
        began = _ticks()
        error = await _once(part)
        if part.rule != "restart":
            if part.rule == "stop":
                _say(part, "failed and stays ended" if error else "ended", error)
            return error
        if _tdiff(_ticks(), began) >= _LONGEST_WAIT * _SECOND:
            wait = _FIRST_WAIT
        _say(part, "%s; it starts again in %d s" % ("failed" if error else "ended", wait), error)
        await _pause(wait)
        wait = min(wait * 2, _LONGEST_WAIT)


async def _all():
    left = [(p, asyncio.create_task(_keep(p), name=p.name)) for p in _parts]
    first = None
    try:
        while left:
            await asyncio.wait([t for _, t in left], return_when=asyncio.FIRST_COMPLETED)
            for part, task in [x for x in left if x[1].done()]:
                error = task.result()
                if part.rule == "app":
                    if error is not None:
                        raise error
                    return
                first = first or error
            left = [x for x in left if not x[1].done()]
        if first is not None:
            raise first         # nothing runs any more, and not all went well
    finally:
        # Their `finally` blocks run, also when another one ended the app.
        for part in _parts:
            part.on = False
        for _, task in left:
            task._watched = True
            task.cancel()
        for part in _parts:
            await _stop(part)


def run():
    entries = [line.split() for line in bytes(_app.call(4, b"")).decode().split("\n")]
    parts = []
    # All are imported before the first one runs: a mistake shows at once.
    for name, rule in entries:
        part = _Part(name, rule)
        part.start = getattr(__import__(name), "main", None)
        if part.start is None:
            raise AttributeError(
                "app.profile: main %s: no `async def main()` in %s.py, or a module of the OS has this name"
                % (name, name))
        parts.append(part)
    _parts[:] = parts
    try:
        asyncio.run(_all())
    finally:
        _parts[:] = []
