import Foundation
import Testing
@testable import NexusMTP

@Test func listsObjectsAfterOpen() async throws {
    let board = FakeBoard(files: [.init(name: "hello.txt.zip", bytes: try fixtureZip()),
                                  .init(name: "notes.txt", bytes: Data("plain notes\n".utf8))])
    let s = MTPSession(transport: board)
    try await s.open()
    #expect(try await s.friendlyName() == "NexusAI 5B")
    let ids = try await s.storageIDs()
    #expect(ids == [0x0001_0001])
    let objs = try await s.objects(storage: ids[0])
    #expect(objs.map(\.info.name) == ["hello.txt.zip", "notes.txt"])
    #expect(objs.map(\.info.size) == [190, 12])
    #expect(objs.map(\.handle) == [1, 2])
    let tids = board.sentTransactionIDs
    #expect(tids == Array(1...UInt32(tids.count)))
}

@Test func noStorageBeforeSignIn() async throws {
    let board = FakeBoard(files: [], hasStorage: false)
    let s = MTPSession(transport: board)
    try await s.open()
    #expect(try await s.storageIDs() == [])
}

@Test func badHandleIsResponseError() async throws {
    let s = MTPSession(transport: FakeBoard(files: []))
    try await s.open()
    await #expect(throws: MTPError.response(0x2009)) { _ = try await s.readChunk(handle: 9, offset: 0, maxLength: 16) }
}

@Test func sessionSendsOnlyReadOperations() async throws {
    let board = FakeBoard(files: [.init(name: "notes.txt", bytes: Data("x".utf8))])
    let s = MTPSession(transport: board)
    try await s.open()
    _ = try await s.friendlyName()
    let objs = try await s.objects(storage: 0x0001_0001)
    _ = await copyObject(session: s, handle: objs[0].handle, info: objs[0].info,
                         to: try tempFolder(), passphrase: nil, progress: { _ in })
    await s.close()
    let readOnly: Set<UInt16> = [0x1001, 0x1002, 0x1003, 0x1004, 0x1005, 0x1007, 0x1008, 0x101B, 0x1015]
    #expect(Set(board.sentCodes).isSubset(of: readOnly))
}

func tempFolder() throws -> URL {
    let u = FileManager.default.temporaryDirectory.appendingPathComponent("nexus-mtp-\(UUID().uuidString)")
    try FileManager.default.createDirectory(at: u, withIntermediateDirectories: true)
    return u
}

/// Final review I1: actor re-entrancy let a refresh's send/receive land
/// between a copy's data and response, desyncing the link for good.
@Test func concurrentTransactionsStayOrdered() async throws {
    let bytes = Data((0..<20_000).map { UInt8($0 & 0xFF) })
    let board = FakeBoard(files: [.init(name: "big.bin", bytes: bytes)])
    board.yields = true
    let s = MTPSession(transport: board)
    try await s.open()
    let o = try await s.objects(storage: mtpStorageID)[0]
    let dir = try tempFolder()
    try await withThrowingTaskGroup(of: Void.self) { g in
        g.addTask {
            let r = await copyObject(session: s, handle: o.handle, info: o.info, to: dir,
                                     passphrase: nil, chunkSize: 512, progress: { _ in })
            #expect(r.outcome == .saved(url: dir.appendingPathComponent("big.bin"), sha256: sha256Hex(bytes)))
        }
        for _ in 0..<20 {
            g.addTask {
                let ids = try await s.storageIDs()
                #expect(ids == [mtpStorageID])
            }
        }
        try await g.waitForAll()
    }
}

/// Final review I1 (recovery): a late response left in the pipe by an
/// earlier timeout is skipped instead of failing every later transaction.
@Test func staleResponseIsSkipped() async throws {
    let board = FakeBoard(files: [.init(name: "notes.txt", bytes: Data("x".utf8))])
    let s = MTPSession(transport: board)
    try await s.open()
    board.injectStale = true
    #expect(try await s.storageIDs() == [mtpStorageID])
    #expect(try await s.objects(storage: mtpStorageID).count == 1)
}
