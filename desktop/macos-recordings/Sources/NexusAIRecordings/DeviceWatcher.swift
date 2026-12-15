// Hot-plug for the board's MTP interface (2026-11-17).  Matches only the
// NexusAI ID (pid.codes test 1209:0001) and still-image class 6/1/1, so a
// phone or camera plugged into the same Mac is never touched.
import Foundation
import IOKit
import IOUSBHost

@MainActor
final class DeviceWatcher: ObservableObject {
    @Published private(set) var transport: USBTransport?
    @Published private(set) var lastError: String?

    private var port: IONotificationPortRef?
    private var arrivedIterator: io_iterator_t = 0
    private var removedIterator: io_iterator_t = 0
    private var service: io_service_t = 0

    static let vendorID = 0x1209
    static let productID = 0x0001

    func start() {
        guard port == nil else { return }
        port = IONotificationPortCreate(kIOMainPortDefault)
        guard let port else { return }
        CFRunLoopAddSource(CFRunLoopGetMain(), IONotificationPortGetRunLoopSource(port).takeUnretainedValue(), .defaultMode)
        let me = Unmanaged.passUnretained(self).toOpaque()

        IOServiceAddMatchingNotification(port, kIOFirstMatchNotification, Self.matching(), { ctx, it in
            MainActor.assumeIsolated { Unmanaged<DeviceWatcher>.fromOpaque(ctx!).takeUnretainedValue().arrived(it) }
        }, me, &arrivedIterator)
        IOServiceAddMatchingNotification(port, kIOTerminatedNotification, Self.matching(), { ctx, it in
            MainActor.assumeIsolated { Unmanaged<DeviceWatcher>.fromOpaque(ctx!).takeUnretainedValue().removed(it) }
        }, me, &removedIterator)
        arrived(arrivedIterator) // drain: also arms the notification
        removed(removedIterator)
    }

    private static func matching() -> CFMutableDictionary {
        IOUSBHostInterface.__createMatchingDictionary(
            withVendorID: NSNumber(value: vendorID), productID: NSNumber(value: productID),
            bcdDevice: nil, interfaceNumber: nil, configurationValue: nil,
            interfaceClass: 6, interfaceSubclass: 1, interfaceProtocol: 1,
            speed: nil, productIDArray: nil).takeRetainedValue()
    }

    private func arrived(_ it: io_iterator_t) {
        while case let s = IOIteratorNext(it), s != 0 {
            guard transport == nil else { IOObjectRelease(s); continue }
            do {
                transport = try USBTransport.open(service: s)
                service = s
                lastError = nil
            } catch {
                lastError = "\(error)"
                IOObjectRelease(s)
            }
        }
    }

    private func removed(_ it: io_iterator_t) {
        while case let s = IOIteratorNext(it), s != 0 {
            if service != 0, IOObjectIsEqualTo(s, service) != 0 {
                transport?.close()
                transport = nil
                IOObjectRelease(service)
                service = 0
            }
            IOObjectRelease(s)
        }
    }
}
