# NexusAI Recordings for macOS Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A native macOS app that finds the NexusAI board on USB, lists its exported recordings over MTP, copies the selected ones, and unlocks the AES-256 zips with the board's session passphrase.

**Architecture:** One Swift package at `desktop/macos-recordings/`. Library `NexusMTP` holds everything testable without hardware: the MTP container codec, the read-only session client over a `MTPTransport` protocol, the AE-2 decryptor and the copy job. Executable `NexusAIRecordings` holds the IOUSBHost transport, the hot-plug watcher and the SwiftUI window. A shell script assembles the `.app` bundle.

**Tech Stack:** Swift 6.4 (Command Line Tools, no Xcode), SwiftPM, Swift Testing, SwiftUI, IOUSBHost, CryptoKit, CommonCrypto.

**Spec:** `docs/superpowers/specs/2026-11-17-mac-recordings-app-design.md`

## Global Constraints

- macOS 13 minimum (`platforms: [.macOS(.v13)]`), Swift 6 language mode, strict concurrency.
- No third-party dependencies. Only Apple frameworks.
- Match only VID `0x1209`, PID `0x0001`, interface class 6 / subclass 1 / protocol 1.
- Read-only: the app sends only `OpenSession 0x1002`, `CloseSession 0x1003`, `GetStorageIDs 0x1004`, `GetStorageInfo 0x1005`, `GetObjectHandles 0x1007`, `GetObjectInfo 0x1008`, `GetPartialObject 0x101B`, `GetDeviceInfo 0x1001`, `GetDevicePropValue 0x1015` (friendly name 0xD402).
- The passphrase lives in memory only. Never write it to disk, logs, `UserDefaults` or the keychain. Clear it on session end, disconnect and quit.
- Decrypted bytes go only to `<dest>/<name>.partial`, renamed after the HMAC verifies. Delete the `.partial` on any failure.
- Copy chunk = 1 MiB (`GetPartialObject` max length `1_048_576`).
- The bundle id is `org.nexusai.recordings` and the app name is `NexusAI Recordings`.
- Copy rules (UI text): "Sign in on the board to see recordings.", "Wrong passphrase.", "Integrity check failed — file not saved.", "Board disconnected — file not saved."

## Board facts (from `src/kernel/mtp_proto.rs`, `zip_aes.rs`, `usb_export_rules.rs`)

- Container: `u32 length, u16 type (1 command, 2 data, 3 response, 4 event), u16 code, u32 transaction id`, then params (u32 each) or payload; all little-endian; header 12 bytes.
- Storage id `0x0001_0001`; events `StoreAdded 0x4004`, `StoreRemoved 0x4005`. `GetStorageIDs` returns an empty array until someone signs in.
- ObjectInfo dataset: StorageID u32, Format u16, Protection u16, CompressedSize u32, ThumbFormat u16, then 7 × u32 (thumb size/w/h, image w/h/depth, parent), AssociationType u16, AssociationDesc u32, SequenceNumber u32, then strings Filename, CaptureDate, ModificationDate, Keywords. 52 fixed bytes. String = u8 count of UTF-16 units including the NUL, units, NUL; count 0 = empty. Dates `YYYYMMDDThhmmss` UTC.
- `GetPartialObject(handle, offset u32, maxlen u32)`; the response's param 0 = bytes sent.
- AE-2 one-entry archive: local header (30 + n) + extra 0x9901 (11 bytes: id, size 7, vendor version 2, "AE", strength 3, method 0), salt 16, verifier 2, ciphertext p, HMAC-SHA1 truncated to 10 bytes, central directory (46 + n + 11), EOCD 22. Stored (method 0 inside the extra field), CRC = 0. Key derivation PBKDF2-HMAC-SHA1, 1000 iterations, 66 bytes = AES key 32 ‖ HMAC key 32 ‖ verifier 2. AES-256-CTR with a little-endian counter starting at 1 (WinZip). HMAC covers the ciphertext only.
- Fixture `tests/fixtures/zip_aes/hello.zip` (190 bytes): name `hello.txt`, passphrase `abcde-fghjk-mnpqr-stvwx-yz012-34567`, salt `01..10`, plaintext `NexusAI zip_aes fixture\n` (24 bytes).
- Passphrase alphabet `0123456789abcdefghjkmnpqrstvwxyz`, 30 symbols in groups of 5 joined by `-`.

## Review Focus

