# asyncio -- cooperative tasks for NexusAI OS device Python
#
# 2026-12-14: a real scheduler.  `async def`, `await`, `async with` and
# `async for` are compiled in (MICROPY_PY_ASYNC_AWAIT=1) and this module runs
# the coroutines:
#
#     import asyncio
#
#     async def blink():
#         while True:
#             toggle()
#             await asyncio.sleep(0.5)
#
#     async def main():
#         asyncio.create_task(blink())
#         await asyncio.sleep(3)
#
#     asyncio.run(main())
#
# What it is, and is not:
#   - ONE thread.  Tasks take turns at every `await`; a task that never
#     awaits (a long loop, time.sleep) holds everything else up.
#   - No sockets or streams here (open_connection / start_server raise).
#   - Nothing outside Python can wake a task, so when every task waits and
#     no timer is pending, run() raises RuntimeError instead of hanging.
#   - Long kernel calls can give other tasks a turn: `asyncio._pump` is the
#     tick the voice calls take (`voice.aio`), run between two model tokens.
#
# The names follow CPython's asyncio.  Kept from the earlier synchronous
# module: Future, the *_nowait methods, `with lock:`, Task(plain_function)
# running at once.  Changed: Lock.acquire / Event.wait / Queue.get / put /
# Semaphore.acquire are awaitable now (they raised NotImplementedError).
#
# The module is written with plain generators (no `async def` inside), so
# the same file runs under CPython for the host tests.
#
# Constraints: no @property, no set(), no collections, no networking

_blist  = list
_blen   = len
_brange = range
_bstr   = str

try:
    from time import ticks_ms as _ticks, ticks_diff as _tdiff, sleep_ms as _sleep_ms
except ImportError:  # CPython (host tests)
    import time as _time
    def _ticks():        return int(_time.monotonic() * 1000)
    def _tdiff(a, b):    return a - b
    def _sleep_ms(ms):   _time.sleep(ms / 1000)

try:
    from types import coroutine as _coro   # CPython: make a generator awaitable
except ImportError:
    def _coro(fn): return fn               # MicroPython: it already is

# ─── Exceptions ──────────────────────────────────────────────────────────────

# CPython's CancelledError is a BaseException so a broad `except Exception`
# in a task cannot swallow a cancel; the same here.
class CancelledError(BaseException): pass
class TimeoutError(Exception):   pass
class InvalidStateError(Exception): pass
class IncompleteReadError(EOFError): pass
class LimitOverrunError(Exception): pass
class SendfileNotAvailableError(Exception): pass
class QueueFull(Exception):  pass
class QueueEmpty(Exception): pass

# ─── Scheduler state ─────────────────────────────────────────────────────────

_ready    = []      # tasks to step, in order
_sleepers = []      # [start_ticks, ms, task, park]
_stack    = []      # tasks being stepped right now (nested by _pump)
_running  = False


def _is_coro(x):
    return hasattr(x, 'send') and hasattr(x, 'throw')


# ─── Future / Task ───────────────────────────────────────────────────────────

PENDING   = 'PENDING'
RUNNING   = 'RUNNING'
CANCELLED = 'CANCELLED'
FINISHED  = 'FINISHED'

