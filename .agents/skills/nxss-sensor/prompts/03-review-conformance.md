# Prompt: review my firmware against NXSS 1

---

Attached: my sensor firmware and `nxss-sensor-protocol.md`. Review the
firmware against the standard. Work through section 12 (the conformance
checklist) item by item and, for each item, answer PASS, FAIL or CANNOT TELL
with the file and line that decides it.

Then look specifically for these, which a test run can miss:

1. Any path that sends a value when the measurement was not valid: a cached
   last value, an initial zero, a default after a read error, a value sent
   in the same pass as a "no contact" detection.
2. Any path where a channel's first value after start can go out before its
   status.
3. The serial number: can two units share it, can it change between
   power-ups, is it empty before provisioning?
4. Silence: can more than one second pass with no message while streaming
   (long measurement cycles, blocking calls)?
5. Receive parsing: does it find a sentence by the `$` that starts it even
   when other bytes come first? Does a long or garbage input overflow a
   buffer?
6. Text form: can a data line exceed 512 characters? Binary form: is the
   CRC computed over type through payload, little-endian fields?
7. Units and scaling: for each channel, compute one real example end to end
   (physical value -> raw integer -> what the host will show) and compare it
   with the catalog unit.
8. Does anything depend on the host sending something the standard does not
   define?

Report findings most serious first. For each: what happens on the monitor
screen if it is left as is. Do not suggest changes to the protocol; the
firmware conforms to the standard, not the other way round.