- A device-supplied filename containing `/`, `..`, a leading `.` or control characters must never write outside the destination folder → `safeFileName` test in Task 3.
- A destination that already has `name` must not be overwritten → `uniqueDestination` gives `name (1).ext`, test in Task 3.
- A truncated or oversized zip (wrong total size, bad EOCD, wrong extra field) must fail cleanly, never crash or write output → Task 2 tests.
- The passphrase typed in uppercase, with spaces, or without dashes must still work → `normalizePassphrase` test in Task 2.
- The board ending the session (StoreRemoved or unplug) mid-copy must delete the `.partial` and report "Board disconnected — file not saved." → Task 3 test.

---

### Task 1: Package scaffold and MTP container codec

**Files:**
- Create: `desktop/macos-recordings/Package.swift`, `Sources/NexusMTP/Container.swift`, `Sources/NexusMTP/Datasets.swift`, `Tests/NexusMTPTests/ContainerTests.swift`, `.gitignore` (`.build/`)
- Modify: `Makefile` (target `test-mac-recordings`: `cd desktop/macos-recordings && swift test`; add to `make help`)

**Interfaces:**
- Produces:
  - `enum ContainerType: UInt16 { case command = 1, data, response, event }`
  - `struct Container: Equatable, Sendable { var type: ContainerType; var code: UInt16; var transactionID: UInt32; var params: [UInt32]; var payload: Data }`
  - `func encodeCommand(code: UInt16, transactionID: UInt32, params: [UInt32]) -> Data`
  - `func parseContainer(_ bytes: Data) throws(MTPError) -> Container` (params read only for response/event/command; data keeps `payload`)
  - `struct ObjectInfo: Equatable, Sendable { var storageID: UInt32; var size: UInt32; var name: String; var modified: Date? }`
  - `func parseObjectInfo(_ payload: Data) throws(MTPError) -> ObjectInfo`, `func parseU32Array(_ payload: Data) throws(MTPError) -> [UInt32]`, `func parseMTPString(_ d: Data, at: inout Int) throws(MTPError) -> String`, `func parseMTPDate(_ s: String) -> Date?`
  - `enum MTPError: Error, Equatable { case short, badType(UInt16), badString, response(UInt16), transport(String), sessionEnded }`

- [ ] **Step 1: Write the failing tests** in `ContainerTests.swift`:
  - `encodeCommandOpenSession`: `encodeCommand(code: 0x1002, transactionID: 1, params: [1])` == bytes `10 00 00 00 01 00 02 10 01 00 00 00 01 00 00 00`.
  - `parseResponseOK`: `0C 00 00 00 03 00 01 20 07 00 00 00` → `.response`, code `0x2001`, tid 7, params `[]`.
  - `parseEventStoreAdded`: 16-byte event `0x4004` param `0x00010001`.
  - `parseShortThrows`: 11 bytes → `.short`; type 9 → `.badType(9)`.
  - `parseObjectInfoHello`: a payload built in the test with the board's layout (storage `0x00010001`, size 190, name `hello.txt.zip`, dates `20251113T022000`) → `ObjectInfo(storageID: 0x00010001, size: 190, name: "hello.txt.zip", modified: 2025-11-13 02:20:00 UTC)`.
  - `parseStringEmptyAndUnicode`: count 0 → `""`; `"Résumé ü"` round-trips.
  - `parseU32ArrayEmpty`: `00 00 00 00` → `[]` (the not-signed-in board).
- [ ] **Step 2: Run** `make test-mac-recordings`. Expected: FAIL, the functions are not defined.
- [ ] **Step 3: Implement** the codec in `Container.swift` and `Datasets.swift`. Reject a declared length larger than the bytes given (`.short`).
- [ ] **Step 4: Run** `make test-mac-recordings`. Expected: all ContainerTests PASS.
- [ ] **Step 5: Commit** `mac recordings: package scaffold + MTP container codec`.

### Task 2: AE-2 decryptor

**Files:**
- Create: `Sources/NexusMTP/AE2.swift`, `Sources/NexusMTP/Passphrase.swift`, `Tests/NexusMTPTests/AE2Tests.swift`
- Copy into the package as a test resource: `Tests/NexusMTPTests/Fixtures/hello.zip` (from `tests/fixtures/zip_aes/hello.zip`; the Swift test also reads the original path and asserts the two are identical, so they cannot drift).