class Future:
    """A result that arrives later.  `await future` waits for it."""

    def __init__(self, loop=None):
        self._state     = PENDING
        self._result    = None
        self._exception = None
        self._callbacks = []

    def result(self):
        if self._state == PENDING:   raise InvalidStateError("Future not done")
        if self._state == CANCELLED: raise CancelledError()
        if self._exception:          raise self._exception
        return self._result

    def exception(self):
        if self._state == PENDING:   raise InvalidStateError("Future not done")
        if self._state == CANCELLED: raise CancelledError()
        return self._exception

    def done(self):      return self._state != PENDING
    def cancelled(self): return self._state == CANCELLED

    def _finish(self, state):
        self._state = state
        cbs = self._callbacks
        self._callbacks = []
        for cb in cbs: cb(self)

    def set_result(self, result):
        if self._state != PENDING:
            raise InvalidStateError("Future already done")
        self._result = result
        self._finish(FINISHED)

    def set_exception(self, exc):
        if self._state != PENDING:
            raise InvalidStateError("Future already done")
        self._exception = exc
        self._finish(FINISHED)

    def cancel(self, msg=None):
        if self._state == PENDING:
            self._finish(CANCELLED)
            return True
        return False

    def add_done_callback(self, fn):
        if self._state != PENDING:
            fn(self)
        else:
            self._callbacks.append(fn)

    def remove_done_callback(self, fn):
        self._callbacks = [c for c in self._callbacks if c != fn]

    def __iter__(self):
        while self._state == PENDING:
            yield self
        return self.result()

    __await__ = __iter__

    def __repr__(self):
        return 'Future(state={})'.format(self._state)


class Task(Future):
    """A coroutine being run by the scheduler.  `await task` gives its result.

    `Task(plain_function)` (no coroutine) calls the function at once, as the
    earlier synchronous module did."""

    def __init__(self, coro, loop=None, name=None):
        Future.__init__(self, loop)
        self._name    = name or getattr(coro, '__name__', 'task')
        self._coro    = None
        self._park    = 0       # bumped at every park and wake: stale wakes are ignored
        self._throw   = None    # exception to raise into the coroutine at its next turn
        self._watched = False   # somebody collects the result (gather, wait_for)
        # The `main` entry of app.profile this task belongs to (`_appmains`,
        # 2026-12-29): a task started by a task of an entry is the entry's too.
        self._part    = _stack[-1]._part if _stack else None
        if self._part is not None:
            self._part.adopt(self)
        if _is_coro(coro):
            self._coro = coro
            _ready.append(self)
        else:
            try:
                self.set_result(coro())
            except Exception as e:
                self.set_exception(e)

    def cancel(self, msg=None):
        """Raise CancelledError inside the task at its next turn."""
        if self.done():
            return False
        if self._coro is None:
            return Future.cancel(self)
        self._throw = CancelledError()
        self._park += 1
        if self not in _ready and self not in _stack:
            _ready.append(self)
        return True

    def get_name(self):       return self._name
    def set_name(self, name): self._name = _bstr(name)
    def get_coro(self):       return self._coro

    def __repr__(self):
        return 'Task({}, state={})'.format(self._name, self._state)


def _wake(task, park):
    if task._park == park and not task.done():
        task._park += 1
        _ready.append(task)


def _park_task(task, what):
    task._park += 1
    park = task._park
    if task._throw is not None or what is None:
        _ready.append(task)
    elif isinstance(what, Future):
        what.add_done_callback(lambda f, t=task, p=park: _wake(t, p))
    elif isinstance(what, int):
        _sleepers.append([_ticks(), what, task, park])
    else:
        task._throw = TypeError("asyncio: cannot await {}".format(type(what)))
        _ready.append(task)


def _step(task):
    _stack.append(task)
    try:
        if task._throw is not None:
            exc = task._throw
            task._throw = None
            what = task._coro.throw(exc)
        else:
            what = task._coro.send(None)
    except StopIteration as e:
        _stack.pop()
        task._coro = None
        Future.set_result(task, getattr(e, 'value', None))
        return
    except CancelledError:
        _stack.pop()
        task._coro = None
        task._finish(CANCELLED)
        return
    except Exception as e:
        _stack.pop()
        task._coro = None
        unseen = not task._callbacks and not task._watched
        Future.set_exception(task, e)
        if unseen:
            print("asyncio: task", task._name, "failed:", repr(e))
        return
    except BaseException:
        # Ctrl-C and friends end the whole run.
        _stack.pop()
        raise
    _stack.pop()
    _park_task(task, what)


