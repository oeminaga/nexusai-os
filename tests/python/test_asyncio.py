"""
test_asyncio.py - NexusAI OS asyncio module tests
The synchronous surface (Future, *_nowait, `with lock:`), then the
scheduler: run, tasks, sleep, gather, wait_for, cancel, Lock / Event /
Queue / Semaphore between tasks, the nested pump, the deadlock error.
"""
import asyncio

# ── Exceptions ────────────────────────────────────────────────────────────────
assert issubclass(asyncio.CancelledError, BaseException)
assert issubclass(asyncio.TimeoutError,   Exception)
assert issubclass(asyncio.InvalidStateError, Exception)

# ── Future ────────────────────────────────────────────────────────────────────
f = asyncio.Future()
assert not f.done()
assert not f.cancelled()

f.set_result(42)
assert f.done()
assert not f.cancelled()
assert f.result() == 42
assert f.exception() is None

# set_result on finished Future raises InvalidStateError
try:
    f.set_result(99)
    assert False, "expected InvalidStateError"
except asyncio.InvalidStateError:
    pass

# Future with exception
f2 = asyncio.Future()
f2.set_exception(ValueError("boom"))
assert f2.done()
try:
    f2.result()
    assert False, "expected ValueError"
except ValueError as e:
    assert "boom" in str(e)
assert isinstance(f2.exception(), ValueError)

# cancel
f3 = asyncio.Future()
assert f3.cancel()
assert f3.cancelled()
assert f3.done()
try:
    f3.result()
    assert False, "expected CancelledError"
except asyncio.CancelledError:
    pass

# done callback
called = [False]
def on_done(fut): called[0] = True
f4 = asyncio.Future()
f4.add_done_callback(on_done)
f4.set_result('x')
assert called[0]

# ── Task ──────────────────────────────────────────────────────────────────────
def work(): return 100
t = asyncio.Task(work)
assert t.done()
assert t.result() == 100

def failing(): raise RuntimeError("task error")
t2 = asyncio.Task(failing)
assert t2.done()
try:
    t2.result()
    assert False, "expected RuntimeError"
except RuntimeError:
    pass

# ── Queue  ────────────────────────────────────────────────────────────────────
q = asyncio.Queue()
assert q.empty()
assert not q.full()
assert q.qsize() == 0

q.put_nowait(1)
q.put_nowait(2)
q.put_nowait(3)
assert q.qsize() == 3
assert not q.empty()

assert q.get_nowait() == 1   # FIFO
assert q.get_nowait() == 2
assert q.get_nowait() == 3
assert q.empty()

# get from empty raises
try:
    q.get_nowait()
    assert False, "expected QueueEmpty"
except Exception as e:
    assert 'Empty' in str(e) or 'Queue' in str(e)

# maxsize enforcement
q2 = asyncio.Queue(maxsize=2)
q2.put_nowait('a')
q2.put_nowait('b')
assert q2.full()
try:
    q2.put_nowait('c')
    assert False, "expected QueueFull"
except Exception:
    pass

# LifoQueue
lq = asyncio.LifoQueue()
lq.put_nowait(1); lq.put_nowait(2); lq.put_nowait(3)
assert lq.get_nowait() == 3  # last in, first out
assert lq.get_nowait() == 2

# ── Lock ──────────────────────────────────────────────────────────────────────
lock = asyncio.Lock()
assert not lock.locked()

lock.acquire_nowait()
assert lock.locked()

# re-acquire raises
try:
    lock.acquire_nowait()
    assert False, "expected exception"
except Exception:
    pass

lock.release()
assert not lock.locked()

# release when not locked raises
try:
    lock.release()
    assert False, "expected RuntimeError"
except RuntimeError:
    pass

# context manager
with lock:
    assert lock.locked()
assert not lock.locked()

# ── Event ─────────────────────────────────────────────────────────────────────
ev = asyncio.Event()
assert not ev.is_set()
ev.set()
assert ev.is_set()
ev.clear()
assert not ev.is_set()

# ── Semaphore ─────────────────────────────────────────────────────────────────
sem = asyncio.Semaphore(3)
assert not sem.locked()
sem.acquire_nowait(); sem.acquire_nowait(); sem.acquire_nowait()
assert sem.locked()
try:
    sem.acquire_nowait()
    assert False, "expected SemaphoreEmpty"
except Exception:
    pass
sem.release()
assert not sem.locked()

# BoundedSemaphore: over-release raises
bsem = asyncio.BoundedSemaphore(1)
bsem.acquire_nowait()
bsem.release()
try:
    bsem.release()
    assert False, "expected ValueError"
except ValueError:
    pass

# ── Condition ─────────────────────────────────────────────────────────────────
cond = asyncio.Condition()
with cond:
    cond.notify()     # no-op
    cond.notify_all() # no-op

# ── Event loop stub ───────────────────────────────────────────────────────────
loop = asyncio.get_event_loop()
assert not loop.is_running()
assert not loop.is_closed()

f5 = loop.create_future()
assert isinstance(f5, asyncio.Future)

h = loop.call_soon(lambda: None)
assert h is not None

try:
    asyncio.get_running_loop()
    assert False, "expected RuntimeError"
except RuntimeError:
    pass


