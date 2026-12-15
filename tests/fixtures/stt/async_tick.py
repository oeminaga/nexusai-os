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
