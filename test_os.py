import pexpect
import sys
import time

child = pexpect.spawn('python3 tools/ssh_client.py', encoding='utf-8')
child.logfile = sys.stdout

child.expect('nexusai>', timeout=10)

child.sendline('python')
child.expect('>>>', timeout=5)

child.sendline('import os')
child.expect('>>>', timeout=5)

# Test mkdir
child.sendline("os.mkdir('test_dir')")
child.expect('>>>', timeout=5)

# Test stat
child.sendline("os.stat('test_dir')")
child.expect('>>>', timeout=5)

# Test makedirs
child.sendline("os.makedirs('a/b/c')")
child.expect('>>>', timeout=5)

# Test listdir
child.sendline("os.listdir('.')")
child.expect('>>>', timeout=5)

# Test chdir
child.sendline("os.chdir('test_dir')")
child.expect('>>>', timeout=5)

child.sendline("os.getcwd()")
child.expect('>>>', timeout=5)

# Test urandom
child.sendline("os.urandom(4)")
child.expect('>>>', timeout=5)

child.sendline('\x04') # Ctrl-D to exit python
child.expect('nexusai>', timeout=5)
child.sendline('poweroff')
child.expect(pexpect.EOF, timeout=10)
