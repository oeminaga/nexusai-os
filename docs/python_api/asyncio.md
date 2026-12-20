# `asyncio` — cooperative tasks on the device

- **Source:** `micropython_port/asyncio.py`
- **Import:** `import asyncio`
- **Native FFI:** none — pure Python
- **Category:** System
- **Status:** tested on the host and in QEMU (`tests/python/test_asyncio.py`,
  `make test-voice-python`); not yet run on a board.

## Overview

`async def`, `await`, `async with` and `async for` work in device Python
(since 2026-12-14), and this module runs the coroutines. The names follow
CPython's `asyncio`.

```python
import asyncio

async def blink():
    while True:
        toggle()
        await asyncio.sleep(0.5)

async def main():
    asyncio.create_task(blink())      # runs alongside
    await asyncio.sleep(3)
    return "done"

print(asyncio.run(main()))
```

What to expect:

- **One thread.** Tasks take turns at every `await`. A task that does not
  await (a long loop, `time.sleep`, a slow device call) holds all the others
  up. Use `await asyncio.sleep(...)` instead of `time.sleep(...)`.
- **No sockets or streams.** `open_connection` and `start_server` raise
  `NotImplementedError`.
- **No silent hang.** Nothing outside Python can wake a task, so when every
  task is waiting and no timer is pending, `run()` raises `RuntimeError`
  ("every task is waiting and nothing can wake them").
- **Long device calls can share.** The voice calls give other tasks a turn
  while the model writes an answer — see [`voice`](voice.md), `voice.aio`.
  A window runs as a task with `await app.run_async()` ([`ui`](ui.md)).
  `await agent_os.aio.chat(...)` / `aio.answer(...)` do the same for a
  LOCAL model answer (a remote model is one blocking network exchange),
  and `await cap.read_async()` (`camera` and `cv2` captures) waits for a
  USB camera's next frame without blocking, and gives one turn per frame
  on every other source.
- **Everything else blocks.** `time.sleep`, files, network calls, image
  operations, `sklearn` and NXGraph inference hold every task until they
  return, also inside an `async def`.
- A task that fails with nobody waiting for it prints
  `asyncio: task <name> failed: <error>`.

## Running

| Call | What it does |
|---|---|
| `asyncio.run(coro)` | Run `coro` until it finishes and return its result. Tasks still running at the end are stopped. Cannot be nested (`RuntimeError`). Needs a coroutine: `run(main())`, not `run(main)` (`TypeError`). |
| `asyncio.create_task(coro, name=None)` -> `Task` | Start `coro`; it gets its first turn when the current task next awaits. |
| `await asyncio.sleep(seconds, result=None)` | Let other tasks run for that long. `sleep(0)` gives one turn. |
| `await asyncio.sleep_ms(ms, result=None)` | The same in milliseconds. |
| `await asyncio.gather(*aws, return_exceptions=False)` -> `list` | Run them together; results in the order given. The first error is raised, or errors are returned in the list with `return_exceptions=True`. |
| `await asyncio.wait_for(aw, timeout)` | Wait at most `timeout` seconds; then `aw` is cancelled and `asyncio.TimeoutError` is raised. `None` = no limit. `wait_for_ms` takes milliseconds. |
| `await asyncio.wait(fs, timeout=None, return_when=ALL_COMPLETED)` -> `(done, pending)` | Two lists (not sets). Also `FIRST_COMPLETED`, `FIRST_EXCEPTION`. |
| `await asyncio.shield(aw)` | Wait for `aw` so that cancelling the waiter does not cancel `aw`. |
| `asyncio.ensure_future(x)` | A `Future` as it is; a coroutine as a new `Task`. |
| `asyncio.current_task()` / `all_tasks()` | The running task (`None` outside one) / the tasks the loop knows. |

## `Task` and `Future`

`await task` gives the task's result or raises its error.

