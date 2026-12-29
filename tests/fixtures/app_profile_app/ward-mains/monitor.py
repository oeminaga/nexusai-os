import asyncio
import os
from app import alive
from shared import BEATS


async def main():
    for beat in range(BEATS):
        alive()
        if beat % 10 == 0:
            print("MAINS monitor", beat)
        await asyncio.sleep(0.2)
    if "crash" in os.listdir("/sandbox/ward-mains"):
        raise RuntimeError("MAINS monitor broke")
    print("MAINS monitor done")
