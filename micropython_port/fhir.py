import _fhir
# Up here (2026-12-24): each `import json` looks for a file of that name first,
# six refused look-ups with two audit rows each in an app's sandbox.  In a loop
# of calls that overflowed the audit queue.
import json
import medchan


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


def build_observation(obs_id, patient_ref, code, display, value, unit,
                      code_system="http://loinc.org", unit_code=None, status="final"):
    if unit_code is None:
        unit_code = unit
    return _fhir.build_observation(
        _b(obs_id),
        _b(patient_ref),
        _b(code),
        _b(code_system),
        _b(display),
        _b(value),
        _b(unit),
        _b(unit_code),
        _b(status),
    )


def build_bundle(bundle_id, entries):
    entry_bytes = []
    for entry in entries:
        entry_bytes.append(_b(entry))
    return _fhir.build_bundle(_b(bundle_id), entry_bytes)


# ── The device's own profile and its checker (2026-12-12) ───────────────────

def profile():
    """The StructureDefinition (dict) of the profile the device's own
    DeviceDefinition follows: what GET /fhir/StructureDefinition/
    nexusai-device-definition serves."""
    return json.loads(str(medchan.proto(medchan.FHIR_PROFILE), "utf-8"))


def validate(resource):
    """Check a DeviceDefinition (dict, str or bytes; or a Parameters
    wrapper) against that profile with the checker behind
    POST /fhir/DeviceDefinition/$validate.  Returns the OperationOutcome
    (dict).  Nothing is stored."""
    if isinstance(resource, dict):
        resource = json.dumps(resource)
    return json.loads(str(medchan.proto(medchan.FHIR_VALIDATE, resource), "utf-8"))


def conforms(resource):
    """True when validate() reports no error."""
    for issue in validate(resource).get("issue", []):
        if issue.get("severity") in ("error", "fatal"):
            return False
    return True


# ── Records the device keeps (2026-12-23) ───────────────────────────────────
#
# An operator must first run ``medstream enable mllp`` and/or ``medstream
# enable ieee11073``.  An agent-started script is always refused.  The switch
# for remote FHIR reads is a different one and is not needed.

class Changes:
    """Which FHIR resources changed.  One reader at a time."""

    def __init__(self):
        self._ch = medchan.open(medchan.FHIR)

    def recv(self, timeout=None):
        """What one HL7 message or 11073 report changed, or None after
        ``timeout`` seconds: a list of dicts with "event" (created, updated
        or removed), "resourceType" and "id".  Read one with kept()."""
        m = self._ch.recv(timeout)
        return None if m is None else json.loads(str(m.data, "utf-8"))["changes"]

    def status(self):
        """dropped > 0: notices were lost; read the records again."""
        return self._ch.status()

    def close(self):
        self._ch.close()

    def __enter__(self):
        return self

    def __exit__(self, *exc):
        self.close()
        return False


def open():
    """Attach for change notices.  While a script holds mllp.open(), the
    device keeps no HL7 records, so there are no notices about them."""
    return Changes()


def kept(resource_type, resource_id=None, query=""):
    """One kept resource (dict; None when there is none), or without an id a
    searchset Bundle, e.g. kept("Observation", query="code=8867-4").
    Numbers are str, as in remote_read()."""
    path = "/fhir/" + resource_type
    if resource_id is not None:
        path += "/" + resource_id
    elif query:
        path += "?" + query
    raw = medchan.proto(medchan.FHIR_KEPT, path)
    if not raw:
        return None
    if raw[:1] != b"{":
        medchan.records(raw)
        raise ValueError("unreadable answer")
    return json.loads(str(raw, "utf-8"))


# ── A hospital's FHIR server (2026-12-23) ───────────────────────────────────
#
# Read-only, and for a signed app only (2026-12-24): the manifest has the
# capability `records-search`, and an Admin approved the app for this server,
# `medical app allow <app> search server=<name>`.  Everybody else, the prompt,
# an unsigned script and whatever the agent started, gets OSError (EPERM); its
# second argument says what is missing.  At most 60 calls per hour, every page
# is one.  An administrator enters the server (`medical remote add fhir`) and
# switches remote reading on.  These are raw records: nothing checks what the
# app makes of them; records.ask() gives checked answers.
#
# PATIENT DATA: never print, log or save it.  The kernel signs in, checks the server's certificate and
# refuses an answer about another patient.  Failures raise ValueError(reason).
#
# Every number in an answer is a str with the characters the server sent
# ("4.10"): a device float has about seven digits.  Use float() to compute.

def _remote(server, words, params):
    raw = medchan.proto_remote(medchan.REMOTE_FHIR, server, words, params)
    if not raw:
        return None
    if raw[:1] != b"{":
        medchan.records(raw)
        raise ValueError("unreadable answer")
    return json.loads(str(raw, "utf-8"))


def remote_read(server, resource_type, resource_id):
    """One Patient, Encounter, Observation or ServiceRequest (dict)."""
    return _remote(server, ["read", resource_type, resource_id], {})


def remote_search(server, resource_type, params):
    """One page of a search: the searchset Bundle (dict).

    params -- dict, e.g. {"patient": "p1", "code": "8867-4"}; a list value
              repeats a date parameter (["ge2026-01-01", "le2026-01-31"]).
              Everything but Patient needs "patient" or "_id", of a patient
              this run has found: Patient by "_id", "identifier", or "family"
              with a full "birthdate".  Several that fit are a ValueError.
    """
    return _remote(server, ["search", resource_type], params)


def remote_next(server):
    """The next page of the last search this app made there, or None.

    None too after a search that failed: ask again, do not go on.
    """
    return _remote(server, ["next"], {})
