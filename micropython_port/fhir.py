import _fhir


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
    import json
    import medchan
    return json.loads(str(medchan.proto(medchan.FHIR_PROFILE), "utf-8"))


def validate(resource):
    """Check a DeviceDefinition (dict, str or bytes; or a Parameters
    wrapper) against that profile with the checker behind
    POST /fhir/DeviceDefinition/$validate.  Returns the OperationOutcome
    (dict).  Nothing is stored."""
    import json
    import medchan
    if isinstance(resource, dict):
        resource = json.dumps(resource)
    return json.loads(str(medchan.proto(medchan.FHIR_VALIDATE, resource), "utf-8"))


def conforms(resource):
    """True when validate() reports no error."""
    for issue in validate(resource).get("issue", []):
        if issue.get("severity") in ("error", "fatal"):
            return False
    return True
