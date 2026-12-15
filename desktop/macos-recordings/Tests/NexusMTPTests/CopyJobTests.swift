import Foundation
import Testing
@testable import NexusMTP

private func contents(_ folder: URL) throws -> [String] {
    try FileManager.default.contentsOfDirectory(atPath: folder.path).sorted()
}

private func copyFirst(_ board: FakeBoard, pass: String?, chunk: UInt32 = 7) async throws -> (CopyResult, URL) {
    let s = MTPSession(transport: board)
    try await s.open()
    let o = try await s.objects(storage: 0x0001_0001)[0]
    let dir = try tempFolder()
    let r = await copyObject(session: s, handle: o.handle, info: o.info, to: dir,
                             passphrase: pass, chunkSize: chunk, progress: { _ in })
    return (r, dir)
}

@Test func copyDecryptsFixture() async throws {
    let (r, dir) = try await copyFirst(FakeBoard(files: [.init(name: "hello.txt.zip", bytes: try fixtureZip())]),
                                       pass: fixturePass)
    let out = dir.appendingPathComponent("hello.txt")
    #expect(r == CopyResult(name: "hello.txt.zip", outcome: .saved(url: out, sha256: sha256Hex(fixturePlain))))
    #expect(try Data(contentsOf: out) == fixturePlain)
    #expect(try contents(dir) == ["hello.txt"])
}

@Test func copyAcceptsRetypedPassphrase() async throws {
    let (r, _) = try await copyFirst(FakeBoard(files: [.init(name: "hello.txt.zip", bytes: try fixtureZip())]),
                                     pass: "ABCDEFGHJKMNPQRSTVWXYZ01234567")
    guard case .saved = r.outcome else { Issue.record("expected saved, got \(r.outcome)"); return }
}

@Test func copyPlainFile() async throws {
    let bytes = Data((0..<1000).map { UInt8($0 & 0xFF) })
    let (r, dir) = try await copyFirst(FakeBoard(files: [.init(name: "notes.txt", bytes: bytes)]), pass: nil, chunk: 64)
    let out = dir.appendingPathComponent("notes.txt")
    #expect(r.outcome == .saved(url: out, sha256: sha256Hex(bytes)))
    #expect(try Data(contentsOf: out) == bytes)
}

@Test func encryptedWithoutPassphraseWritesNothing() async throws {
    let (r, dir) = try await copyFirst(FakeBoard(files: [.init(name: "hello.txt.zip", bytes: try fixtureZip())]), pass: nil)
    #expect(r.outcome == .wrongPassphrase)
    #expect(try contents(dir) == [])
}

@Test func wrongPassphraseWritesNothing() async throws {
    let (r, dir) = try await copyFirst(FakeBoard(files: [.init(name: "hello.txt.zip", bytes: try fixtureZip())]),
                                       pass: "aaaaa-aaaaa-aaaaa-aaaaa-aaaaa-aaaaa")
    #expect(r.outcome == .wrongPassphrase)
    #expect(try contents(dir) == [])
}

@Test func tamperedWritesNothing() async throws {
    var zip = try fixtureZip()
    zip[zip.count - 100] ^= 0x01 // inside the ciphertext (offset 90 of 190)
    let (r, dir) = try await copyFirst(FakeBoard(files: [.init(name: "hello.txt.zip", bytes: zip)]), pass: fixturePass)
    #expect(r.outcome == .integrityFailed)
    #expect(try contents(dir) == [])
}

@Test func unplugMidCopyDeletesPartial() async throws {
    // 10 KB in 64-byte chunks: the 4 KiB head read succeeds, the partial
    // exists, and the link drops mid-file on the third read.
    let board = FakeBoard(files: [.init(name: "big.bin", bytes: Data(repeating: 0x5A, count: 10_000))])
    board.dropAfterChunks = 3
    let (r, dir) = try await copyFirst(board, pass: nil, chunk: 64)
    #expect(r.outcome == .disconnected)
    #expect(try contents(dir) == [])
}

@Test func unplugDuringEncryptedHeadWritesNothing() async throws {
    let board = FakeBoard(files: [.init(name: "hello.txt.zip", bytes: try fixtureZip())])
    board.dropAfterChunks = 1
    let (r, dir) = try await copyFirst(board, pass: fixturePass)
    #expect(r.outcome == .disconnected)
    #expect(try contents(dir) == [])
}

@Test func existingFileIsNotOverwritten() async throws {
    let board = FakeBoard(files: [.init(name: "notes.txt", bytes: Data("new".utf8))])
    let s = MTPSession(transport: board)
    try await s.open()
    let o = try await s.objects(storage: 0x0001_0001)[0]
    let dir = try tempFolder()
    try Data("old".utf8).write(to: dir.appendingPathComponent("notes.txt"))
    let r = await copyObject(session: s, handle: o.handle, info: o.info, to: dir, passphrase: nil, progress: { _ in })
    #expect(r.outcome == .saved(url: dir.appendingPathComponent("notes (1).txt"), sha256: sha256Hex(Data("new".utf8))))
    #expect(try Data(contentsOf: dir.appendingPathComponent("notes.txt")) == Data("old".utf8))
}

@Test func safeFileNameCases() {
    #expect(safeFileName("../../etc/passwd") == "passwd")
    #expect(safeFileName("a/b:c") == "b_c")
    #expect(safeFileName(".hidden") == "hidden")
    #expect(safeFileName("\u{0}") == "recording")
    #expect(safeFileName("..") == "recording")
    #expect(safeFileName("Résumé.txt") == "Résumé.txt")
    #expect(safeFileName("a\u{7}b.txt") == "ab.txt")
}

