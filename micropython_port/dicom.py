import _dicom
import builtins as _builtins

TS_IMPLICIT_VR_LE = "1.2.840.10008.1.2"
TS_EXPLICIT_VR_LE = "1.2.840.10008.1.2.1"
SOP_VERIFICATION = "1.2.840.10008.1.1"


def _b(value):
    if isinstance(value, bytes):
        return value
    if isinstance(value, bytearray):
        return bytes(value)
    text = str(value)
    try:
        return text.encode("utf-8")
    except AttributeError:
        return bytes(text, "utf-8")


def build_associate_rq(calling_ae, called_ae,
                       sop_class_uid=SOP_VERIFICATION,
                       transfer_syntax_uid=TS_EXPLICIT_VR_LE,
                       max_pdu_length=16384):
    return _dicom.build_associate_rq(
        _b(calling_ae),
        _b(called_ae),
        _b(sop_class_uid),
        _b(transfer_syntax_uid),
        max_pdu_length,
    )


def build_cecho_rq(message_id=1):
    return _dicom.build_cecho_rq(message_id)


def build_verification_exchange(calling_ae, called_ae, message_id=1):
    return {
        "associate_rq": build_associate_rq(calling_ae, called_ae),
        "cecho_rq": build_cecho_rq(message_id),
    }


def open():
    """Read stored-object notices from the DICOM listener (port 11112); receive-only.

    The kernel owns the connection and the mutual-TLS check; the returned
    Channel only moves whole messages (recv, send, peers, status, close).
    An operator must first run ``medstream enable dicom``.
    """
    import medchan
    return medchan.open(medchan.DICOM)


# ── Stored objects (2026-12-12) ─────────────────────────────────────────────

STORE_DIR = "/rec/dicom"


def _open(path):
    # dicom.open() is the listener channel; this is the file builtin.
    return _builtins.open(path, "rb")


def info(data):
    """File meta and query attributes of a DICOM Part 10 file (bytes), read
    by the listener's own bounded reader: transfer_syntax,
    meta_sop_class_uid, meta_sop_instance_uid, dataset_offset and, for
    Implicit VR Little Endian (what the listener stores), patient_name,
    patient_id, study_date, study_time, accession_number, modality,
    study_instance_uid, series_instance_uid, sop_class_uid,
    sop_instance_uid, study_id, series_number, instance_number.
    Raises ValueError(reason) for a file it cannot read."""
    import medchan
    d = dict(medchan.records(medchan.proto(medchan.DICOM_INFO, data))[0])
    del d["t"]
    return d


def _kept():
    # [(path, attributes)] of the stored objects, read by the kernel.  The
    # objects are patient data other peers sent: the kernel refuses an
    # agent-origin script, a script without the MedStream capability and a
    # device where the operator has not run `medstream enable dicom`
    # (OSError), and writes one audit row with the count.
    import medchan
    out = []
    for rec in medchan.records(medchan.proto(medchan.DICOM_KEPT, b"")):
        d = dict(rec)
        del d["t"]
        out.append((d.pop("path"), d))
    return out


def stored():
    """Paths of the objects the listener stored (C-STORE), sorted.  Needs
    the same permission as hl7.census(): see find()."""
    return sorted(p for p, _ in _kept())


def _wild(pattern, text):
    # DICOM wildcard matching: * any run, ? one character, case-sensitive.
    if pattern == "":
        return True
    p = t = 0
    star = -1
    mark = 0
    while t < len(text):
        if p < len(pattern) and (pattern[p] == "?" or pattern[p] == text[t]):
            p += 1
            t += 1
        elif p < len(pattern) and pattern[p] == "*":
            star = p
            mark = t
            p += 1
        elif star >= 0:
            p = star + 1
            mark += 1
            t = mark
        else:
            return False
    while p < len(pattern) and pattern[p] == "*":
        p += 1
    return p == len(pattern)


def find(**keys):
    """Search the stored objects on the device: find(patient_id="A1"),
    find(patient_name="DOE^*", modality="OT").  Values match exactly or
    with * and ?.  Returns [(path, info dict)], sorted by path; an object
    the listener's reader cannot walk is never a match.  This reads local
    files, it is not a network C-FIND and does not implement date ranges
    or UID lists.

    The stored objects are patient data.  The script needs the MedStream
    capability, the operator must have run `medstream enable dicom`, and a
    script the agent started is always refused (OSError).  The same rule
    covers every file call of a script under /rec/dicom."""
    out = []
    for path, meta in sorted(_kept(), key=lambda e: e[0]):
        if "transfer_syntax" not in meta:
            continue
        if all(_wild(str(v), meta.get(k, "")) for k, v in keys.items()):
            out.append((path, meta))
    return out


def load_image(path):
    """Decode a stored object's picture: medimage.MedicalImage.from_dicom on
    the file's bytes.  None when it is not a picture this device decodes, or
    when a compressed one is cut short or damaged.  The image natives
    need a signed-in sandbox user with the PhiRead capability; a script
    started from the plain console gets None.  Opening a file under
    /rec/dicom needs the permission find() describes."""
    import medimage
    with _open(path) as f:
        return medimage.MedicalImage.from_dicom(f.read())
