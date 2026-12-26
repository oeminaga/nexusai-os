# The app of `make test-app-profile`: run 0 crashes, run 1 hangs, later runs
# end by themselves, unless a file `crash` lies beside it.
from app import NotKept, alive, restore, save
import os

old = restore()
n = old.state["n"] if old else 0
print("WARD run", n, "old:", old.when if old else "none")
save({"n": n + 1, "note": "zebra-crossing-77"})
if n == 0:
    try:
        save("x" * 5000)
    except NotKept as e:
        print("WARD too large:", e)
if "crash" in os.listdir("/sandbox/ward-test") or n == 0:
    raise RuntimeError("WARD crash")
if n == 1:
    alive()
    while True:
        pass
print("WARD done")
