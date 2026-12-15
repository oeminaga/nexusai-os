#!/usr/bin/env python3
"""Use QEMU monitor watchpoint to find what zeroes IRQ_PERIOD_CYCLES (0x4405e700)."""
import socket, subprocess, time, sys, select

QEMU = "qemu/build/qemu-system-aarch64"
KERNEL = "target/aarch64-unknown-none/debug/nexusai"
MON_PORT = 55556
SERIAL_PORT = 55557
ADDR = 0x41e78208

def recv_until(s, marker, timeout=10):
    buf = b""
    end = time.time() + timeout
    while time.time() < end:
        ready = select.select([s], [], [], 0.5)
        if ready[0]:
            data = s.recv(4096)
            if not data:
                break
            buf += data
            if marker in buf:
                return buf
    return buf

def main():
    cmd = [
        QEMU, "-M", "virt", "-cpu", "cortex-a72", "-m", "2048",
        "-smp", "4",
        "-accel", "tcg,thread=multi",
        "-kernel", KERNEL,
        "-device", "virtio-gpu-pci",
        "-monitor", f"tcp:127.0.0.1:{MON_PORT},server,nowait",
        "-serial", f"tcp:127.0.0.1:{SERIAL_PORT},server,nowait",
        "-nographic", "-display", "none",
    ]
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(2)

    # Connect to monitor
    mon = socket.socket()
    mon.connect(("127.0.0.1", MON_PORT))
    mon.setblocking(False)
    time.sleep(0.5)
    banner = recv_until(mon, b"(qemu)", timeout=3)
    print("Monitor ready")

    # Connect to serial
    ser = socket.socket()
    ser.connect(("127.0.0.1", SERIAL_PORT))
    ser.setblocking(False)

    # Wait for TP= line (timer store confirmation)
    print("Waiting for boot TP= line...")
    boot = recv_until(ser, b"TP=", timeout=15)
    boot_str = boot.decode("utf-8", errors="replace")
    for line in boot_str.split("\n"):
        if "TP=" in line or "timer" in line.lower():
            print(f"  {line.strip()}")

    # Read current value
    mon.sendall(b"xp /1xw 0x41e78208\r\n")
    time.sleep(0.3)
    val = recv_until(mon, b"(qemu)", timeout=2)
    print(f"IRQ_PERIOD_CYCLES after TP=: {val.decode('utf-8', errors='replace').strip()}")

    # Set a GDB-style watchpoint via monitor
    # QEMU monitor supports: wp_add <addr> <size> <type>
    # type: 0=read, 1=write, 2=access
    mon.sendall(b"gdbserver tcp::1234\r\n")
    time.sleep(0.5)
    gs = recv_until(mon, b"(qemu)", timeout=2)
    print(f"GDB server: {gs.decode('utf-8', errors='replace').strip()}")

    # Instead, poll the value periodically via monitor
    print("\nPolling IRQ_PERIOD_CYCLES every 0.5s for 10s...")
    for i in range(20):
        time.sleep(0.5)
        mon.sendall(f"xp /1xw {ADDR:#x}\r\n".encode())
        time.sleep(0.2)
        val = recv_until(mon, b"(qemu)", timeout=1)
        val_str = val.decode("utf-8", errors="replace").strip()
        # Parse the value
        for line in val_str.split("\n"):
            if ":" in line:
                parts = line.split(":")
                if len(parts) >= 2:
                    hex_val = parts[1].strip().split()[0] if parts[1].strip() else "?"
                    print(f"  t={i*0.5:.1f}s: {hex_val}")
                    if hex_val.startswith("0x000") and i > 2:
                        print(f"  ** VALUE ZEROED at t={i*0.5:.1f}s!")
                        # Read more serial output for context
                        ser_extra = recv_until(ser, b"\n", timeout=1)
                        last_lines = ser_extra.decode("utf-8", errors="replace").strip()
                        if last_lines:
                            print(f"  Serial context: ...{last_lines[-200:]}")

    # Read final serial output
    time.sleep(0.5)
    extra = recv_until(ser, b"\n", timeout=2)
    extra_str = extra.decode("utf-8", errors="replace")
    # Find the last few lines
    lines = [l.strip() for l in extra_str.split("\n") if l.strip()]
    if lines:
        print(f"\nLast serial lines:")
        for l in lines[-10:]:
            print(f"  {l}")

    proc.terminate()
    proc.wait()
    print("\nDone")

if __name__ == "__main__":
    main()
