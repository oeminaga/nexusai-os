// IOUSBHost transport for the board's MTP interface (2026-11-17).
//
// Hardware glue only — every byte it moves is framed and checked by
// NexusMTP, which is unit-tested; this file is gated by board G3 step 10.
//
// Why `deviceSeize`: macOS's ptpcamerad (Image Capture) claims every
// still-image-class interface (6/1/1) on plug-in, so a plain open fails
// exclusive-access.  Seize asks the current owner to let go; we then hold
// the interface for the whole session so it cannot re-claim between ops.
//
// Endpoints are the board's fixed ones (src/drivers/usb_gadget_desc.rs):
// bulk OUT 0x01, bulk IN 0x81, interrupt IN 0x82.
import Foundation
import IOKit
import IOUSBHost
import NexusMTP

final class USBTransport: MTPTransport, @unchecked Sendable {
    private let interface: IOUSBHostInterface
    private let bulkOut: IOUSBHostPipe
    private let bulkIn: IOUSBHostPipe
    private let interruptIn: IOUSBHostPipe
    private let interfaceNumber: UInt16
    /// Blocking USB calls run here, never on Swift's cooperative pool.
    private let ioQueue = DispatchQueue(label: "org.nexusai.recordings.usb")
    private let eventQueue = DispatchQueue(label: "org.nexusai.recordings.usb-events")
    private let lock = NSLock()
    private var closed = false

    /// A data phase is one GetPartialObject chunk plus its 12-byte header.
    private static let readBufferLength = Int(defaultChunkSize) + 512
    private static let bulkTimeout: TimeInterval = 10

    private init(interface: IOUSBHostInterface, out: IOUSBHostPipe, in inPipe: IOUSBHostPipe,
                 interrupt: IOUSBHostPipe, number: UInt16) {
        self.interface = interface
        bulkOut = out
        bulkIn = inPipe
        interruptIn = interrupt
        interfaceNumber = number
    }

    static func open(service: io_service_t) throws(MTPError) -> USBTransport {
        do {
            let iface = try IOUSBHostInterface(__ioService: service, options: [.deviceSeize],
                                               queue: nil, interestHandler: nil)
            let number = UInt16(iface.interfaceDescriptor.pointee.bInterfaceNumber)
            return USBTransport(interface: iface,
                                out: try iface.copyPipe(withAddress: 0x01),
                                in: try iface.copyPipe(withAddress: 0x81),
                                interrupt: try iface.copyPipe(withAddress: 0x82),
                                number: number)
        } catch {
            throw .transport("Could not open the board: \(error.localizedDescription)")
        }
    }

    func close() {
        lock.lock()
        let wasClosed = closed
        closed = true
        lock.unlock()
        if wasClosed { return }
        try? bulkIn.__abort(with: .synchronous)
        try? interruptIn.__abort(with: .synchronous)
        interface.destroy()
    }

    private var isClosed: Bool {
        lock.lock()
        defer { lock.unlock() }
        return closed
    }

    // MARK: MTPTransport

    func send(_ data: Data) async throws(MTPError) {
        try await onQueue(ioQueue) { () throws(MTPError) in
            let buf = NSMutableData(data: data)
            try self.io(self.bulkOut, buf, timeout: Self.bulkTimeout)
        }
    }

    func receive() async throws(MTPError) -> Data {
        try await onQueue(ioQueue) { () throws(MTPError) -> Data in
            var out = Data()
            var expected = Int.max
            while out.count < expected {
                let buf = NSMutableData(length: Self.readBufferLength)!
                let n = try self.io(self.bulkIn, buf, timeout: Self.bulkTimeout)
                if n == 0 { continue } // a ZLP that terminates the previous transfer
                out.append(buf.bytes.assumingMemoryBound(to: UInt8.self), count: n)
                if expected == .max, out.count >= 4 {
                    expected = Int(out.withUnsafeBytes { $0.loadUnaligned(as: UInt32.self) }.littleEndian)
                    guard expected >= containerHeaderLength else { throw .transport("bad container length") }
                }
            }
            return out
        }
    }

    func nextEvent() async throws(MTPError) -> Container {
        try await onQueue(eventQueue) { () throws(MTPError) -> Container in
            let buf = NSMutableData(length: 64)!
            // Interrupt pipes must use timeout 0 (wait forever); close() aborts it.
            let n = try self.io(self.interruptIn, buf, timeout: 0)
            return try parseContainer(Data(bytes: buf.bytes, count: n))
        }
    }

    /// MTP class request 0x64 Cancel (Still Image Class §5.2.1).
    func cancel(transactionID: UInt32) {
        var payload = Data()
        payload.append(contentsOf: [0x01, 0x40]) // cancellation code 0x4001
        withUnsafeBytes(of: transactionID.littleEndian) { payload.append(contentsOf: $0) }
        classRequest(0x64, payload)
    }

    // MARK: helpers

    private func classRequest(_ request: UInt8, _ payload: Data) {
        var req = IOUSBDeviceRequest()
        req.bmRequestType = 0x21 // host-to-device, class, interface
        req.bRequest = request
        req.wValue = 0
        req.wIndex = interfaceNumber
        req.wLength = UInt16(payload.count)
        let buf = payload.isEmpty ? nil : NSMutableData(data: payload)
        _ = try? interface.__send(req, data: buf, bytesTransferred: nil, completionTimeout: 2)
    }

    @discardableResult
    private func io(_ pipe: IOUSBHostPipe, _ buf: NSMutableData, timeout: TimeInterval) throws(MTPError) -> Int {
        if isClosed { throw .sessionEnded }
        var n = 0
        let failure: NSError
        do {
            try pipe.__sendIORequest(with: buf, bytesTransferred: &n, completionTimeout: timeout)
            return n
        } catch {
            // Bridge outside the catch pattern: `catch let e as NSError` in a
            // typed-throws function crashes swift-frontend 6.4.2 (SILGen).
            failure = error as NSError
        }
        let e = failure
        if isClosed { throw MTPError.sessionEnded }
        switch Int32(truncatingIfNeeded: e.code) {
        case stallHost, stallLegacy:
            // Recover the link for the next operation, then fail this one.
            try? pipe.clearStall()
            classRequest(0x66, Data()) // Device Reset
            throw .transport("stall")
        case kIOReturnNoDevice, kIOReturnAborted, kIOReturnNotResponding, kIOReturnNotAttached, kIOReturnOffline:
            throw .sessionEnded
        default:
            throw .transport(e.localizedDescription)
        }
    }

    private func onQueue<T: Sendable>(_ q: DispatchQueue, _ body: @escaping @Sendable () throws(MTPError) -> T) async throws(MTPError) -> T {
        let r: Result<T, MTPError> = await withCheckedContinuation { cont in
            q.async {
                cont.resume(returning: Result<T, MTPError>(catching: body))
            }
        }
        return try r.get()
    }
}

/// kUSBHostReturnPipeStalled (IOUSBHostFamilyDefinitions.h, 0xe0005000) and
/// the older IOUSBFamily kIOUSBPipeStalled (0xe000404f).  Neither macro
/// imports into Swift (function-like macro), hence the literals.
private let stallHost = Int32(bitPattern: 0xE000_5000)
private let stallLegacy = Int32(bitPattern: 0xE000_404F)