**Interfaces:**
- Produces:
  - `struct AE2Layout: Equatable, Sendable { var name: String; var dataOffset: Int; var cipherLength: Int; var totalLength: Int }` (`dataOffset` = first ciphertext byte)
  - `func parseAE2Header(_ head: Data, totalLength: Int) throws(AE2Error) -> AE2Layout` (needs only the first `30 + n + 11 + 18` bytes; checks signature `PK\x03\x04`, extra 0x9901, strength 3, method 0, and that `totalLength` equals the size the layout implies)
  - `final class AE2Decryptor { init(passphrase: String, salt: Data, verifier: Data) throws(AE2Error); func update(_ cipher: Data) -> Data; func finish(tag: Data) throws(AE2Error) }`
  - `func normalizePassphrase(_ s: String) -> String` (trim, lowercase, drop spaces; a 30-symbol string with no dashes gets them back in groups of 5)
  - `enum AE2Error: Error, Equatable { case notAE2, sizeMismatch, wrongPassphrase, integrityFailed }`

- [ ] **Step 1: Write the failing tests:**
  - `decryptFixture`: parse `hello.zip` (190 bytes), decrypt with `abcde-fghjk-mnpqr-stvwx-yz012-34567` → plaintext `"NexusAI zip_aes fixture\n"`, layout name `hello.txt`, cipherLength 24; SHA-256 of the output equals the SHA-256 of that string.
  - `decryptChunked`: feed the ciphertext 1, 5, 7, then 11 bytes at a time → same plaintext (the CTR counter crosses block boundaries).
  - `wrongPassphraseFailsAtInit`: `aaaaa-…` → `.wrongPassphrase` from `init`.
  - `flippedByteFailsHMAC`: flip one ciphertext byte → `finish` throws `.integrityFailed`.
  - `truncatedAndOversized`: `totalLength` 189 or 191 → `.sizeMismatch`; first 4 bytes changed → `.notAE2`.
  - `normalizePassphraseForms`: `"  ABCDE FGHJK-mnpqr-stvwx-yz012-34567 "` and `"abcdefghjkmnpqrstvwxyz01234567"` both → `"abcde-fghjk-mnpqr-stvwx-yz012-34567"`.
  - `fixtureMatchesKernel`: package copy bytes == `../../tests/fixtures/zip_aes/hello.zip` (resolved from `#filePath`).
- [ ] **Step 2: Run** `make test-mac-recordings`. Expected: FAIL, the AE2 symbols are not defined.
- [ ] **Step 3: Implement.** PBKDF2 via `CCKeyDerivationPBKDF(kCCPBKDF2, …, kCCPRFHmacAlgSHA1, 1000, …, 66)`. AES-256-CTR by hand: AES-ECB-encrypt (`CCCrypt` with `kCCOptionECBMode`) a 16-byte counter block, little-endian u64 counter starting at 1 in bytes 0..7, XOR. Keep the partial-block keystream across `update` calls. HMAC with `CryptoKit.HMAC<Insecure.SHA1>` over the ciphertext, compared to the 10-byte tag in constant time. A verifier mismatch throws `.wrongPassphrase`.
- [ ] **Step 4: Run** `make test-mac-recordings`. Expected: AE2Tests and ContainerTests PASS.
- [ ] **Step 5: Commit** `mac recordings: AE-2 AES-256 streaming decryptor`.

### Task 3: Session client and copy job over a fake transport

**Files:**
- Create: `Sources/NexusMTP/Transport.swift`, `Sources/NexusMTP/Session.swift`, `Sources/NexusMTP/CopyJob.swift`, `Sources/NexusMTP/FileNames.swift`, `Tests/NexusMTPTests/FakeBoard.swift`, `Tests/NexusMTPTests/SessionTests.swift`, `Tests/NexusMTPTests/CopyJobTests.swift`

**Interfaces:**
- Consumes: Task 1 codec, Task 2 decryptor.
- Produces:
  - `protocol MTPTransport: Sendable { func send(_ data: Data) async throws(MTPError); func receive() async throws(MTPError) -> Data; func nextEvent() async throws(MTPError) -> Container }` (`receive` returns one whole container; the transport reassembles bulk packets by the length field)
  - `actor MTPSession { init(transport: MTPTransport); func open() async throws(MTPError); func friendlyName() async throws(MTPError) -> String; func storageIDs() async throws(MTPError) -> [UInt32]; func objects(storage: UInt32) async throws(MTPError) -> [(handle: UInt32, info: ObjectInfo)]; func readChunk(handle: UInt32, offset: UInt32, maxLength: UInt32) async throws(MTPError) -> Data; func close() async }` (transaction ids from 1, incremented per operation; a non-OK response throws `.response(code)`)
  - `struct CopyResult: Equatable, Sendable { var name: String; var outcome: Outcome; enum Outcome: Equatable, Sendable { case saved(url: URL, sha256: String), wrongPassphrase, integrityFailed, disconnected, failed(String) } }`
  - `func copyObject(session: MTPSession, handle: UInt32, info: ObjectInfo, to folder: URL, passphrase: String?, progress: @Sendable (UInt64) -> Void) async -> CopyResult` (a name ending `.zip` with an AE-2 header is decrypted to the inner name; anything else is copied byte for byte; the zip itself is never written)
  - `func safeFileName(_ s: String) -> String` (keeps the last path component; replaces `/`, `:`, control chars with `_`; strips leading `.`; empty → `recording`)
  - `func uniqueDestination(folder: URL, name: String) -> URL` (`name`, then `name (1).ext`, `name (2).ext`, …)
  - `FakeBoard: MTPTransport` (test only): serves the real `hello.zip` bytes plus one plain file; can be scripted to drop the connection after N chunks or to have no storage.

