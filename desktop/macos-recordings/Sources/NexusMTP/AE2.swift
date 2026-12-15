// WinZip AE-2 (AES-256) reader for the board's one-entry exports
// (2026-11-17).  The writer is src/kernel/zip_aes.rs; its layout table is
// the authority:
//
//   local header 30 + n | extra 0x9901 (11) | salt 16 | verifier 2 |
//   ciphertext p | HMAC-SHA1/10 | central dir 46 + n + 11 | EOCD 22
//
// Why the Mac needs its own reader: Archive Utility and /usr/bin/unzip do
// not implement AE-2, so without this a clinician needs Keka or 7-Zip.
// Only the exact shape the board writes is accepted — anything else is
// `.notAE2` and is never decrypted, so a stray file cannot steer the parser.
import CommonCrypto
import CryptoKit
import Foundation

public enum AE2Error: Error, Equatable, Sendable {
    case notAE2
    case sizeMismatch
    case wrongPassphrase
    case integrityFailed
}

public struct AE2Layout: Equatable, Sendable {
    /// The inner file name (what the plain copy is saved as).
    public var name: String
    /// Offset of the first ciphertext byte; salt + verifier sit just before.
    public var dataOffset: Int
    public var cipherLength: Int
    public var totalLength: Int
}

let ae2SaltLength = 16
let ae2VerifierLength = 2
let ae2TagLength = 10
private let localHeaderLength = 30
private let aesExtraLength = 11
private let centralHeaderLength = 46
private let eocdLength = 22

/// Bytes `parseAE2Header` needs for a name of `nameLength` UTF-8 bytes.
public func ae2HeaderLength(nameLength: Int) -> Int {
    localHeaderLength + nameLength + aesExtraLength + ae2SaltLength + ae2VerifierLength
}

/// Bytes after the ciphertext: tag + central directory + EOCD.
public func ae2TrailerLength(nameLength: Int) -> Int {
    ae2TagLength + centralHeaderLength + nameLength + aesExtraLength + eocdLength
}

/// Parse the head of an archive whose full size is `totalLength`.  `head`
/// needs at least `ae2HeaderLength(nameLength:)` bytes.
public func parseAE2Header(_ head: Data, totalLength: Int) throws(AE2Error) -> AE2Layout {
    guard head.count >= localHeaderLength,
          head.le32(at: 0) == 0x0403_4B50, // "PK\x03\x04"
          head.le16(at: 8) == 99 // compression method 99 = WinZip AES
    else { throw .notAE2 }
    let nameLength = Int(head.le16(at: 26))
    let extraLength = Int(head.le16(at: 28))
    guard extraLength == aesExtraLength,
          head.count >= ae2HeaderLength(nameLength: nameLength)
    else { throw .notAE2 }
    let e = localHeaderLength + nameLength
    guard head.le16(at: e) == 0x9901, head.le16(at: e + 2) == 7,
          head.le16(at: e + 4) == 2, // AE-2: CRC is 0, the HMAC authenticates
          head[head.startIndex + e + 6] == 0x41, head[head.startIndex + e + 7] == 0x45, // "AE"
          head[head.startIndex + e + 8] == 3, // AES-256
          head.le16(at: e + 9) == 0 // stored
    else { throw .notAE2 }
    let compressed = Int(head.le32(at: 18))
    let overhead = ae2SaltLength + ae2VerifierLength + ae2TagLength
    guard compressed >= overhead else { throw .notAE2 }
    let nameBytes = head.subdata(in: head.startIndex + localHeaderLength ..< head.startIndex + e)
    guard let name = String(data: nameBytes, encoding: .utf8) else { throw .notAE2 }
    let implied = localHeaderLength + nameLength + aesExtraLength + compressed
        + centralHeaderLength + nameLength + aesExtraLength + eocdLength
    guard implied == totalLength else { throw .sizeMismatch }
    return AE2Layout(name: name,
                     dataOffset: ae2HeaderLength(nameLength: nameLength),
                     cipherLength: compressed - overhead,
                     totalLength: totalLength)
}

