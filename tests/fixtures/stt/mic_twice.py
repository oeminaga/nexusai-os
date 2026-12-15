# test-stt: one Enter = one push-to-talk capture. The first start passes the
# gate (then fails on QEMU's missing codec, errno 5); the second, with no new
# key press, is refused (errno 1).
import audio

for i in (1, 2):
    try:
        audio.record_start()
        print("TWICE-" + str(i) + "[ok]")
    except OSError as e:
        print("TWICE-" + str(i) + "[" + str(e.args[0]) + "]")
