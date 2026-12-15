#!/usr/bin/env python3
"""Test raw PL011 FR diagnostic output from the kernel."""
import socket, subprocess, time, sys, os

subprocess.run(['pkill', '-9', '-f', 'qemu-system-aarch64'],
               capture_output=True)
time.sleep(1)

qemu_cmd = [
    './qemu/build/qemu-system-aarch64',
    '-M', 'virt', '-cpu', 'cortex-a72', '-smp', '1',
    '-m', '2048', '-display', 'none',
    '-accel', 'tcg,thread=single',
    '-device', 'virtio-gpu-pci',
    '-chardev', 'socket,id=ser0,host=127.0.0.1,port=4444,server=on,wait=on',
    '-serial', 'chardev:ser0',
    '-monitor', 'tcp:127.0.0.1:5555,server=on,wait=off',
    '-kernel', 'target/aarch64-unknown-none/debug/nexusai'
]

proc = subprocess.Popen(qemu_cmd,
                        stdin=subprocess.DEVNULL,
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.PIPE)
time.sleep(3)

# Check QEMU alive
if proc.poll() is not None:
    stderr = proc.stderr.read().decode('utf-8', errors='replace')
    print(f"QEMU died immediately! exit={proc.returncode}")
    print(f"stderr: {stderr[:1000]}")
    sys.exit(1)

print(f"QEMU running, PID={proc.pid}")

# Connect
ser = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
ser.settimeout(5)
ser.connect(('127.0.0.1', 4444))
print("Serial connected")

# Read for 15 seconds
data = b''
deadline = time.time() + 15
while time.time() < deadline:
    try:
        chunk = ser.recv(4096)
        if chunk:
            data += chunk
    except socket.timeout:
        pass

text = data.decode('utf-8', errors='replace')
lines = text.split('\n')
fr_lines = [l for l in lines if 'FR=' in l]
print(f"Received {len(data)} bytes, {len(lines)} lines, {len(fr_lines)} FR lines")

if fr_lines:
    print("First 5 FR lines:")
    for l in fr_lines[:5]:
        print(f"  [{l.rstrip()}]")
    print("Last 5 FR lines:")
    for l in fr_lines[-5:]:
        print(f"  [{l.rstrip()}]")
    fr_vals = set()
    for l in fr_lines:
        parts = l.split()
        if parts:
            fr_vals.add(parts[0])
    print(f"Unique FR values: {fr_vals}")
else:
    print(f"RAW first 500 bytes: {repr(data[:500])}")

# Now send data
print("\n--- Sending 'X' ---")
ser.sendall(b'X')

# Read for 5 seconds
post = b''
deadline2 = time.time() + 5
found = False
while time.time() < deadline2:
    try:
        chunk = ser.recv(4096)
        if chunk:
            post += chunk
            if b'RX=' in post and not found:
                elapsed = 5 - (deadline2 - time.time())
                print(f"** RX detected at {elapsed:.1f}s! **")
                found = True
                break
    except socket.timeout:
        pass

ptext = post.decode('utf-8', errors='replace')
pfr = [l for l in ptext.split('\n') if 'FR=' in l or 'RX=' in l]
print(f"Post-send: {len(post)} bytes, {len(pfr)} FR/RX lines")
for l in pfr[:15]:
    print(f"  [{l.rstrip()}]")