/// Check the bytes after the tag: central directory header then EOCD, one
/// entry, central directory where the layout puts it (final review I5).
public func verifyAE2Trailer(_ trailer: Data, layout: AE2Layout) throws(AE2Error) {
    let nameLength = layout.dataOffset - ae2HeaderLength(nameLength: 0)
    guard trailer.count == centralHeaderLength + nameLength + aesExtraLength + eocdLength,
          trailer.le32(at: 0) == 0x0201_4B50 // central directory header
    else { throw .integrityFailed }
    let e = trailer.count - eocdLength
    let cdOffset = layout.dataOffset + layout.cipherLength + ae2TagLength
    guard trailer.le32(at: e) == 0x0605_4B50, // EOCD
          trailer.le16(at: e + 8) == 1, trailer.le16(at: e + 10) == 1,
          Int(trailer.le32(at: e + 12)) == centralHeaderLength + nameLength + aesExtraLength,
          Int(trailer.le32(at: e + 16)) == cdOffset
    else { throw .integrityFailed }
}

/// Streaming AES-256-CTR (WinZip: little-endian counter from 1) + HMAC-SHA1.
public final class AE2Decryptor {
    private var cryptor: CCCryptorRef?
    private var hmac: HMAC<Insecure.SHA1>
    private var counter: UInt64 = 1
    private var keystream = [UInt8]()
    private var used = 0

    public init(passphrase: String, salt: Data, verifier: Data) throws(AE2Error) {
        guard salt.count == ae2SaltLength, verifier.count == ae2VerifierLength else { throw .notAE2 }
        var derived = [UInt8](repeating: 0, count: 66)
        let pass = Array(passphrase.utf8)
        let rc = salt.withUnsafeBytes { s in
            pass.withUnsafeBufferPointer { p in
                p.baseAddress!.withMemoryRebound(to: Int8.self, capacity: max(p.count, 1)) { pp in
                    CCKeyDerivationPBKDF(CCPBKDFAlgorithm(kCCPBKDF2), pp, p.count,
                                         s.bindMemory(to: UInt8.self).baseAddress, s.count,
                                         CCPseudoRandomAlgorithm(kCCPRFHmacAlgSHA1), 1000,
                                         &derived, derived.count)
                }
            }
        }
        defer { derived.withUnsafeMutableBytes { _ = memset_s($0.baseAddress, $0.count, 0, $0.count) } }
        guard rc == kCCSuccess else { throw .notAE2 }
        // Verifier first: a wrong passphrase fails here, before any output.
        guard constantTimeEqual(Array(derived[64..<66]), Array(verifier)) else { throw .wrongPassphrase }
        hmac = HMAC<Insecure.SHA1>(key: SymmetricKey(data: derived[32..<64]))
        var ref: CCCryptorRef?
        let status = derived.withUnsafeBytes { k in
            CCCryptorCreate(CCOperation(kCCEncrypt), CCAlgorithm(kCCAlgorithmAES),
                            CCOptions(kCCOptionECBMode), k.baseAddress, 32, nil, &ref)
        }
        guard status == kCCSuccess else { throw .notAE2 }
        cryptor = ref
    }

    deinit {
        if let c = cryptor { CCCryptorRelease(c) }
    }

    /// Decrypt the next ciphertext bytes (any length; state carries over).
    public func update(_ cipher: Data) -> Data {
        hmac.update(data: cipher)
        var out = [UInt8](cipher)
        var i = 0
        while i < out.count {
            if used == keystream.count { refill(blocksFor: out.count - i) }
            let n = min(keystream.count - used, out.count - i)
            for k in 0..<n { out[i + k] ^= keystream[used + k] }
            used += n
            i += n
        }
        return Data(out)
    }

    /// Check the 10-byte tag after the last `update`.
    public func finish(tag: Data) throws(AE2Error) {
        let mac = Array(hmac.finalize().prefix(ae2TagLength))
        guard tag.count == ae2TagLength, constantTimeEqual(mac, Array(tag)) else { throw .integrityFailed }
    }

    /// Encrypt `blocks` counter blocks in one CommonCrypto call (one call per
    /// 16 bytes would cost ~64M calls on a 1 GiB recording).
    private func refill(blocksFor remaining: Int) {
        let blocks = max(1, min((remaining + 15) / 16, 4096))
        var input = [UInt8](repeating: 0, count: blocks * 16)
        for b in 0..<blocks {
            withUnsafeBytes(of: counter.littleEndian) { input.replaceSubrange(b * 16 ..< b * 16 + 8, with: $0) }
            counter &+= 1
        }
        keystream = [UInt8](repeating: 0, count: input.count)
        var moved = 0
        _ = CCCryptorUpdate(cryptor, input, input.count, &keystream, keystream.count, &moved)
        used = 0
    }
}

func constantTimeEqual(_ a: [UInt8], _ b: [UInt8]) -> Bool {
    guard a.count == b.count else { return false }
    var diff: UInt8 = 0
    for i in 0..<a.count { diff |= a[i] ^ b[i] }
    return diff == 0
}