- [ ] **Step 1: Write the failing tests:**
  - `listsObjectsAfterOpen`: FakeBoard with `hello.txt.zip` (190 bytes) and `notes.txt` → `objects` returns both names and sizes; transaction ids sent are 1, 2, 3, … in order.
  - `noStorageBeforeSignIn`: FakeBoard with no storage → `storageIDs() == []`.
  - `copyDecryptsFixture`: copy `hello.txt.zip` into a temp folder with the fixture passphrase, chunk size forced to 7 → `saved(url: …/hello.txt, sha256: <sha of plaintext>)`, the file holds the plaintext, no `.partial` and no `.zip` remain.
  - `copyPlainFile`: `notes.txt` with `passphrase: nil` → saved byte-identical.
  - `wrongPassphraseWritesNothing`: → `.wrongPassphrase`, folder empty.
  - `tamperedWritesNothing`: FakeBoard flips one ciphertext byte → `.integrityFailed`, folder empty.
  - `unplugMidCopyDeletesPartial`: drop after the first chunk → `.disconnected`, folder empty.
  - `safeFileNameCases`: `"../../etc/passwd"` → `"passwd"`, `"a/b:c"` → `"b_c"`, `".hidden"` → `"hidden"`, `"\u{0}"` → `"recording"`, `"Résumé.txt"` unchanged.
  - `uniqueDestinationCounts`: with `hello.txt` present → `hello (1).txt`; with that also present → `hello (2).txt`; a name with no extension `notes` → `notes (1)`.
- [ ] **Step 2: Run** `make test-mac-recordings`. Expected: FAIL, the session symbols are not defined.
- [ ] **Step 3: Implement.** `MTPSession` reads a data container then the response for each data operation. `copyObject` reads the first chunk, decides zip vs plain from `parseAE2Header`, streams through `AE2Decryptor.update` into `uniqueDestination(...).appendingPathExtension("partial")`, holds back the trailing 10 + 46 + n + 11 + 22 bytes for `finish(tag:)`, then renames. Any thrown error removes the `.partial`. `MTPError.transport` or `.sessionEnded` maps to `.disconnected`.
- [ ] **Step 4: Run** `make test-mac-recordings`. Expected: all three test files PASS.
- [ ] **Step 5: Commit** `mac recordings: read-only MTP session + verified copy job`.

### Task 4: IOUSBHost transport and hot-plug watcher

**Files:**
- Create: `Sources/NexusAIRecordings/USBTransport.swift`, `Sources/NexusAIRecordings/DeviceWatcher.swift`
- Modify: `Package.swift` (executable target `NexusAIRecordings`, links `IOUSBHost` and `IOKit`)

**Interfaces:**
- Consumes: `MTPTransport`, `MTPError` (Task 3).
- Produces:
  - `final class USBTransport: MTPTransport, @unchecked Sendable { static func open(service: io_service_t) throws(MTPError) -> USBTransport; func cancel(transactionID: UInt32); func close() }`
  - `@MainActor final class DeviceWatcher: ObservableObject { @Published var transport: USBTransport?; func start() }`

- [ ] **Step 1: Implement `DeviceWatcher`.** Match with `IOServiceMatching("IOUSBHostInterface")` plus `idVendor 0x1209`, `idProduct 0x0001`, `bInterfaceClass 6`. Add arrival and removal notifications through `IONotificationPortCreate` on the main run loop. Arrival opens a `USBTransport`; removal closes it and sets `transport = nil`.
- [ ] **Step 2: Implement `USBTransport`.** Open with `IOUSBHostInterface(__ioService:options: [.deviceSeize], queue:interestHandler:)`. Find the bulk OUT, bulk IN and interrupt IN pipes from the endpoint descriptors. `send` writes with `sendIORequest`. `receive` reads 512-byte-aligned buffers until the container's length field is met. `nextEvent` reads the interrupt pipe. `cancel` sends class request `0x64` (bmRequestType `0x21`, 6-byte payload `0x4001` + tid). After a stall, send `0x66` Device Reset, clear the halt and throw `.transport("stall")`. A removal or abort throws `.sessionEnded`.
- [ ] **Step 3: Build.** Run `cd desktop/macos-recordings && swift build -c release`. Expected: it builds with no warnings in `NexusAIRecordings` under strict concurrency. Then run `make test-mac-recordings`; expected: still PASS.
- [ ] **Step 4: Commit** `mac recordings: IOUSBHost transport (device seize) + hot-plug watcher`. This task has no unit test because it is hardware glue. G3 step 10 (Task 5) is its gate, so say that in the commit body.

