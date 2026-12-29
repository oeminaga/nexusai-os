import asyncio

starts = 0
helpers = 0


async def helper():
    global helpers
    helpers += 1
    try:
        while True:
            await asyncio.sleep(0.05)
    finally:
        helpers -= 1


async def main():
    global starts
    starts += 1
    asyncio.create_task(helper())
    await asyncio.sleep(0.2)
    print("MAINS logger start", starts, "helpers", helpers)
    if starts == 1:
        raise ValueError("MAINS logger broke")
    try:
        await asyncio.Queue().get()
    finally:
        print("MAINS logger closed")
