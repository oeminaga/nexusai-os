"""test-sshd: sshd lifecycle AND the brute-force lockout end-to-end.

testing-ci-release-v04 (2026-09-29): the old recipe only grepped status
banners.  Here a real OpenSSH client presents an unauthorised key 4 times
over slirp (guest sees 10.0.2.2); every attempt must fail, the third
failure must lock the IP out (`sshd status` throttled-ips=1) and the
key-required default must keep password auth disabled even after
`sshd password` sets one.

i18n W8.28 (2026-10-27): before the lockout run (which throttles the only
slirp source IP), an AUTHORISED session on the baked-in ssh-admin key types
a UTF-8 `write`/`cat` round-trip through the SSH shell line editor — proof
that sshd.rs accepts >=0x80 bytes and backspaces whole codepoints.  The
admin key path arrives via NEXUSAI_TEST_SSH_ADMIN_KEY (same contract as
test-sshd-pqc). The authorised session also uploads and downloads a nonempty
binary file, pinning SFTP STAT, chunk READ and byte-exact round-trip behavior.

What a client types stays out of the event log (2026-12-24): a sign-in line and
a file name typed in the shell, a command given to `ssh` and the name of an
unknown subsystem leave the command word at most.  All of /var/log is fetched
and searched for them.
"""
import os
import re
import subprocess
import tempfile
import time

from harness import QemuConsole, free_tcp_port, qemu_virt_argv

UTF8_TEXT = "héllo 日本語"
UTF8_PATH = "/var/ssh_i18n.txt"

# Made-up words of a sign-in: in no file of /var/log.
SIGN_IN = ("zquser41", "Zqkey42x", "804231")
# Names of files: not in the event log (the history keeps such a line).
SHELL_FILE, EXEC_FILE, SUBSYSTEM = "zqname43", "zqname44", "zqname45"
# A first word that is no command (a name, a password at the wrong prompt),
# and a path that only a tab separates from its command.
SHELL_FIRST, EXEC_FIRST, TAB_FILE = "zqfirst46", "zqfirst47", "zqname48"


def ssh_attempt(port: int, key: str) -> int:
    argv = ["ssh", "-p", str(port), "-i", key,
            "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "PreferredAuthentications=publickey",
            "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
            "-o", "ConnectTimeout=60", "-o", "LogLevel=ERROR",
            "root@127.0.0.1", "true"]
    try:
        return subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, timeout=180).returncode
    except subprocess.TimeoutExpired:
        return 255


def ssh_utf8_session(port: int, key: str) -> tuple[int, str, str]:
    """Authorised interactive (-tt) session on the ssh-admin key: types a
    UTF-8 `write` + `cat` round-trip into the device shell.  Same shape as
    sshd_pqc.ssh_session (exec channels drop replies on big output; input
    typed before the shell attaches is discarded), minus the forced KEX —
    CI hosts run OpenSSH 9.6, so the client picks a classical KEX."""
    argv = ["ssh", "-tt", "-p", str(port), "-i", key,
            "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
            "-o", "PreferredAuthentications=publickey",
            "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
            "-o", "ConnectTimeout=60", "-o", "LogLevel=ERROR",
            "admin@127.0.0.1"]
    proc = subprocess.Popen(argv, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                            stderr=subprocess.PIPE, text=True)
    try:
        # KEX + pubkey auth + shell attach on a TCG guest take a few seconds;
        # a failed login exits long before this and the writes below just hit
        # a closed pipe.
        time.sleep(6)
        for line in (f'write {UTF8_PATH} "{UTF8_TEXT}"\n', f"cat {UTF8_PATH}\n",
                     f"cat /var/{SHELL_FILE}\n", f"user list --by {' '.join(SIGN_IN)}\n",
                     f"{SHELL_FIRST} potassium\n", "exit\n"):
            try:
                proc.stdin.write(line)
                proc.stdin.flush()
            except (BrokenPipeError, OSError):
                break
            time.sleep(2)
        out, err = proc.communicate(timeout=120)
    except subprocess.TimeoutExpired:
        proc.kill()
        out, err = proc.communicate()
        return 255, out, err
    return proc.returncode, out, err


