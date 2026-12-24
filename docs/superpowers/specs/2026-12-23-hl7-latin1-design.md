# HL7 text in Latin-1

Owner order, 2026-12-23: after `medical send`, convert received HL7 text that
is declared as Latin-1. Never guess.

**Why.** The parser kept raw bytes. A name such as `Müller` from a hospital
that sends ISO 8859-1 was shown as `?`, and `medical send` refused the patient.

**Rule.** The first repetition of MSH-18 is `8859/1`: every byte of a kept
field, also one written `\Xhh\`, is a character of that set and is stored as
UTF-8. Empty, `UNICODE UTF-8` or any other value: unchanged.

**Where.** `hl7_msg::Txt::settle`, on the finished field: what is accepted or
refused does not depend on the character set. This
covers received ADT, order and result messages and RSP^K22 answers, and with
them FHIR, the worklist, Python and `medical send`.

**Considered.** Converting the whole message first: simpler to read, but a
second copy of up to 4 MB of patient data, and `\Xhh\` would still need the set.

**Edge cases.**

- Bytes 80 to 9F are controls in this set; senders mean Windows-1252. The field
  stays unreadable (`?`), and a send stops.
- Bytes that are UTF-8 although the message says Latin-1: the label is most
  likely wrong and either reading could be a wrong name. Unreadable; before,
  such a name was read as UTF-8. The sender must correct MSH-18.
- A field that is too long only as UTF-8 stays unreadable; the message is not
  refused for it.
- Escape sequences that switch the set (`\C..\`, `\M..\`) stay as they came.
- The DICOM worklist now declares `ISO_IR 192` when an item holds letters
  outside ASCII. It sent such names undeclared before.

**Known limits.** UTF-8 under a Latin-1 label that the sender also cut in the
middle of a letter is not valid UTF-8, so it is read as the label says. Two
unreadable patient numbers of one issuer can in theory be kept as the same
bytes (one mislabelled UTF-8, one with a byte 80 to 9F); `medical send` can
select neither.

**Not done.** Other character sets; conversion of outgoing messages (they are
UTF-8 and say so); the query of a modality in Latin-1.