def _pass():
    """Give every ready task one turn.  Returns how many ran."""
    if _sleepers:
        now = _ticks()
        keep = []
        for s in _sleepers:
            task = s[2]
            if task._park != s[3] or task.done():
                continue
            if _tdiff(now, s[0]) >= s[1]:
                task._park += 1
                _ready.append(task)
            else:
                keep.append(s)
        _sleepers[:] = keep
    n = _blen(_ready)
    ran = 0
    for _ in _brange(n):
        if not _ready:
            break
        task = _ready.pop(0)
        if not task.done():
            _step(task)
            ran += 1
    return ran


def _pump():
    """One turn for the other tasks, from inside a long call.

    The tick the voice calls take (`audio.answer(..., tick=asyncio._pump)`):
    the kernel calls it between two model tokens.  Does nothing when no
    loop is running."""
    if _running:
        _pass()


def _idle():
    if _ready:
        return
    if not _sleepers:
        raise RuntimeError(
            "asyncio: every task is waiting and nothing can wake them")
    now = _ticks()
    wait = 10
    for s in _sleepers:
        left = s[1] - _tdiff(now, s[0])
        if left < wait:
            wait = left
    if wait > 0:
        _sleep_ms(wait)


def run(main, *args, debug=False):
    """Run the coroutine `main` until it finishes; return its result.

    Tasks it started that are still running when it ends are stopped."""
    global _running
    if _running:
        raise RuntimeError("asyncio.run() cannot be called from a running event loop")
    if not _is_coro(main):
        raise TypeError("asyncio.run() needs a coroutine: run(main()), not run(main)")
    _running = True
    task = Task(main)
    task._watched = True
    try:
        while not task.done():
            if not _pass():
                _idle()
        return task.result()
    finally:
        left = _ready[:] + [s[2] for s in _sleepers]
        _ready[:] = []
        _sleepers[:] = []
        _stack[:] = []
        _running = False
        for t in left:
            c = t._coro
            t._coro = None
            if c is not None:
                try:
                    c.close()
                except Exception:
                    pass


def create_task(coro, name=None):
    """Start `coro` as a task; it runs when the current task next awaits."""
    if not _is_coro(coro):
        raise TypeError("asyncio.create_task() needs a coroutine")
    return Task(coro, name=name)


def ensure_future(coro_or_future, loop=None):
    if isinstance(coro_or_future, Future):
        return coro_or_future
    return create_task(coro_or_future)


def current_task():
    return _stack[-1] if _stack else None


def all_tasks(loop=None):
    out = _ready[:]
    for s in _sleepers:
        if s[2] not in out: out.append(s[2])
    for t in _stack:
        if t not in out: out.append(t)
    return out


@_coro
def sleep_ms(delay, result=None):
    """Let other tasks run for `delay` milliseconds."""
    delay = int(delay)
    yield delay if delay > 0 else None
    return result


def sleep(delay, result=None):
    """Let other tasks run for `delay` seconds (0 = one turn)."""
    return sleep_ms(int(delay * 1000), result)


@_coro
def _until_done(fut):
    try:
        while not fut.done():
            yield fut
    except CancelledError:
        fut.cancel()
        raise


@_coro
def gather(*aws, return_exceptions=False):
    """Run them together; the list of results, in the order given."""
    tasks = [ensure_future(a) for a in aws]
    for t in tasks:
        t._watched = True
    out = []
    for t in tasks:
        yield from _until_done(t)
        if t.cancelled():
            err = CancelledError()
        else:
            err = t._exception
        if err is None:
            out.append(t._result)
        elif return_exceptions:
            out.append(err)
        else:
            raise err
    return out


@_coro
def wait_for_ms(aw, timeout_ms):
    fut = ensure_future(aw)
    fut._watched = True
    start = _ticks()
    try:
        while not fut.done():
            if _tdiff(_ticks(), start) >= timeout_ms:
                fut.cancel()
                while not fut.done():
                    yield None
                raise TimeoutError()
            yield 5
    except CancelledError:
        fut.cancel()
        raise
    return fut.result()