### Task 5: SwiftUI app, .app bundle, docs

**Files:**
- Create: `Sources/NexusAIRecordings/App.swift`, `Sources/NexusAIRecordings/MainView.swift`, `Sources/NexusAIRecordings/AppModel.swift`, `desktop/macos-recordings/Info.plist`, `desktop/macos-recordings/make_app.sh`, `desktop/macos-recordings/README.md`
- Modify: `Makefile` (target `mac-recordings-app` → `bash desktop/macos-recordings/make_app.sh`, output `dist/NexusAI Recordings.app`; add to `make help`), `HANDBOOK.md` (in "Copying recordings to a PC", one line: "macOS: use `NexusAI Recordings.app` (`make mac-recordings-app`); Finder and Archive Utility cannot open MTP or AES zips."), `docs/evidence/board/2026-11-xx-usb-mtp-g3.md` (replace step 10 and the macOS operator line), `AGENTS.md` (one bullet under `desktop/`)

**Interfaces:**
- Consumes: everything above.
- Produces: `@MainActor final class AppModel: ObservableObject` with `status: Status` (`.noBoard`, `.signInOnBoard`, `.connected(name: String)`), `files: [Item]`, `selection: Set<UInt32>`, `results: [CopyResult]`, `func copySelected(to: URL, passphrase: String?) async`, `func clearPassphrase()`.

- [ ] **Step 1: Write the failing test** `AppModelLogicTests` in `NexusMTPTests`. Put the pure status reducer in `NexusMTP` as `func nextStatus(hasTransport: Bool, storageIDs: [UInt32]?, friendlyName: String?) -> BoardStatus`. Cases: no transport → `.noBoard`; transport with `[]` → `.signInOnBoard`; transport with `[0x00010001]` and name `"NexusAI 5B"` → `.connected(name: "NexusAI 5B")`.
- [ ] **Step 2: Run** `make test-mac-recordings`. Expected: FAIL, `nextStatus` is not defined.
- [ ] **Step 3: Implement** `nextStatus`, then `AppModel` and `MainView`. Window layout:
  - a status line using the Global Constraints copy;
  - a table (Name, Size, Modified) with checkboxes;
  - a "Copy to…" button that opens an `NSOpenPanel` folder picker;
  - a passphrase `SecureField` sheet, shown once per session when any selected name ends `.zip`;
  - a per-file progress bar and a results list (saved with sha256, or the failure text).

  On `StoreAdded`/`StoreRemoved`, refresh. On `StoreRemoved` or disconnect, call `clearPassphrase()`. `make_app.sh` builds `swift build -c release`, creates `Contents/{MacOS,Resources}`, copies the binary and `Info.plist` (`CFBundleIdentifier org.nexusai.recordings`, `LSMinimumSystemVersion 13.0`, `CFBundleName NexusAI Recordings`), then runs `codesign --force -s - --options runtime`.
- [ ] **Step 4: Run** `make test-mac-recordings` and `make mac-recordings-app`. Expected: tests PASS, `dist/NexusAI Recordings.app` exists, `codesign -v` succeeds, and the app launches and shows "No board connected" (`open "dist/NexusAI Recordings.app"`, quit after the check).
- [ ] **Step 5: Write `README.md`**: build, run, and distribution (Developer ID signing, `xcrun notarytool submit … --wait`, `xcrun stapler staple`; without it Gatekeeper blocks the app on other Macs). Write the new G3 step 10: "macOS 13+: open NexusAI Recordings.app, plug in, sign in on the board, copy one zip with the passphrase, saved sha256 equals `rec exported`; Image Capture did not grab the device". Run `python3 tools/ci/check_tree_hygiene.py` and the handbook tests (`cargo test --locked --target host-tuple --test kernel_unit_tests handbook`). Expected: no new failures; note in the ledger that the handbook corpus budget was red before this change.
- [ ] **Step 6: Commit** `mac recordings: SwiftUI app, .app bundle, docs + G3 macOS step`.
