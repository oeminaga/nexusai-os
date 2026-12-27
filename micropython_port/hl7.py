import _hl7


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


def build_oru_r01(sending_app, sending_facility, receiving_app, recv_facility,
                  msg_control_id, patient_id, patient_last, patient_first, dob,
                  placer_id, obs_id, obs_name, observations):
    wire_obs = []
    for obs in observations:
        value_type, loinc_code, loinc_name, value, units = obs
        wire_obs.append((_b(value_type), _b(loinc_code), _b(loinc_name), _b(value), _b(units)))
    return _hl7.build_oru_r01(
        _b(sending_app),
        _b(sending_facility),
        _b(receiving_app),
        _b(recv_facility),
        _b(msg_control_id),
        _b(patient_id),
        _b(patient_last),
        _b(patient_first),
        _b(dob),
        _b(placer_id),
        _b(obs_id),
        _b(obs_name),
        wire_obs,
    )


# ── Reading messages with the listener's parser (2026-12-12) ────────────────

def _patient(recs):
    p = None
    for r in recs:
        if r["t"] == "patient":
            p = dict(r)
            del p["t"]
            p["other_ids"] = []
        elif r["t"] == "patient_other_id" and p is not None:
            o = dict(r)
            del o["t"]
            p["other_ids"].append(o)
    return p


def parse(message):
    """Read one HL7 v2 message (bytes, without MLLP framing) with the
    parser the MLLP listener uses (declared delimiters, same caps).

    Returns a dict with "type":
      "adt"     event, event_time, class, point_of_care, room, bed,
                facility, visit_number, patient
      "orders"  kind, patient (or None), orders: [dict]
      "results" patient (or None), reports: [dict with "obx": [dict]]
      "other"   a message type this device does not read
    Raises ValueError(reason) for a message the listener would answer
    AE or AR.
    """
    import medchan
    recs = medchan.records(medchan.proto(medchan.HL7_PARSE, message))
    head = dict(recs[0])
    kind = head.pop("t")
    head["type"] = kind
    if kind == "other":
        return head
    head["patient"] = _patient(recs)
    if kind == "orders":
        head["orders"] = [_strip(r) for r in recs if r["t"] == "order"]
    elif kind == "results":
        reports = []
        for r in recs:
            if r["t"] == "report":
                rep = _strip(r)
                rep["obx"] = []
                reports.append(rep)
            elif r["t"] == "obx" and reports:
                reports[-1]["obx"].append(_strip(r))
        head["reports"] = reports
    return head


def _strip(rec):
    d = dict(rec)
    del d["t"]
    return d


def _kept(view):
    import medchan
    return [_strip(r) for r in medchan.records(medchan.proto(medchan.HL7_KEPT, bytes([view])))]


def census():
    """The bed census the MLLP listener keeps from ADT messages (RAM only),
    oldest first: a list of dicts.  PATIENT DATA: needs
    ``medstream enable mllp`` by an administrator; PermissionError
    (OSError EPERM) otherwise and always for an agent-started script."""
    return _kept(0)


def orders():
    """The orders the MLLP listener keeps (ORM^O01, OML^O21); as census().
    ``exam`` is what a modality said last over DICOM (MPPS) about the exam:
    in-progress, completed, discontinued, conflicting (two clients
    disagree), or empty for no report."""
    return _kept(1)


def results():
    """The results the MLLP listener keeps (one dict per OBX of an
    ORU^R01); as census()."""
    return _kept(2)


def remote_patients(server, **query):
    """Ask a hospital's HL7 v2 server for patients (IHE PDQ query) over
    mutual TLS: ``remote_patients("mpi", family="SMITH", birth="19800101")``.

    Keywords: id, family, given, birth (YYYYMMDD), sex (M F O U); id, or
    family with birth, is needed.  Returns ``(patients, more)``: one dict as in
    parse()["patient"] or none, and False.  Several patients that fit are a
    ValueError without names; the Admin sets how many different patients the
    app may look up in one hour.
    For a signed app only, with the capability ``records-search`` and an
    Admin's approval for this server (``medical app allow <app> search
    server=<name>``); otherwise OSError (EPERM) with what is missing.  At most
    60 calls per hour, together with fhir.remote_*.  An administrator enters
    the server (``medical remote add hl7``) and switches remote reading on.
    Other failures: ValueError.  PATIENT DATA: never print, log or save it."""
    import medchan
    recs = medchan.records(medchan.proto_remote(medchan.REMOTE_HL7, server, [], query))
    more = False
    out = []
    for r in recs:
        if r["t"] == "found":
            more = bool(r["more"])
        elif r["t"] == "patient":
            p = _strip(r)
            p["other_ids"] = []
            out.append(p)
        elif r["t"] == "patient_other_id" and out:
            out[-1]["other_ids"].append(_strip(r))
    return out, more
