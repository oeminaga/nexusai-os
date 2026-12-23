# os -- lightweight NexusAI OS stub for MicroPython bare-metal
# This provides common os functions needed by libraries like botocore, langchain, etc.

environ = {}
name = 'posix'
sep = '/'
altsep = None
pathsep = ':'
linesep = '\n'
defpath = ':/bin:/usr/bin'
devnull = '/dev/null'

class _Path:
    def basename(self, p):
        i = p.rfind('/') + 1
        return p[i:]

    def dirname(self, p):
        i = p.rfind('/') + 1
        if i == 0:
            return ''
        head = p[:i]
        if head and head != '/' * len(head):
            head = head.rstrip('/')
        if not head:
            head = '/'
        return head

    def join(self, a, *p):
        path = a
        for b in p:
            if b.startswith('/'):
                path = b
            elif not path or path.endswith('/'):
                path += b
            else:
                path += '/' + b
        return path

    def split(self, p):
        return self.dirname(p), self.basename(p)

    def splitext(self, p):
        i = p.rfind('.')
        if i <= p.rfind('/'):
            return p, ''
        else:
            return p[:i], p[i:]

    def exists(self, p_val):
        try:
            _os.stat(self.abspath(p_val))
            return True
        except:
            return False

    def isfile(self, p_val):
        try:
            return _os.stat(self.abspath(p_val))[0] & 0x8000 != 0
        except:
            return False

    def isdir(self, p_val):
        try:
            return _os.stat(self.abspath(p_val))[0] & 0x4000 != 0
        except:
            return False

    def isabs(self, s):
        return s.startswith('/')

    def abspath(self, path):
        if not self.isabs(path):
            path = self.join(getcwd(), path)

        # Resolve . and ..
        parts = []
        for part in path.split('/'):
            if part in ('', '.'):
                continue
            if part == '..':
                if parts:
                    parts.pop()
            else:
                parts.append(part)

        return '/' + '/'.join(parts)

path = _Path()

def getenv(key, default=None):
    return environ.get(key, default)

def putenv(key, value):
    environ[key] = value

import _os

# POSIX parity: os.open is the same audited whole-file file object the port
# installs as builtin open and io.open (mpconfigport.h aliases all three).
open = _os.open

def stat(path_val):
    return _os.stat(path.abspath(path_val))

def listdir(path_val='.'):
    return _os.listdir(path.abspath(path_val))


_cwd = '/'
def getcwd():
    return _cwd

def chdir(path):
    global _cwd
    if not _Path().isdir(path):
        raise OSError(2) # ENOENT
    _cwd = _Path().abspath(path)


def mkdir(path_val, mode=0o777, *, dir_fd=None):
    return _os.mkdir(path.abspath(path_val))

def makedirs(name, mode=0o777, exist_ok=False):
    head, tail = path.split(name)
    if not tail:
        head, tail = path.split(head)
    if head and tail and not path.exists(head):
        try:
            makedirs(head, exist_ok=exist_ok)
        except Exception as e:
            pass
        if tail == '.':
            return
    try:
        _os.mkdir(path.abspath(name))
    except Exception as e:
        if not exist_ok:
            raise e

def urandom(n):
    # The kernel's generator; OSError when it has no healthy entropy source.
    import _crypto
    return _crypto.random_bytes(n)

def rename(src, dst):
    return _os.rename(path.abspath(src), path.abspath(dst))

def remove(p):
    return _os.remove(path.abspath(p))

def rmdir(p):
    return _os.rmdir(path.abspath(p))

def copy(src, dst):
    return _os.copy(path.abspath(src), path.abspath(dst))
