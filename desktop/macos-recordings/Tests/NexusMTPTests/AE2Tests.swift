import CryptoKit
import Foundation
import Testing
@testable import NexusMTP

// Fixture from the kernel: tests/fixtures/zip_aes/hello.zip, made by
// src/kernel/zip_aes.rs and decoded independently by pyzipper.
let fixturePass = "abcde-fghjk-mnpqr-stvwx-yz012-34567"
let fixturePlain = Data("NexusAI zip_aes fixture\n".utf8)

func fixtureZip() throws -> Data {
    let url = try #require(Bundle.module.url(forResource: "hello", withExtension: "zip", subdirectory: "Fixtures"))
    return try Data(contentsOf: url)
}

func sha256Hex(_ d: Data) -> String {
    SHA256.hash(data: d).map { String(format: "%02x", $0) }.joined()
}

/// Decrypt a whole archive in `chunk`-byte pieces.
func decryptWhole(_ zip: Data, pass: String, chunk: Int) throws -> Data {
    let layout = try parseAE2Header(zip, totalLength: zip.count)
    let salt = zip.subdata(in: layout.dataOffset - 18 ..< layout.dataOffset - 2)
    let verifier = zip.subdata(in: layout.dataOffset - 2 ..< layout.dataOffset)
    let dec = try AE2Decryptor(passphrase: pass, salt: salt, verifier: verifier)
    let cipher = zip.subdata(in: layout.dataOffset ..< layout.dataOffset + layout.cipherLength)
    var out = Data()
    var i = 0
    while i < cipher.count {
        let j = min(i + chunk, cipher.count)
        out.append(dec.update(cipher.subdata(in: i ..< j)))
        i = j
    }
    let tagAt = layout.dataOffset + layout.cipherLength
    try dec.finish(tag: zip.subdata(in: tagAt ..< tagAt + 10))
    return out
}

@Test func decryptFixture() throws {
    let zip = try fixtureZip()
    #expect(zip.count == 190)
    let layout = try parseAE2Header(zip, totalLength: zip.count)
    #expect(layout.name == "hello.txt")
    #expect(layout.cipherLength == 24)
    #expect(layout.totalLength == 190)
    let plain = try decryptWhole(zip, pass: fixturePass, chunk: 4096)
    #expect(plain == fixturePlain)
    #expect(sha256Hex(plain) == sha256Hex(fixturePlain))
}

@Test func decryptChunked() throws {
    let zip = try fixtureZip()
    for chunk in [1, 5, 7, 11] {
        #expect(try decryptWhole(zip, pass: fixturePass, chunk: chunk) == fixturePlain)
    }
}

@Test func wrongPassphraseFailsAtInit() throws {
    let zip = try fixtureZip()
    #expect(throws: AE2Error.wrongPassphrase) {
        _ = try decryptWhole(zip, pass: "aaaaa-aaaaa-aaaaa-aaaaa-aaaaa-aaaaa", chunk: 64)
    }
}

@Test func flippedByteFailsHMAC() throws {
    var zip = try fixtureZip()
    let layout = try parseAE2Header(zip, totalLength: zip.count)
    zip[layout.dataOffset + 3] ^= 0x01
    #expect(throws: AE2Error.integrityFailed) { _ = try decryptWhole(zip, pass: fixturePass, chunk: 64) }
}

@Test func truncatedAndOversized() throws {
    let zip = try fixtureZip()
    #expect(throws: AE2Error.sizeMismatch) { try parseAE2Header(zip, totalLength: 189) }
    #expect(throws: AE2Error.sizeMismatch) { try parseAE2Header(zip, totalLength: 191) }
    var bad = zip
    bad[0] = 0x00
    #expect(throws: AE2Error.notAE2) { try parseAE2Header(bad, totalLength: bad.count) }
    var notAES = zip
    notAES[8] = 0x00 // compression method 99 -> 0: a plain stored zip
    #expect(throws: AE2Error.notAE2) { try parseAE2Header(notAES, totalLength: notAES.count) }
    #expect(throws: AE2Error.notAE2) { try parseAE2Header(zip.prefix(20), totalLength: 190) }
}

@Test func normalizePassphraseForms() {
    #expect(normalizePassphrase("  ABCDE FGHJK-mnpqr-stvwx-yz012-34567 ") == fixturePass)
    #expect(normalizePassphrase("abcdefghjkmnpqrstvwxyz01234567") == fixturePass)
    #expect(normalizePassphrase(fixturePass) == fixturePass)
}

@Test func fixtureMatchesKernel() throws {
    let kernel = URL(fileURLWithPath: #filePath)
        .deletingLastPathComponent() // NexusMTPTests
        .deletingLastPathComponent() // Tests
        .deletingLastPathComponent() // macos-recordings
        .deletingLastPathComponent() // desktop
        .deletingLastPathComponent() // repo root
        .appendingPathComponent("tests/fixtures/zip_aes/hello.zip")
    #expect(try Data(contentsOf: kernel) == fixtureZip())
}
