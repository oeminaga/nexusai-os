import Foundation
import Testing
@testable import NexusMTP

/// Byte builder for board-shaped payloads (layout from src/kernel/mtp_proto.rs).
struct LE {
    var d = Data()
    mutating func u8(_ v: UInt8) { d.append(v) }
    mutating func u16(_ v: UInt16) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
    mutating func u32(_ v: UInt32) { withUnsafeBytes(of: v.littleEndian) { d.append(contentsOf: $0) } }
    mutating func str(_ s: String) {
        let units = Array(s.utf16)
        if units.isEmpty { u8(0); return }
        u8(UInt8(units.count + 1))
        for u in units { u16(u) }
        u16(0)
    }
}

/// The board's GetObjectInfo dataset for one root-level file.
func boardObjectInfo(name: String, size: UInt32, date: String) -> Data {
    var w = LE()
    w.u32(0x0001_0001); w.u16(0x3000); w.u16(0x0001); w.u32(size); w.u16(0)
    for _ in 0..<7 { w.u32(0) }
    w.u16(0); w.u32(0); w.u32(0)
    w.str(name); w.str(date); w.str(date); w.str("")
    return w.d
}

@Test func encodeCommandOpenSession() {
    let b = encodeCommand(code: 0x1002, transactionID: 1, params: [1])
    #expect(Array(b) == [0x10, 0, 0, 0, 0x01, 0, 0x02, 0x10, 0x01, 0, 0, 0, 0x01, 0, 0, 0])
}

@Test func parseResponseOK() throws {
    let c = try parseContainer(Data([0x0C, 0, 0, 0, 0x03, 0, 0x01, 0x20, 0x07, 0, 0, 0]))
    #expect(c.type == .response)
    #expect(c.code == 0x2001)
    #expect(c.transactionID == 7)
    #expect(c.params == [])
}

@Test func parseEventStoreAdded() throws {
    var w = LE()
    w.u32(16); w.u16(4); w.u16(0x4004); w.u32(0); w.u32(0x0001_0001)
    let c = try parseContainer(w.d)
    #expect(c.type == .event)
    #expect(c.code == 0x4004)
    #expect(c.params == [0x0001_0001])
}

@Test func parseShortThrows() {
    #expect(throws: MTPError.short) { try parseContainer(Data(repeating: 0, count: 11)) }
    var w = LE()
    w.u32(12); w.u16(9); w.u16(0); w.u32(0)
    #expect(throws: MTPError.badType(9)) { try parseContainer(w.d) }
    var long = LE()
    long.u32(40); long.u16(2); long.u16(0x1009); long.u32(1)
    #expect(throws: MTPError.short) { try parseContainer(long.d) }
}

@Test func parseDataKeepsPayload() throws {
    var w = LE()
    w.u32(15); w.u16(2); w.u16(0x1009); w.u32(3); w.u8(0xAA); w.u8(0xBB); w.u8(0xCC)
    let c = try parseContainer(w.d)
    #expect(c.type == .data)
    #expect(c.payload == Data([0xAA, 0xBB, 0xCC]))
    #expect(c.params == [])
}

@Test func parseObjectInfoHello() throws {
    let info = try parseObjectInfo(boardObjectInfo(name: "hello.txt.zip", size: 190, date: "20251113T022000"))
    var comps = DateComponents()
    comps.year = 2025; comps.month = 11; comps.day = 13; comps.hour = 2; comps.minute = 20
    var cal = Calendar(identifier: .gregorian)
    cal.timeZone = TimeZone(identifier: "UTC")!
    #expect(info == ObjectInfo(storageID: 0x0001_0001, size: 190, name: "hello.txt.zip", modified: cal.date(from: comps)))
}

@Test func parseStringEmptyAndUnicode() throws {
    var w = LE()
    w.str(""); w.str("Résumé ü")
    var at = 0
    #expect(try parseMTPString(w.d, at: &at) == "")
    #expect(try parseMTPString(w.d, at: &at) == "Résumé ü")
    #expect(at == w.d.count)
    #expect(throws: MTPError.badString) {
        var i = 0
        _ = try parseMTPString(Data([5, 0x41, 0]), at: &i)
    }
}

@Test func parseU32ArrayEmpty() throws {
    #expect(try parseU32Array(Data([0, 0, 0, 0])) == [])
    var w = LE()
    w.u32(1); w.u32(0x0001_0001)
    #expect(try parseU32Array(w.d) == [0x0001_0001])
    #expect(throws: MTPError.short) { try parseU32Array(Data([2, 0, 0, 0, 1, 0, 0, 0])) }
}
