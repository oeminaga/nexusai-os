# Prompt: write a request for a new catalog input

Use this when your product measures something that has no matching input in
`python3 tools/nxss_check.py --catalog`. A sensor cannot add an input by
itself; the device owner reviews and adds it.

---

Attached: the datasheet of my sensor and the catalog listing. Write a short
request for a new signal-catalog input, for the NexusAI device owner to
review. Include:

1. **What is measured**, in one sentence, and the clinical or technical use.
2. **Proposed input id**: lower case, digits and underscores, at most 24
   characters, in the style of the existing ids.
3. **Kind**: numeric, group (list the parts in order) or wave.
4. **Unit**, written the way the existing catalog writes similar units.
5. **Display digits** for a numeric; **sample rate and range** for a wave.
6. **How quickly a reading goes stale** if no new one arrives.
7. **The closest existing inputs** and why none of them fits. If one does
   fit after a unit conversion, say so instead of asking for a new input.
8. **Alarm limits: none proposed.** Sensor readings never alarm; limits are
   set and signed by the device owner. Do not suggest clinical limits.

Keep it to one page. State what in the request comes from the datasheet and
what is your assumption.