# ── Scheduler ─────────────────────────────────────────────────────────────────
log = []

async def worker(name, n, delay):
    for i in range(n):
        log.append((name, i))
        await asyncio.sleep(delay)
    return name

async def main_basic():
    assert asyncio.get_running_loop().is_running()
    a = asyncio.create_task(worker('a', 3, 0))
    b = asyncio.create_task(worker('b', 3, 0))
    assert await a == 'a'
    assert await b == 'b'
    return 7

assert asyncio.run(main_basic()) == 7
# the two tasks took turns
assert log == [('a', 0), ('b', 0), ('a', 1), ('b', 1), ('a', 2), ('b', 2)], log

# run() needs a coroutine, and cannot nest
try:
    asyncio.run(main_basic)
    assert False, "expected TypeError"
except TypeError:
    pass

async def nested():
    c = main_basic()
    try:
        asyncio.run(c)
    finally:
        c.close()

try:
    asyncio.run(nested())
    assert False, "expected RuntimeError"
except RuntimeError:
    pass

# gather: results in order, exceptions raised or returned
async def boom():
    await asyncio.sleep(0)
    raise ValueError("boom")

async def main_gather():
    r = await asyncio.gather(worker('x', 1, 0.01), worker('y', 2, 0))
    assert r == ['x', 'y'], r
    r = await asyncio.gather(worker('z', 1, 0), boom(), return_exceptions=True)
    assert r[0] == 'z' and isinstance(r[1], ValueError), r
    try:
        await asyncio.gather(boom())
        assert False, "expected ValueError"
    except ValueError:
        pass

asyncio.run(main_gather())

# sleep really waits; wait_for cancels on timeout
async def main_time():
    loop = asyncio.get_event_loop()
    t0 = loop.time()
    await asyncio.sleep(0.05)
    assert loop.time() - t0 >= 0.04
    seen = []
    async def slow():
        try:
            await asyncio.sleep(5)
        except asyncio.CancelledError:
            seen.append('cancelled')
            raise
    try:
        await asyncio.wait_for(slow(), 0.03)
        assert False, "expected TimeoutError"
    except asyncio.TimeoutError:
        pass
    assert seen == ['cancelled'], seen
    assert await asyncio.wait_for(worker('w', 1, 0), 1) == 'w'

asyncio.run(main_time())

# cancel: the task sees CancelledError, the waiter too
async def main_cancel():
    t = asyncio.create_task(worker('c', 100, 0.01))
    await asyncio.sleep(0.02)
    assert t.cancel()
    try:
        await t
        assert False, "expected CancelledError"
    except asyncio.CancelledError:
        pass
    assert t.cancelled() and t.done()
    assert not t.cancel()

asyncio.run(main_cancel())

# Lock, Event, Queue, Semaphore between tasks
async def main_sync():
    lock = asyncio.Lock()
    order = []
    async def crit(name):
        async with lock:
            order.append(name + '+')
            await asyncio.sleep(0)
            order.append(name + '-')
    await asyncio.gather(crit('a'), crit('b'))
    assert order == ['a+', 'a-', 'b+', 'b-'], order

    ev = asyncio.Event()
    got = []
    async def waiter():
        await ev.wait()
        got.append('woke')
    w = asyncio.create_task(waiter())
    await asyncio.sleep(0)
    assert got == []
    ev.set()
    await w
    assert got == ['woke']

    q = asyncio.Queue(maxsize=1)
    out = []
    async def producer():
        for i in range(3):
            await q.put(i)
    async def consumer():
        for _ in range(3):
            out.append(await q.get())
            q.task_done()
    await asyncio.gather(producer(), consumer())
    await q.join()
    assert out == [0, 1, 2], out

    sem = asyncio.Semaphore(1)
    inside = [0, 0]
    async def limited():
        async with sem:
            inside[0] += 1
            inside[1] = max(inside[1], inside[0])
            await asyncio.sleep(0)
            inside[0] -= 1
    await asyncio.gather(limited(), limited(), limited())
    assert inside == [0, 1], inside

    fut = asyncio.get_event_loop().create_future()
    asyncio.get_event_loop().call_later(0.01, fut.set_result, 'later')
    assert await fut == 'later'

asyncio.run(main_sync())

# the pump: a long call gives the other tasks a turn from inside
async def main_pump():
    ticks = []
    async def background():
        while True:
            ticks.append(1)
            await asyncio.sleep(0)
    bg = asyncio.create_task(background())
    await asyncio.sleep(0)
    before = len(ticks)
    for _ in range(5):          # stands for a kernel call ticking 5 times
        asyncio._pump()
    assert len(ticks) == before + 5, (before, len(ticks))
    assert asyncio.current_task() is not bg
    bg.cancel()

asyncio.run(main_pump())
asyncio._pump()                 # no loop: does nothing

# every task waiting, nothing to wake them: an error, not a hang
async def main_stuck():
    await asyncio.Event().wait()

try:
    asyncio.run(main_stuck())
    assert False, "expected RuntimeError"
except RuntimeError as e:
    assert "waiting" in str(e)

# a failed run leaves a clean loop behind
assert asyncio.run(worker('again', 1, 0)) == 'again'

print("PASS: test_asyncio")
