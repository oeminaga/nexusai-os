# test-stt: other asyncio tasks run while speech is recognised, a voice call
# started from inside the tick is refused, and the refusal comes out of the
# outer call with the recogniser free again.
import asyncio, audio

buf = open('/rec/jfk.wav', 'rb').read()
turns = [0]


async def counter():
    while True:
        turns[0] += 1
        await asyncio.sleep(0)


async def main():
    task = asyncio.create_task(counter())
    await asyncio.sleep(0)
    before = turns[0]
    text = audio.listen(buf, tick=asyncio._pump)
    task.cancel()
    return turns[0] - before, text


ran, text = asyncio.run(main())
print('ASYNC_TICK', ran > 1, 'country' in text.lower())


def nested():
    audio.listen(buf)


try:
    audio.listen(buf, tick=nested)
    print('ASYNC_NESTED no error')
except RuntimeError as e:
    print('ASYNC_NESTED', 'busy' in str(e))

print('ASYNC_AFTER', len(audio.listen(buf)) > 10)

# Security review 2026-12-14: a tick may not reach the model, the voice or
# the console another way, and audio the script can still change is copied
# before the kernel reads it.
import _agent


def console_from_tick():
    _agent.run('llm status')


try:
    audio.listen(buf, tick=console_from_tick)
    print('ASYNC_CONSOLE no error')
except RuntimeError as e:
    print('ASYNC_CONSOLE', 'busy' in str(e))

mutable = bytearray(buf)
moved = [False]


def grow():
    # Growing a bytearray moves its storage: the old block is free memory.
    if not moved[0]:
        moved[0] = True
        mutable.extend(bytes(len(mutable)))


print('ASYNC_MUTABLE', 'country' in audio.listen(mutable, tick=grow).lower(), moved[0])