def wait_for(aw, timeout):
    """`await aw`, but at most `timeout` seconds: then it is cancelled and
    TimeoutError is raised.  `timeout=None` waits without a limit."""
    if timeout is None:
        fut = ensure_future(aw)
        fut._watched = True
        return _result_of(fut)
    return wait_for_ms(aw, int(timeout * 1000))


@_coro
def _result_of(fut):
    yield from _until_done(fut)
    return fut.result()


ALL_COMPLETED   = 'ALL_COMPLETED'
FIRST_COMPLETED = 'FIRST_COMPLETED'
FIRST_EXCEPTION = 'FIRST_EXCEPTION'

@_coro
def wait(fs, timeout=None, return_when=ALL_COMPLETED):
    """Wait for tasks; returns the lists (done, pending).  Raises nothing."""
    tasks = [ensure_future(f) for f in fs]
    for t in tasks:
        t._watched = True
    start = _ticks()
    ms = None if timeout is None else int(timeout * 1000)
    while True:
        done = [t for t in tasks if t.done()]
        if _blen(done) == _blen(tasks):
            break
        if done and return_when == FIRST_COMPLETED:
            break
        if return_when == FIRST_EXCEPTION:
            if [t for t in done if not t.cancelled() and t._exception is not None]:
                break
        if ms is not None and _tdiff(_ticks(), start) >= ms:
            break
        yield 5
    return done, [t for t in tasks if not t.done()]


def shield(aw):
    """Await `aw` so that cancelling the waiter does not cancel `aw`."""
    fut = ensure_future(aw)
    fut._watched = True
    return _shield(fut)


@_coro
def _shield(fut):
    while not fut.done():
        yield fut
    return fut.result()


# ─── Handle / TimerHandle ────────────────────────────────────────────────────

class Handle:
    def __init__(self, callback, args):
        self._callback = callback
        self._args     = args
        self._cancelled = False

    def cancel(self): self._cancelled = True
    def cancelled(self): return self._cancelled

    def _run(self):
        if not self._cancelled: self._callback(*self._args)

    def __repr__(self): return 'Handle({})'.format(
        getattr(self._callback, '__name__', '?'))

class TimerHandle(Handle):
    pass


_DONE = Future()
_DONE.set_result(None)


def _wake_one(waiters):
    while waiters:
        f = waiters.pop(0)
        if not f.done():
            f.set_result(True)
            return


@_coro
def _wait_turn(waiters):
    f = Future()
    waiters.append(f)
    while not f.done():
        yield f


# ─── Queue ───────────────────────────────────────────────────────────────────

class Queue:
    """FIFO queue.  `await q.get()` waits for an item, `await q.put(x)` for
    room; get_nowait / put_nowait never wait (QueueEmpty / QueueFull)."""

    def __init__(self, maxsize=0):
        self.maxsize  = maxsize
        self._items   = []
        self._getters = []
        self._putters = []
        self._open    = 0
        self._joiners = []

    def empty(self):    return _blen(self._items) == 0
    def full(self):     return self.maxsize > 0 and _blen(self._items) >= self.maxsize
    def qsize(self):    return _blen(self._items)

    def _put(self, item): self._items.append(item)
    def _get(self):       return self._items.pop(0)

    def put_nowait(self, item):
        if self.full(): raise QueueFull('QueueFull')
        self._put(item)
        self._open += 1
        _wake_one(self._getters)

    def get_nowait(self):
        if self.empty(): raise QueueEmpty('QueueEmpty')
        item = self._get()
        _wake_one(self._putters)
        return item

    @_coro
    def put(self, item):
        while self.full():
            yield from _wait_turn(self._putters)
        self.put_nowait(item)

    @_coro
    def get(self):
        while self.empty():
            yield from _wait_turn(self._getters)
        return self.get_nowait()

    def task_done(self):
        if self._open <= 0:
            raise ValueError("task_done() called too many times")
        self._open -= 1
        if self._open == 0:
            while self._joiners:
                _wake_one(self._joiners)

    @_coro
    def join(self):
        while self._open > 0:
            yield from _wait_turn(self._joiners)

    def __repr__(self):
        return 'Queue(maxsize={}, qsize={})'.format(self.maxsize, self.qsize())


