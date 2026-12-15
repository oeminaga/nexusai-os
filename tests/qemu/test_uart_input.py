#!/usr/bin/env python3
"""Test UART console input: boot kernel, wait for prompt, send 'help', check for response."""
import socket, subprocess, time, sys, select

QEMU = "qemu/build/qemu-system-aarch64"
KERNEL = "target/aarch64-unknown-none/debug/nexusai"
SERIAL_PORT = 55557

def recv_all(s, timeout=1):
    buf = b""
    end = time.time() + timeout
    while time.time() < end:
        ready = select.select([s], [], [], 0.2)
        if ready[0]:
            data = s.recv(4096)
            if not data:
                break
            buf += data
    return buf

def main():
    cmd = [
        QEMU, "-M", "virt", "-cpu", "cortex-a72", "-m", "2048",
        "-smp", "4",
        "-accel", "tcg,thread=multi",
        "-kernel", KERNEL,
        "-device", "virtio-gpu-pci",
        "-serial", f"tcp:127.0.0.1:{SERIAL_PORT},server,nowait",
        "-nographic", "-display", "none",
    ]
    proc = subprocess.Popen(cmd, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    time.sleep(2)

    ser = socket.socket()
    ser.connect(("127.0.0.1", SERIAL_PORT))
    ser.setblocking(False)

    # Wait for boot (look for prompt or ">" or "nexusai")
    print("Waiting for boot...")
    boot = recv_all(ser, timeout=15)
    boot_str = boot.decode("utf-8", errors="replace")
    lines = boot_str.strip().split("\n")
    print(f"  Boot output: {len(lines)} lines")
    # Show last 5 lines
    for l in lines[-5:]:
        print(f"  {l.rstrip()}")

    # Send 'help\r\n'
    print("\n--- Sending 'help' ---")
    ser.sendall(b"help\r\n")
    time.sleep(3)

    # Read response
    resp = recv_all(ser, timeout=5)
    resp_str = resp.decode("utf-8", errors="replace")
    resp_lines = [l.rstrip() for l in resp_str.split("\n") if l.strip()]

    print(f"Response ({len(resp_lines)} lines):")
    for l in resp_lines[:30]:
        print(f"  {l}")

    if resp_lines:
        # Check if any line looks like a help response
        help_found = any("help" in l.lower() or "command" in l.lower() or "usage" in l.lower() or ">" in l for l in resp_lines)
        if help_found:
            print("\n*** SUCCESS: UART input is working! ***")
        else:
            print(f"\n*** Got {len(resp_lines)} lines but no obvious help output ***")
    else:
        print("\n*** FAILED: No response to 'help' command ***")

    # Try another command
    print("\n--- Sending 'status' ---")
    ser.sendall(b"status\r\n")
    time.sleep(3)
    resp2 = recv_all(ser, timeout=5)
    resp2_str = resp2.decode("utf-8", errors="replace")
    resp2_lines = [l.rstrip() for l in resp2_str.split("\n") if l.strip()]
    print(f"Response ({len(resp2_lines)} lines):")
    for l in resp2_lines[:20]:
        print(f"  {l}")

    proc.terminate()
    proc.wait()

if __name__ == "__main__":
    main()
