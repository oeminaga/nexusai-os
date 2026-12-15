# test-stt: a script that waits with no key press / tap, then asks for the
# microphone. Without the signed AmbientListen grant it must be refused.
import audio
import time

t = time.ticks_ms()
while time.ticks_diff(time.ticks_ms(), t) < 6000:
    pass
try:
    audio.record_start()
    print("BG-ALLOWED")
except OSError as e:
    print("BG-REFUSED[" + str(e.args[0]) + "]")