def sftp_binary_roundtrip(port: int, key: str) -> None:
    """A nonempty upload must be visible to STAT and downloadable byte for byte."""
    payload = bytes(range(256)) * 256
    with tempfile.TemporaryDirectory(prefix="nexusai-sftp-roundtrip-") as tmp:
        source = os.path.join(tmp, "source.bin")
        downloaded = os.path.join(tmp, "downloaded.bin")
        with open(source, "wb") as fh:
            fh.write(payload)
        batch = (
            f"-mkdir /var\nput {source} /var/sshd-roundtrip.bin\n"
            f"get /var/sshd-roundtrip.bin {downloaded}\n"
        ).encode()
        result = subprocess.run(
            ["sftp", "-P", str(port), "-i", key,
             "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
             "-o", "PreferredAuthentications=publickey",
             "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
             "-o", "ConnectTimeout=60", "-o", "LogLevel=ERROR",
             "-b", "-", "admin@127.0.0.1"],
            input=batch, capture_output=True, timeout=180,
        )
        assert result.returncode == 0, (
            f"SFTP binary round-trip failed: rc={result.returncode}, "
            f"stdout={result.stdout[-500:]!r} stderr={result.stderr[-500:]!r}"
        )
        with open(downloaded, "rb") as fh:
            actual = fh.read()
        assert actual == payload, f"SFTP download changed {len(actual)} bytes; want {len(payload)}"


def typed_words_stay_out_of_the_logs(con, port: int, key: str) -> None:
    """After `ssh_utf8_session`: two more ways a client sends text, then every
    file of /var/log comes here over SFTP, byte for byte."""
    options = ["-i", key, "-o", "BatchMode=yes", "-o", "IdentitiesOnly=yes",
               "-o", "PreferredAuthentications=publickey",
               "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
               "-o", "ConnectTimeout=60", "-o", "LogLevel=ERROR"]
    for extra in ([f"cat /var/{EXEC_FILE}"], [f"{EXEC_FIRST} potassium"],
                  [f"cat\t/var/{TAB_FILE}"], ["-s", SUBSYSTEM]):
        flags = extra[:-1]
        subprocess.run(["ssh", *flags, "-p", str(port), *options, "admin@127.0.0.1", extra[-1]],
                       stdin=subprocess.DEVNULL, capture_output=True, timeout=180)
    con.run("log show event 1", timeout=120)  # writes the queues out
    con.run("log stats", timeout=60)
    with tempfile.TemporaryDirectory(prefix="nexusai-ssh-logs-") as tmp:
        subprocess.run(["sftp", "-P", str(port), *options, "-b", "-", "admin@127.0.0.1"],
                       input=f"-get -r /var/log {tmp}/log\n".encode(), capture_output=True, timeout=300)
        files = {}
        for folder, _, names in os.walk(tmp):
            for name in names:
                with open(os.path.join(folder, name), "rb") as fh:
                    files[name] = fh.read()
    events = b"".join(data for name, data in files.items() if name.startswith("audit.log"))
    for row in (b"action=shell-command target=user ", b"action=shell-command target=cat ",
                b"action=session-exec target=cat ", b"action=subsystem-request target=other ",
                b"action=shell-command target=chat ", b"action=session-exec target=chat "):
        assert row in events, f"no event with {row!r}: {sorted(files)} {events[-1500:]!r}"
    # The control: a line that is kept stands in the history that was fetched.
    history = files.get("console-command-history.log", b"")
    assert SHELL_FILE.encode() in history, f"the history was not fetched: {sorted(files)}"
    for name in ("console.log", "interaction.log"):
        assert name in files, f"{name} was not fetched: {sorted(files)}"
    for word in SIGN_IN:
        found = [name for name, data in files.items() if word.encode() in data]
        assert not found, f"{word} of the sign-in line stands in {found}"
    for word in (SHELL_FILE, EXEC_FILE, SUBSYSTEM, SHELL_FIRST, EXEC_FIRST, TAB_FILE):
        assert word.encode() not in events, f"{word} stands in the event log"


