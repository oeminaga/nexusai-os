# Prompt: the host does not find, or refuses, my sensor

---

Attached: `nxss-sensor-protocol.md`, my firmware, and these outputs:

- On the NexusAI console: `bus list`, `vitals source add`,
  `vitals source list`
  [paste]
- From my PC: `python3 tools/nxss_check.py --port <device>`
  [paste]
- Optional: a raw capture of what the sensor sends after power-up and after
  I type `$NXH,1*43` followed by Enter in a serial terminal at 19200 8N1
  [paste]

Find the cause. Go in this order and stop at the first that fails; say which
evidence shows it:

1. Electrical and link: 3.3 V levels, TX and RX crossed, common ground,
   19200 baud 8N1, the host port enabled (`bus list` shows it enabled).
2. Does the sensor answer hello at all? If the raw capture shows nothing
   after `$NXH,1*43`: is the receive path running, does it look for `$`
   anywhere in the stream, is the checksum compared in the right case?
3. Is the description well formed (checksums, `NXE` at the end, no commas in
   vendor / model / serial)?
4. If the host says `refused: <code>`, explain that code from section 6 of
   the standard and point to the channel and line that causes it.
5. Found and confirmed but the screen shows `---`: is a status with code 0
   sent for that channel after start and before values?
6. `no data` or growing `dropped frames`: message gaps over one second,
   lines over 512 characters, or a baud rate too high for the host port.

Give one fix at a time and the check that proves it worked. If the evidence
is not enough to decide, say exactly which capture you need next.