@Test func uniqueDestinationCounts() throws {
    let dir = try tempFolder()
    #expect(uniqueDestination(folder: dir, name: "hello.txt").lastPathComponent == "hello.txt")
    try Data().write(to: dir.appendingPathComponent("hello.txt"))
    #expect(uniqueDestination(folder: dir, name: "hello.txt").lastPathComponent == "hello (1).txt")
    try Data().write(to: dir.appendingPathComponent("hello (1).txt"))
    #expect(uniqueDestination(folder: dir, name: "hello.txt").lastPathComponent == "hello (2).txt")
    try Data().write(to: dir.appendingPathComponent("notes"))
    #expect(uniqueDestination(folder: dir, name: "notes").lastPathComponent == "notes (1)")
}

final class TaskBox: @unchecked Sendable {
    var task: Task<CopyResult, Never>?
    var chunks = 0
}

/// Final review I2: a cancelled copy leaves nothing behind.
@Test func cancelMidCopyDeletesPartial() async throws {
    let board = FakeBoard(files: [.init(name: "big.bin", bytes: Data(repeating: 1, count: 10_000))])
    let s = MTPSession(transport: board)
    try await s.open()
    let o = try await s.objects(storage: mtpStorageID)[0]
    let dir = try tempFolder()
    let box = TaskBox()
    board.onChunk = { [box] in
        box.chunks += 1
        if box.chunks == 3 { box.task?.cancel() }
    }
    let t = Task { await copyObject(session: s, handle: o.handle, info: o.info, to: dir,
                                    passphrase: nil, chunkSize: 64, progress: { _ in }) }
    box.task = t
    let r = await t.value
    #expect(r.outcome == .cancelled)
    #expect(try contents(dir) == [])
}

/// Final review I2: the model learns the partial's path (to delete it on quit).
@Test func partialPathIsReported() async throws {
    final class Seen: @unchecked Sendable { var urls: [URL?] = [] }
    let seen = Seen()
    let board = FakeBoard(files: [.init(name: "notes.txt", bytes: Data("hello".utf8))])
    let s = MTPSession(transport: board)
    try await s.open()
    let o = try await s.objects(storage: mtpStorageID)[0]
    let dir = try tempFolder()
    _ = await copyObject(session: s, handle: o.handle, info: o.info, to: dir, passphrase: nil,
                         progress: { _ in }, partial: { seen.urls.append($0) })
    #expect(seen.urls.count == 2)
    #expect(seen.urls.first??.lastPathComponent == "notes.txt.partial")
    #expect(seen.urls.last! == nil)
}

/// Final review I3: the board ending the export session mid-copy answers
/// 0x2009 for the handle; that is a disconnect, not a refusal.
@Test func storeRemovedMidCopyIsDisconnected() async throws {
    let board = FakeBoard(files: [.init(name: "big.bin", bytes: Data(repeating: 2, count: 10_000))])
    board.endSessionAfterChunks = 2
    let (r, dir) = try await copyFirst(board, pass: nil, chunk: 64)
    #expect(r.outcome == .disconnected)
    #expect(r.outcome.message == "Board disconnected — file not saved.")
    #expect(try contents(dir) == [])
}

/// Final review I4: the board caps ObjectInfo size at u32::MAX for plain
/// exports over 4 GiB; copying that many bytes would save a truncated file.
@Test func oversizedPlainIsRefused() async throws {
    let board = FakeBoard(files: [.init(name: "huge.mp4", bytes: Data(repeating: 3, count: 100), reportedSize: 0xFFFF_FFFF)])
    let (r, dir) = try await copyFirst(board, pass: nil)
    #expect(r.outcome == .failed("Too large for this app (over 4 GiB)."))
    #expect(try contents(dir) == [])
}

/// Final review I5: a zip that is not the board's exact AE-2 shape is
/// rejected, never copied through as a plain file.
@Test func malformedZipIsNotCopiedPlain() async throws {
    var zip = try fixtureZip()
    zip[47] = 1 // AES strength 3 -> 1 (AES-128) in the 0x9901 extra field
    let (r, dir) = try await copyFirst(FakeBoard(files: [.init(name: "hello.txt.zip", bytes: zip)]), pass: fixturePass)
    #expect(r.outcome == .integrityFailed)
    #expect(try contents(dir) == [])
}

/// Final review I5: the trailer (central directory + EOCD) is checked too.
@Test func badEOCDFails() async throws {
    var zip = try fixtureZip()
    zip[zip.count - 22] ^= 0xFF // EOCD signature
    let (r, dir) = try await copyFirst(FakeBoard(files: [.init(name: "hello.txt.zip", bytes: zip)]), pass: fixturePass)
    #expect(r.outcome == .integrityFailed)
    #expect(try contents(dir) == [])
}

/// Final review M2 (re-graded Important): a user's own `<name>.partial`
/// must not be truncated and then deleted.
@Test func existingPartialIsNotTouched() async throws {
    let board = FakeBoard(files: [.init(name: "notes.txt", bytes: Data("new".utf8))])
    let s = MTPSession(transport: board)
    try await s.open()
    let o = try await s.objects(storage: mtpStorageID)[0]
    let dir = try tempFolder()
    try Data("mine".utf8).write(to: dir.appendingPathComponent("notes.txt.partial"))
    let r = await copyObject(session: s, handle: o.handle, info: o.info, to: dir, passphrase: nil, progress: { _ in })
    #expect(r.outcome == .saved(url: dir.appendingPathComponent("notes (1).txt"), sha256: sha256Hex(Data("new".utf8))))
    #expect(try Data(contentsOf: dir.appendingPathComponent("notes.txt.partial")) == Data("mine".utf8))
}