class LifoQueue(Queue):
    """Last-in-first-out variant."""
    def _get(self): return self._items.pop()


class PriorityQueue(Queue):
    """Priority queue — items are (priority, value) tuples, lowest first."""
    def _put(self, item):
        self._items.append(item)
        # Simple insertion sort to maintain order (small queues on bare-metal)
        i = _blen(self._items) - 1
        while i > 0 and self._items[i] < self._items[i - 1]:
            self._items[i], self._items[i-1] = self._items[i-1], self._items[i]
            i -= 1


# ─── Lock / Event / Semaphore / Condition ────────────────────────────────────

class Lock:
    """One task at a time: `async with lock:` or `await lock.acquire()`."""

    def __init__(self):
        self._locked  = False
        self._waiters = []

    def locked(self):   return self._locked

    def acquire_nowait(self):
        if self._locked: raise Exception('LockAlreadyLocked')
        self._locked = True

    def release(self):
        if not self._locked:
            raise RuntimeError("Lock is not acquired")
        self._locked = False
        _wake_one(self._waiters)

    @_coro
    def acquire(self):
        while self._locked:
            yield from _wait_turn(self._waiters)
        self._locked = True
        return True

    @_coro
    def __aenter__(self):
        yield from self.acquire()
        return self

    @_coro
    def __aexit__(self, *_):
        self.release()
        # Makes this a generator (awaitable) without costing a turn.
        yield from _DONE.__iter__()

    def __enter__(self):  self.acquire_nowait(); return self
    def __exit__(self, *_): self.release()
    def __repr__(self): return 'Lock(locked={})'.format(self._locked)


class RLock(Lock):
    """Reentrant in the synchronous form (`with` / acquire_nowait)."""

    def __init__(self):
        Lock.__init__(self)
        self._depth = 0

    def acquire_nowait(self):
        self._locked = True
        self._depth += 1

    def release(self):
        if self._depth <= 0:
            raise RuntimeError("RLock not acquired")
        self._depth -= 1
        if self._depth == 0:
            self._locked = False
            _wake_one(self._waiters)


class Event:
    """A flag tasks can wait for: `await event.wait()`."""

    def __init__(self):
        self._flag    = False
        self._waiters = []

    def is_set(self):  return self._flag

    def set(self):
        self._flag = True
        while self._waiters:
            _wake_one(self._waiters)

    def clear(self):   self._flag = False

    @_coro
    def wait(self):
        while not self._flag:
            yield from _wait_turn(self._waiters)
        return True

    def __repr__(self): return 'Event(set={})'.format(self._flag)


class Condition:
    def __init__(self, lock=None):
        self._lock    = lock or Lock()
        self._waiters = []

    def acquire_nowait(self): self._lock.acquire_nowait()
    def acquire(self):        return self._lock.acquire()
    def release(self):        self._lock.release()
    def locked(self):         return self._lock.locked()

    def notify(self, n=1):
        for _ in _brange(n):
            _wake_one(self._waiters)

    def notify_all(self):
        while self._waiters:
            _wake_one(self._waiters)

    @_coro
    def wait(self):
        self._lock.release()
        try:
            yield from _wait_turn(self._waiters)
        finally:
            yield from self._lock.acquire()
        return True

    @_coro
    def wait_for(self, predicate):
        while not predicate():
            yield from self.wait()
        return True

    @_coro
    def __aenter__(self):
        yield from self._lock.acquire()
        return self

    @_coro
    def __aexit__(self, *_):
        self._lock.release()
        # Makes this a generator (awaitable) without costing a turn.
        yield from _DONE.__iter__()

    def __enter__(self):   self.acquire_nowait(); return self
    def __exit__(self, *_): self.release()


