import re
with open("src/kernel/sshd.rs", "r") as f:
    text = f.read()

print("FOUND:", text.find("runner = unsafe { Runner::new_server"))
