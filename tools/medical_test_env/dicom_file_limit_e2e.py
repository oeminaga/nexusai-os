#!/usr/bin/env python3
"""DICOM file limit in QEMU (`make test-dicom-file-limit`, 2026-12-22).

EFS2 holds 4096 files; the device makes about 480 at boot.  A remote sender may fill 3840 of them: the last 256
are for the logs and the audit chain.  The image is staged with filler files
(provision.py); this client stores small images until the device refuses and
compares the count with what the device itself reports (`rec df`).
"""

from __future__ import annotations

import argparse
import os
import pathlib
import re
import sys
import time

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import clients  # noqa: E402
from medstream_e2e import Guest  # noqa: E402

FILE_CAP = 4096
LIMIT = FILE_CAP - FILE_CAP // 16
OK, DUPLICATE, NO_ROOM = clients.DICOM_STATUS_SUCCESS, 0x0111, 0xA700


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--fifo-in", required=True)
    ap.add_argument("--serial-log", required=True)
    ap.add_argument("--dicom-port", type=int, required=True)
    ap.add_argument("--state-dir", type=pathlib.Path, required=True)
    ap.add_argument("--server-cert", type=pathlib.Path, required=True)
    args = ap.parse_args()
    clients.SERVER_CERT = args.server_cert
    guest = Guest(args.fifo_in, args.serial_log)
    suite = clients.Suite("DICOM file limit")
    study = f"1.2.826.0.1.3680043.9.7433.7.{int.from_bytes(os.urandom(4), 'big')}"

    def image(number: int, instance: int = 1, side: int = 2) -> tuple[str, bytes]:
        uid = f"{study}.{number}"
        return uid, clients.build_sc_object(
            uid, study, f"{study}.0", "LIMIT^SYNTHETIC", "LIMIT-1", "19990102", instance, side=side
        )

    def files() -> int:
        mark = guest.mark()
        guest.send("rec df")
        end = time.time() + 20
        while time.time() < end:
            found = re.search(r"files (\d+)/(\d+) ", guest.since(mark))
            if found:
                if int(found.group(2)) != FILE_CAP:
                    raise clients.CheckFailed(f"file cap is {found.group(2)}, not {FILE_CAP}")
                return int(found.group(1))
            time.sleep(0.2)
        raise TimeoutError("no answer to `rec df`")

    def store(objects) -> list[int | None]:
        """Statuses, ending with the first refusal for lack of room."""
        out: list[int | None] = []
        ctx = clients.make_ctx(args.state_dir / "client.crt", args.state_dir / "client.key")
        with clients.connect("127.0.0.1", args.dicom_port, ctx) as tls:
            tls.sendall(clients.build_associate_rq_store_find())
            pdu_type, _ = clients.read_pdu(tls)
            if pdu_type != clients.PDU_A_ASSOCIATE_AC:
                raise clients.CheckFailed(f"association: PDU type 0x{pdu_type:02x}")
            reader = clients.DimseReader(tls)
            for number, (uid, data) in enumerate(objects, 1):
                _, status = clients.dicom_cstore(tls, reader, number, uid, data, fragment=65_530)
                out.append(status)
                if status == NO_ROOM:
                    break
        return out

    print(f"== DICOM file limit: {LIMIT} of {FILE_CAP} files (port {args.dicom_port}) ==")
    try:
        store([image(1)])  # makes /rec/dicom, which counts as well
        before = files()
        suite.check("the volume starts below the limit", 0 < LIMIT - before <= 400, f"{before} files")
        got = store(image(n) for n in range(2, 503))
        suite.check(
            f"stored up to the limit, then 0xA700 ({len(got) - 1} stored)",
            got[-1] == NO_ROOM and all(s == OK for s in got[:-1]),
            f"last statuses {got[-3:]}",
        )
        # The device makes a file of its own now and then (one in the first
        # run); the count below is the exact check.
        own = LIMIT - before - (len(got) - 1)
        suite.check(
            "the places below the limit were given out, none above it",
            0 <= own <= 5,
            f"{before} files before, {len(got) - 1} stored",
        )
        full = files()
        suite.check(f"the device reports {LIMIT} files", full == LIMIT, f"{full} files")
        suite.check("the next image is refused as well", store([image(900)]) == [NO_ROOM])
        suite.check("a 5 MiB image is refused", store([image(901, side=2240)]) == [NO_ROOM])
        suite.check("the refused images left no file", files() == full, f"{files()} files")
        suite.check("a stored image sent again -> success", store([image(2)]) == [OK])
        suite.check("other bytes under its UID -> 0x0111", store([image(2, instance=7)]) == [DUPLICATE])

        guest.send("write /var/after_limit.txt still-writable")
        time.sleep(2)
        out = guest.run("cat /var/after_limit.txt", "\n", 10)
        time.sleep(1)
        now = files()
        suite.check("the device itself can still make a file", now == full + 1, f"{now} files; {out[-120:]!r}")

        for number in range(2):
            guest.send(f"rm /var/fill/{number:04d}")
            time.sleep(1)
        suite.check("two files removed: one below the limit", files() == LIMIT - 1, f"{files()} files")
        got = store([image(902), image(903)])
        suite.check("one more image is stored, the one after it is refused", got == [OK, NO_ROOM], f"{got}")
    except Exception as exc:  # noqa: BLE001 - any failure is a failed check
        suite.check("scenario completed", False, f"{type(exc).__name__}: {exc}")
    print(f"DICOM file limit: {'FAIL' if suite.failures else 'PASS'}")
    return 1 if suite.failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