| Method | Meaning |
|---|---|
| `done()`, `cancelled()` | State. |
| `result()`, `exception()` | The outcome; `InvalidStateError` while pending, `CancelledError` when cancelled. |
| `cancel()` -> `bool` | Raise `asyncio.CancelledError` inside the task at its next turn. `False` when it already finished. |
| `add_done_callback(fn)`, `remove_done_callback(fn)` | `fn(future)` when it finishes (at once if it already has). |
| `set_result(v)`, `set_exception(e)` | For a `Future` you made yourself (`loop.create_future()`). |
| `get_name()`, `set_name(n)` | The task's name. |

`CancelledError` derives from `BaseException`, as in CPython: a broad
`except Exception:` in a task does not swallow a cancel.

`Task(plain_function)` — a function, not a coroutine — calls it at once and
stores the result. Kept from the earlier synchronous module.

## Waiting between tasks

| Class | Awaitable | Never waits |
|---|---|---|
| `Lock` | `await lock.acquire()`, `async with lock:` | `acquire_nowait()`, `with lock:`, `release()`, `locked()` |
| `Event` | `await event.wait()` | `set()`, `clear()`, `is_set()` |
| `Semaphore(n)`, `BoundedSemaphore(n)` | `await sem.acquire()`, `async with sem:` | `acquire_nowait()`, `release()`, `locked()` |
| `Condition(lock=None)` | `await cond.wait()`, `await cond.wait_for(pred)`, `async with cond:` | `notify(n=1)`, `notify_all()` |
| `Queue(maxsize=0)`, `LifoQueue`, `PriorityQueue` | `await q.get()`, `await q.put(x)`, `await q.join()` | `get_nowait()` (`QueueEmpty`), `put_nowait(x)` (`QueueFull`), `task_done()`, `empty()`, `full()`, `qsize()` |

Changed on 2026-12-14: `Lock.acquire`, `Event.wait`, `Semaphore.acquire`,
`Condition.wait`, `Queue.get`, `Queue.put` and `Queue.join` are awaitable.
They used to raise `NotImplementedError`; code that relied on that error
must use the `*_nowait` forms.

## The loop object

`asyncio.get_event_loop()` returns the one loop, for code written against
the older API: `run_until_complete(x)`, `create_task(coro)`,
`create_future()`, `time()` (seconds), `call_later(delay, fn, *args)` and
`call_at(when, fn, *args)` (need a running loop), `call_soon(fn, *args)`
(calls at once), `is_running()`. `run_forever()` is not provided — write a
`main()` that loops. `get_running_loop()` raises `RuntimeError` outside
`run()`.

## Exceptions

`CancelledError`, `TimeoutError`, `InvalidStateError`, `QueueEmpty`,
`QueueFull`, and the stream placeholders `IncompleteReadError`,
`LimitOverrunError`.

## For module authors: giving turns from a long call

`asyncio._pump()` gives every ready task one turn and returns; it does
nothing when no loop is running. A long device call that accepts a `tick`
function (`audio.answer(..., tick=asyncio._pump)`,
`audio.listen(pcm, tick=asyncio._pump)`) calls it between its own steps.
Tasks that run inside such a tick must not start a second long voice call:
they get `RuntimeError: ... busy`. `voice.aio` handles this with a lock.

The same refusal covers every other call that reaches the language model,
the speech models, the NPU or the console while the long call is running:
`_agent.run`, `_agent.ask`, `audio.say`, `audio.wait`, `_llm.vision_chat`,
`_llm.set_host`, `_llm.set_priority`, running or loading an ONNX / NXGraph
/ OpenVINO model, and RAG queries and indexing. A task that needs one of
them takes the lock and waits for the long call to end. Window updates,
files, sensors, cameras and `audio.speaking()` are not affected.

Audio passed together with a `tick` may be any buffer. `bytes` is read in
place; a `bytearray`, `array` or `memoryview` is copied first, so changing
it from another task does not change what is recognised.

## Example: a window that stays alive while the device talks

```python
import asyncio, ui, voice

app = ui.load('''
window "Assistant"
  label #a "Press Ask"
  button "Ask" on=ask
''')

@app.on('ask')
async def ask(ev):                      # an async handler runs as a task
    app.set('a', "Thinking...")
    app.set('a', await voice.aio.ask("What is a normal resting heart rate?"))

asyncio.run(app.run_async())
```