# Check QEMU via monitor — is vCPU stuck?
try:
    mon = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    mon.settimeout(3)
    mon.connect(('127.0.0.1', 5555))
    time.sleep(0.5)
    try: mon.recv(4096)
    except: pass

    # Stop the VM, check PC multiple times
    pcs = []
    for i in range(3):
        mon.sendall(b'stop\n')
        time.sleep(0.3)
        try: mon.recv(4096)
        except: pass
        mon.sendall(b'info registers\n')
        time.sleep(0.5)
        resp = b''
        for _ in range(3):
            try: resp += mon.recv(8192)
            except: pass
            time.sleep(0.1)
        rtxt = resp.decode('utf-8', errors='replace')
        for line in rtxt.split('\n'):
            if 'PC=' in line:
                pcs.append(line.strip())
                break
        mon.sendall(b'cont\n')
        time.sleep(0.5)
        try: mon.recv(4096)
        except: pass

    print("\nPC samples (3 checks):")
    for pc in pcs:
        print(f"  {pc}")

    # Check FR and DR
    mon.sendall(b'xp /1wh 0x09000018\n')
    time.sleep(0.3)
    r1 = b''
    try: r1 = mon.recv(4096)
    except: pass
    print(f"FR: {r1.decode('utf-8',errors='replace').strip()}")

    # Read GIC distributor ISENABLER registers and pending
    print("\n--- GIC State ---")
    for name, addr in [
        ('GICD_ISENABLER0 (IRQ 0-31)', '0x08000100'),
        ('GICD_ISENABLER1 (IRQ 32-63)', '0x08000104'),
        ('GICD_ISPENDR0 (IRQ 0-31)', '0x08000200'),
        ('GICD_ISPENDR1 (IRQ 32-63)', '0x08000204'),
        ('GICD_ISACTIVER0 (IRQ 0-31)', '0x08000300'),
        ('GICD_ISACTIVER1 (IRQ 32-63)', '0x08000304'),
        ('PL011_IMSC (0x38)', '0x09000038'),
        ('PL011_RIS (0x3C)', '0x0900003C'),
        ('PL011_MIS (0x40)', '0x09000040'),
        ('IRQ_COUNTER', '0x43f32050'),
        ('UNKNOWN_IRQ_LAST', '0x407ab698'),
        ('IRQ_PERIOD_CYCLES', '0x4405e700'),
        ('LOOP_COUNT (low32)', '0x4405c6d8'),
    ]:
        mon.sendall(f'xp /1xw {addr}\n'.encode())
        time.sleep(0.3)
        r = b''
        try: r = mon.recv(4096)
        except: pass
        print(f"  {name}: {r.decode('utf-8',errors='replace').strip()}")

    # Try to read more serial after monitor ops
    print("\n--- Reading serial 5 more seconds ---")
    post2 = b''
    deadline3 = time.time() + 5
    while time.time() < deadline3:
        try:
            chunk = ser.recv(4096)
            if chunk: post2 += chunk
        except socket.timeout:
            pass
    print(f"Got {len(post2)} more bytes")
    if post2:
        p2t = post2.decode('utf-8', errors='replace')
        p2fr = [l for l in p2t.split('\n') if 'FR=' in l]
        print(f"FR lines: {len(p2fr)}")
        for l in p2fr[:5]:
            print(f"  [{l.rstrip()}]")

    mon.sendall(b'quit\n')
    mon.close()
except Exception as e:
    print(f"Monitor error: {e}")

alive = proc.poll() is None
print(f"\nQEMU alive at end: {alive}")
if not alive:
    stderr = proc.stderr.read().decode('utf-8', errors='replace')
    print(f"stderr: {stderr[:500]}")

# If alive, check via monitor
if alive:
    try:
        mon = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
        mon.settimeout(3)
        mon.connect(('127.0.0.1', 5555))
        time.sleep(0.5)
        try: mon.recv(4096)
        except: pass

        # Check FR
        mon.sendall(b'xp /1wh 0x09000018\n')
        time.sleep(0.5)
        resp = b''
        try: resp = mon.recv(4096)
        except: pass
        print(f"Monitor FR: {resp.decode('utf-8', errors='replace').strip()}")

        # Check if vCPU is running
        mon.sendall(b'info status\n')
        time.sleep(0.5)
        resp2 = b''
        try: resp2 = mon.recv(4096)
        except: pass
        print(f"VM status: {resp2.decode('utf-8', errors='replace').strip()}")

        # Check CPU registers
        mon.sendall(b'info registers\n')
        time.sleep(1)
        resp3 = b''
        for _ in range(5):
            try: resp3 += mon.recv(8192)
            except: pass
            time.sleep(0.2)
        reg_text = resp3.decode('utf-8', errors='replace')
        # Just show PC and a few key registers
        for line in reg_text.split('\n')[:5]:
            print(f"  {line.rstrip()}")

        mon.sendall(b'quit\n')
        mon.close()
    except Exception as e:
        print(f"Monitor error: {e}")

ser.close()
proc.terminate()
try: proc.wait(timeout=5)
except: proc.kill()
