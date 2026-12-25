"""test-open-builtin: the whole-file open() builtin on device (2026-10-26).

nexusai_mp.c registers a whole-file file object over the _os FFI via
MICROPY_PORT_BUILTINS (also exported as _os.open / os.open). Stock I/O is
enabled for JSON/StringIO, but mp_builtin_open_obj aliases to this same gated
object. Before
this, every script using open() died on a NameError (2026-10-25/26 synthesis
incidents).  Exercises write/read/append, binary round-trip, the dunder
context-manager methods, os.open, and the error contract (read-missing ->
OSError, I/O after close -> ValueError).  Writes go to /var, which the
operator FS ACL marks rw.
"""
import re

from harness import QemuConsole, qemu_virt_argv


def run(kernel, log, cpu_args):
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, mem="2048M", extra=["-device", "virtio-gpu-pci"])
    with QemuConsole(argv, log) as con:
        con.boot(timeout=300)
        # Write + read back via the builtin and via the _os FFI.
        w_out = con.run("python -c f=open('/var/ob.txt','w'); f.write('hello'); f.close()", timeout=120)
        r_out = con.run("python -c print(open('/var/ob.txt').read())", timeout=120)
        x_out = con.run("python -c import _os; print(_os.read_text('/var/ob.txt'))", timeout=120)
        # Append = preload + replace.
        a_out = con.run(
            "python -c f=open('/var/ob.txt','a'); f.write('+tail'); f.close(); print(open('/var/ob.txt').read())",
            timeout=120,
        )
        # Binary round-trip.
        b_out = con.run(
            "python -c f=open('/var/ob.bin','wb'); f.write(bytes([0,1,2,255])); f.close(); print(list(open('/var/ob.bin','rb').read()))",
            timeout=120,
        )
        # Context-manager dunders (a `with` block does not fit a one-liner).
        c_out = con.run(
            "python -c f=open('/var/ob2.txt','w'); f.__enter__().write('ctx'); f.__exit__(None,None,None); print(open('/var/ob2.txt').read())",
            timeout=120,
        )
        # os.open alias from the os.py shim.
        o_out = con.run(
            "python -c import os; f=os.open('/var/ob3.txt','w'); f.write('osmod'); f.close(); print(os.open('/var/ob3.txt').read())",
            timeout=120,
        )
        # Error contract.
        e_out = con.run("python -c open('/var/definitely-missing.txt')", timeout=120)
        z_out = con.run("python -c f=open('/var/ob.txt'); f.close(); f.read()", timeout=120)
        # 2026-11-21 (QEMU storage run): files past 1 MiB wrote fine but
        # read() raised EIO (fixed 1 MiB load buffer), _os.read_text said
        # ENOENT, and a missing parent folder surfaced as EIO from close()
        # with nothing saved.  1.5 MB crosses the old cap.
        big_w = con.run(
            "python -c f=open('/var/ob-big.txt','w'); f.write('y'*1500000); f.close(); print('BIGW')",
            timeout=300,
        )
        big_r = con.run("python -c print('BIGR', len(open('/var/ob-big.txt').read()))", timeout=300)
        big_a = con.run(
            "python -c f=open('/var/ob-big.txt','a'); f.write('zz'); f.close(); d=open('/var/ob-big.txt').read(); print('BIGA', len(d), d[-3:])",
            timeout=300,
        )
        big_t = con.run(
            "python -c import _os; print('BIGT', len(_os.read_text('/var/ob-big.txt')))", timeout=300
        )
        cap_t = con.run(
            "python -c import _os; _os.read_text('/var/ob-big.txt', 1024)", timeout=120
        )
        np_out = con.run("python -c f=open('/var/no-such-dir/x.txt','w'); print('OPENED')", timeout=120)
        # 2026-11-22 (board, Text Log app "Save error: 5"): _os.write_text
        # mapped every failure to EIO, and it deleted the old file before
        # creating the new one, so an existing file could make the create
        # fail.  Each cause now has its own errno; an overwrite is one commit.
        wt_acl = con.run("python -c import _os; _os.write_text('/etc/wt.txt', 'x')", timeout=120)
        wt_dir = con.run("python -c import _os; _os.write_text('/var/no-such-dir/wt.txt', 'x')", timeout=120)
        con.run("mkdir /var/ob-dir", timeout=60)
        wt_isd = con.run("python -c import _os; _os.write_text('/var/ob-dir', 'x')", timeout=120)
        # 2026-12-25: a closed folder cannot be renamed out from under its
        # rule, nor can a folder above it; with the rule gone both can.
        for line in ("mkdir /var/ob-a", "mkdir /var/ob-a/ward", "write /var/ob-a/ward/ob-secret closedtext",
                     "fs acl set deny /var/ob-a/ward/"):
            con.run(line, timeout=60)
        for line in ("ls /var/ob-a/ward", "ls -l /var/ob-a/ward/", "stat /var/ob-a/ward/ob-secret"):
            out = con.run(line, timeout=60)
            assert "denied by ACL" in out, f"{line}: not refused: {out.strip()[-300:]}"
        for call in ("listdir('/var/ob-a/ward')", "stat('/var/ob-a/ward/ob-secret')"):
            out = con.run(f"python -c import _os; print('LIST', _os.{call})", timeout=120)
            assert "OSError" in out and not re.search(r"(?m)^LIST", out), f"{call}: {out.strip()[-300:]}"
        for line in ("rag build", "vision", "model inspect", "python run", "video mjpeg"):
            out = con.run(f"{line} /var/ob-a/ward/ob-secret", timeout=60)
            assert "denied by ACL" in out, f"{line}: not refused: {out.strip()[-300:]}"
        assert "ward" in con.run("ls /var/ob-a", timeout=60), "the folder above stays listed"
        # `rec` builds its own path in /rec: the same rules hold there.
        for line in ("rec create obrec", "fs acl set deny /rec/"):
            con.run(line, timeout=60)
        for line in ("rec list", "rec cat obrec", "rec rm obrec", "rec create obrec2"):
            out = con.run(line, timeout=60)
            assert "denied by" in out and "obrec:" not in out, f"{line}: not refused: {out.strip()[-300:]}"
        con.run("fs acl remove /rec/", timeout=60)
        assert "obrec" in con.run("rec list", timeout=60), "open again"
        con.run("rec rm obrec", timeout=60)
        mv_py = "python -c import _os; _os.rename('{}', '/var/ob-b'); print('MOVED')"
        for src in ("/var/ob-a/ward", "/var/ob-a"):
            for line in (f"mv {src} /var/ob-b", mv_py.format(src)):
                out = con.run(line, timeout=120)
                assert re.search(r"denied by write policy|mv: refused|OSError", out), (
                    f"{line}: not refused: {out.strip()[-300:]}")
                assert not re.search(r"(?m)^MOVED", out), out[-300:]
        for path in ("/var/ob-b/ob-secret", "/var/ob-b/ward/ob-secret", "/var/ob-a/ward/ob-secret"):
            out = con.run(f"cat {path}", timeout=60)
            assert "closedtext" not in out, f"{path} was read: {out.strip()[-300:]}"
        con.run("fs acl remove /var/ob-a/ward/", timeout=60)
        con.run("mv /var/ob-a /var/ob-b", timeout=60)
        assert "closedtext" in con.run("cat /var/ob-b/ward/ob-secret", timeout=60), "no move after the rule was removed"
        wt_ovr = con.run(
            "python -c import _os; [_os.write_text('/var/wt.txt', _os.read_text('/var/wt.txt') + str(i) if i else 'L') for i in range(4)]; print('WT', _os.read_text('/var/wt.txt'))",
            timeout=120,
        )

    assert not re.search(r"NameError", w_out), f"open() raised NameError (not wired?): {w_out.strip()[-300:]}"
    assert re.search(r"(?m)^hello\s*$", r_out), f"read-back mismatch: {r_out.strip()[-300:]}"
    assert re.search(r"(?m)^hello\s*$", x_out), f"_os.read_text disagrees: {x_out.strip()[-300:]}"
    assert re.search(r"hello\+tail", a_out), f"append mismatch: {a_out.strip()[-300:]}"
    assert re.search(r"\[0, 1, 2, 255\]", b_out), f"binary round-trip mismatch: {b_out.strip()[-300:]}"
    assert re.search(r"(?m)^ctx\s*$", c_out), f"context-manager dunders failed: {c_out.strip()[-300:]}"
    assert re.search(r"(?m)^osmod\s*$", o_out), f"os.open alias failed: {o_out.strip()[-300:]}"
    assert re.search(r"OSError", e_out), f"read-missing did not raise OSError: {e_out.strip()[-300:]}"
    assert re.search(r"ValueError", z_out), f"I/O after close did not raise ValueError: {z_out.strip()[-300:]}"
    assert "OSError" not in w_out, f"plain write/close raised: {w_out.strip()[-300:]}"
    assert re.search(r"BIGW", big_w), f"1.5 MB write failed: {big_w.strip()[-300:]}"
    assert re.search(r"BIGR 1500000", big_r), f"1.5 MB read-back failed: {big_r.strip()[-300:]}"
    assert re.search(r"BIGA 1500002 yzz", big_a), f"append to a 1.5 MB file failed: {big_a.strip()[-300:]}"
    assert re.search(r"BIGT 1500002", big_t), f"_os.read_text of a 1.5 MB file (after the append) failed: {big_t.strip()[-300:]}"
    assert re.search(r"OSError: 27", cap_t), f"read_text past max_bytes did not raise EFBIG: {cap_t.strip()[-300:]}"
    assert re.search(r"OSError: 2\b", np_out) and "OPENED" not in np_out, (
        f"open(w) under a missing folder did not raise ENOENT at open(): {np_out.strip()[-300:]}"
    )
    assert re.search(r"OSError: \(13, 'not allowed here'\)", wt_acl), (
        f"write_text outside the rw roots did not raise EACCES: {wt_acl.strip()[-300:]}"
    )
    assert re.search(r"OSError: \(2, 'folder missing'\)", wt_dir), (
        f"write_text under a missing folder did not raise ENOENT: {wt_dir.strip()[-300:]}"
    )
    assert re.search(r"OSError: \(21, 'is a folder'\)", wt_isd), (
        f"write_text onto a folder did not raise EISDIR: {wt_isd.strip()[-300:]}"
    )
    assert re.search(r"WT L123\b", wt_ovr) and "OSError" not in wt_ovr, (
        f"repeated overwrite of one file failed: {wt_ovr.strip()[-300:]}"
    )
