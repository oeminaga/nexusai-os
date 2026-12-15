# Device-side check of audio.say / audio.listen / audio.talk (test-stt).
# `_llm` is replaced through sys.modules: the QEMU image has no language
# model, and the point is the speech plumbing, not the answer.
import sys
import audio


class FakeLLM:
    calls = []

    @staticmethod
    def is_remote_active():
        return False

    @staticmethod
    def chat(system, user, n):
        FakeLLM.calls.append(user)
        return "You can do it."


class RemoteLLM(FakeLLM):
    @staticmethod
    def is_remote_active():
        return True


print("PY-LISTEN[" + audio.listen("/rec/jfk.wav") + "]")

try:
    audio.listen("/rec/missing.wav")
    print("PY-MISSING-NO-ERROR")
except OSError:
    print("PY-MISSING-OSERROR")

# Dot segments are refused like any other script read (sandbox parity).
try:
    audio.listen("/rec/../rec/jfk.wav")
    print("PY-TRAVERSAL-READ")
except OSError:
    print("PY-TRAVERSAL-REFUSED")

# In memory (live capture shape): whole WAV bytes, then raw PCM after the
# header, then a talk turn from a bytearray - no file involved.
with open("/rec/jfk.wav", "rb") as f:
    wav = f.read()
print("MEM-WAV[" + audio.listen(wav) + "]")
pcm = bytearray(wav[wav.find(b"data") + 8:])
print("MEM-PCM[" + audio.listen(pcm, 16000, 1) + "]")
try:
    audio.listen(pcm, 1, 1)
    print("MEM-BADRATE-ACCEPTED")
except ValueError:
    print("MEM-BADRATE-REFUSED")

sys.modules["_llm"] = RemoteLLM
try:
    audio.talk("/rec/jfk.wav", speak=False)
    print("TALK-REMOTE-ALLOWED")
except RuntimeError:
    print("TALK-REMOTE-REFUSED")

sys.modules["_llm"] = FakeLLM
q, a = audio.talk(pcm, speak=False)
print("TALK-Q[" + q + "]")
print("TALK-A[" + a + "] calls=" + str(len(FakeLLM.calls)))

try:
    audio.say("hello")
    print("SAY-PLAYED")
except RuntimeError as e:
    print("SAY-ERR[" + str(e) + "]")

# End-of-speech detector plumbing: native rms + Endpointer on the device.
import _audio
loud = bytes([0x10, 0x27] * 320)   # 10000
print("RMS[" + str(_audio.rms(loud)) + "," + str(_audio.rms(bytes(640))) + "]")
ep = audio.Endpointer()
st = [ep.feed(_audio.rms(bytes(640))) for _ in range(30)]
st += [ep.feed(_audio.rms(loud)) for _ in range(20)]
st += [ep.feed(_audio.rms(bytes(640))) for _ in range(40)]
print("EP[" + st[29] + "," + st[49] + "," + st[-1] + "]")

# Microphone policy (2026-12-02): the device switch is OFF here, so even the
# operator's own script is refused before any hardware is touched.
try:
    audio.record_start()
    print("MIC-ALLOWED")
except OSError as e:
    print("MIC-REFUSED[" + str(e.args[0]) + "]")

# time.sleep (2026-12-02): was missing on the device.
import time
t0 = time.ticks_ms()
time.sleep(0.25)
time.sleep_ms(50)
el = time.ticks_diff(time.ticks_ms(), t0)
print("SLEEP[" + ("ok" if 290 <= el < 2000 else "bad:" + str(el)) + "]")