class Semaphore:
    def __init__(self, value=1):
        if value < 0: raise ValueError("Semaphore initial value must be >= 0")
        self._value   = value
        self._waiters = []

    def locked(self): return self._value == 0

    def release(self):
        self._value += 1
        _wake_one(self._waiters)

    def acquire_nowait(self):
        if self._value <= 0: raise Exception('SemaphoreEmpty')
        self._value -= 1

    @_coro
    def acquire(self):
        while self._value <= 0:
            yield from _wait_turn(self._waiters)
        self._value -= 1
        return True

    @_coro
    def __aenter__(self):
        yield from self.acquire()
        return self

    @_coro
    def __aexit__(self, *_):
        self.release()
        # Makes this a generator (awaitable) without costing a turn.
        yield from _DONE.__iter__()

    def __enter__(self):  self.acquire_nowait(); return self
    def __exit__(self, *_): self.release()
    def __repr__(self): return 'Semaphore(value={})'.format(self._value)


class BoundedSemaphore(Semaphore):
    def __init__(self, value=1):
        Semaphore.__init__(self, value)
        self._bound = value

    def release(self):
        if self._value >= self._bound:
            raise ValueError("BoundedSemaphore released too many times")
        Semaphore.release(self)


# ─── Event loop object ───────────────────────────────────────────────────────

class AbstractEventLoop:
    """The one loop of this module, in the shape older code expects."""

    def run_until_complete(self, future):
        if isinstance(future, Future):
            return run(_result_of(future))
        return run(future)

    def run_forever(self):
        raise NotImplementedError(
            "asyncio: run_forever() is not provided; write a main() coroutine "
            "that loops and call asyncio.run(main())")

    def stop(self): pass
    def is_running(self): return _running
    def is_closed(self):  return False
    def close(self): pass
    def create_future(self): return Future(loop=self)
    def create_task(self, coro, name=None): return create_task(coro, name=name)
    def time(self): return _ticks() / 1000

    def call_soon(self, callback, *args):
        h = Handle(callback, _blist(args))
        h._run()
        return h

    def call_later(self, delay, callback, *args):
        h = TimerHandle(callback, _blist(args))
        create_task(_call_later(delay, h))
        return h

    def call_at(self, when, callback, *args):
        return self.call_later(when - self.time(), callback, *args)

    def __repr__(self):
        return '<EventLoop running={}>'.format(_running)


@_coro
def _call_later(delay, handle):
    yield from sleep(delay)
    handle._run()


_default_loop = AbstractEventLoop()

def get_event_loop():        return _default_loop
def new_event_loop():        return _default_loop
def set_event_loop(loop):    pass

def get_running_loop():
    if not _running:
        raise RuntimeError("no running event loop")
    return _default_loop


# ─── Streams: not on this device ─────────────────────────────────────────────

class StreamReader:
    def read(self, n=-1): raise NotImplementedError("asyncio streams are not available on NexusAI OS.")
    def readline(self):   raise NotImplementedError("asyncio streams are not available on NexusAI OS.")

class StreamWriter:
    def write(self, data): raise NotImplementedError("asyncio streams are not available on NexusAI OS.")
    def drain(self):       raise NotImplementedError("asyncio streams are not available on NexusAI OS.")
    def close(self): pass
    def wait_closed(self): raise NotImplementedError("asyncio streams are not available on NexusAI OS.")

def open_connection(host=None, port=None, **kwargs):
    raise NotImplementedError(
        "asyncio.open_connection() is not available on NexusAI OS.")

def start_server(client_connected_cb, host=None, port=None, **kwargs):
    raise NotImplementedError(
        "asyncio.start_server() is not available on NexusAI OS.")


# One lock for every awaitable call into the model or the voice engine
# (voice.aio, agent_os.aio): the kernel runs one such call at a time and
# refuses a second ("busy"), so tasks queue here instead.
_engine_lock = Lock()
