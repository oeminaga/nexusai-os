import pexpect
import sys

print("Connecting to NexusAI OS...")
child = pexpect.spawn("ssh root@127.0.0.1 -p 2222 -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null")
child.logfile = sys.stdout.buffer

try:
    child.expect("password:")
    child.sendline("nexusai")
    child.expect("nexusai>")
    print("\n[+] SUCCESS! Logged in!")
    child.sendline("version")
    child.expect("nexusai>")
    child.sendline("sftp")
    child.expect("sftp>")
    print("\n[+] SUCCESS! We got sftp subsystem!")
    child.sendline("exit")
    child.expect(pexpect.EOF)
    print("\n[+] ALl tests passed cleanly via Standard OpenSSH Client")
except Exception as e:
    print(f"\n[!] Failed: {e}")