def wait_listening(con, timeout: float) -> None:
    # KEYS (2026-09-29): the listener opens only once DHCP is up AND the
    # ssh-admin role key (0xD606) is provisioned — the Make target bakes one
    # in via NEXUSAI_SSH_ADMIN_PUBKEY.  The attack key below is a different key.
    deadline = time.monotonic() + timeout
    while True:
        out = con.run("sshd status", expect=r"listening=(yes|no)", timeout=60)
        if re.search(r"listening=yes", out):
            return
        if time.monotonic() > deadline:
            raise AssertionError(f"sshd never reached listening=yes within {timeout}s: {out.strip()}")
        time.sleep(2)


def run(kernel, log, cpu_args):
    admin_key = os.environ.get("NEXUSAI_TEST_SSH_ADMIN_KEY")
    assert admin_key and os.path.exists(admin_key), \
        "NEXUSAI_TEST_SSH_ADMIN_KEY must point at the private half of the baked-in ssh-admin key"
    port = free_tcp_port()
    argv = qemu_virt_argv(kernel, cpu_args=cpu_args, extra=[
        "-device", "virtio-gpu-pci",
        "-device", "virtio-net-pci,netdev=net0",
        "-netdev", f"user,id=net0,hostfwd=tcp:127.0.0.1:{port}-:22",
    ])
    with tempfile.TemporaryDirectory() as tmp:
        key = os.path.join(tmp, "throwaway_ed25519")
        subprocess.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", key], check=True)
        with QemuConsole(argv, log) as con:
            con.boot(timeout=300)
            con.run("sshd status", expect=r"sshd: (running|stopped)", timeout=60)
            # sshd auto-starts at boot once virt-net is up, so `sshd start` may
            # answer "already running" (2026-09-30 run).
            con.run("sshd start", expect=r"sshd: (started|already running)", timeout=120)
            con.wait_transcript(r"dhcp lease acquired", timeout=180)
            wait_listening(con, timeout=120)
            con.run("sshd status", expect=r"key-required=yes", timeout=60)
            # W8.28: authorised UTF-8 round-trip BEFORE the lockout run — the
            # brute-force attempts below throttle 10.0.2.2, the only slirp
            # source IP, which would also block this login.
            utf8_rc, utf8_out, utf8_err = ssh_utf8_session(port, admin_key)
            typed_words_stay_out_of_the_logs(con, port, admin_key)
            sftp_binary_roundtrip(port, admin_key)
            sftp_binary_roundtrip(port, admin_key)
            sftp_binary_roundtrip(port, admin_key)
            rcs = [ssh_attempt(port, key) for _ in range(4)]
            con.run("sshd status", expect=r"throttled-ips=1", timeout=60)
            con.run("sshd throttle list",
                    expect=r"sshd throttle ip=10\.0\.2\.2 fail_count=\d+ blocked_remaining=\d+s", timeout=60)
            con.run("sshd password nexusai-bench-passphrase", expect=r"sshd: password updated", timeout=60)
            con.run("sshd status", expect=r"password=disabled", timeout=60)
            con.run("sshd throttle clear", expect=r"sshd throttle: cleared", timeout=60)
            con.run("sshd stop", expect=r"sshd: stopped", timeout=60)
    # The shell closes on `exit` without an exit-status message, so rc is 255
    # even on success (same as sshd_pqc).  The payload must appear at least
    # TWICE in stdout: once as the line editor's echo of the typed `write`
    # command (sshd.rs echoes accepted bytes) and once as the `cat` output —
    # echo alone would mask an FS/round-trip regression.
    occurrences = utf8_out.count(UTF8_TEXT)
    assert occurrences >= 2, (f"UTF-8 round-trip over SSH failed: payload seen {occurrences}x, "
                              f"want >=2 (echo + cat output); rc={utf8_rc}, "
                              f"stdout tail: {utf8_out[-300:]!r} stderr tail: {utf8_err[-200:]!r}")
    assert all(rc != 0 for rc in rcs), f"an unauthorised key authenticated: exit codes {rcs}"
    con.assert_transcript(r"sshd: (started|already running)", "sshd start")
    con.assert_transcript(r"port=22", "sshd port in status")
