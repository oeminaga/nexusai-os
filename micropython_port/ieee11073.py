import _ieee11073

# Device specializations: the nomenclature profile codes
# (MDC_DEV_SPEC_PROFILE_*, = 4096 + the last two digits of the IEEE
# 11073-104xx document).  Until 2026-12-12 these were invented numbers.
# A 20601 association request does not carry the specialization, so
# build_aarq() accepts it for its callers and does not put it on the wire.
GENERIC = 4096
PEAK_FLOW = 4117          # 11073-10421
CARDIOVASCULAR = 4102     # 11073-10406 basic ECG
THERMOMETER = 4104        # 11073-10408
BLOOD_PRESSURE = 4103     # 11073-10407
GLUCOSE_METER = 4113      # 11073-10417
WEIGHT_SCALE = 4111       # 11073-10415
PULSE_OXIMETER = 4100     # 11073-10404
STEP_COUNTER = 4137       # 11073-10441

# Nomenclature codes (ISO/IEEE 11073-10101); corrected 2026-12-12.
MDC_PULS_OXIM_SAT_O2 = 19384
MDC_PULS_OXIM_PULS_RATE = 18458
MDC_PRESS_BLD_NONINV_SYS = 18949
MDC_PRESS_BLD_NONINV_DIA = 18950
MDC_PRESS_BLD_NONINV_MEAN = 18951
MDC_TEMP_BODY = 19292
MDC_MASS_BODY_ACTUAL = 57664
MDC_DIM_PERCENT = 544
MDC_DIM_BEAT_PER_MIN = 2720
MDC_DIM_MMHG = 3872
MDC_DIM_DEGC = 6048
MDC_DIM_KILO_G = 1731
MDC_DIM_MILLI_MOLE_PER_L = 4722
MDC_DIM_MILLI_G_PER_DL = 2130

# Event types.  build_prst_measurements() emits the NexusAI compact scan
# report, a PRIVATE event type; 0x0D1C is the configuration report.
MDC_NOTI_CONFIG = 0x0D1C
MDC_NOTI_SCAN_REPORT_FIXED = 0x0D1D
MDC_NOTI_SCAN_REPORT_VAR = 0x0D1E
NX_NOTI_SCAN_REPORT_COMPACT = 0xF001
# dev-config-id build_aarq() sends when config_id is 0.
NX_CONFIG_COMPACT = 0x4E58


def _b(value):
    return value if isinstance(value, bytes) else bytes(value)


def build_aarq(system_id, specialization=PULSE_OXIMETER, config_id=0):
    system_id = _b(system_id)
    if len(system_id) != 8:
        raise ValueError("system_id must be exactly 8 bytes")
    return _ieee11073.build_aarq(system_id, specialization, config_id)


def build_prst_measurements(measurements, invoke_id=1):
    return _ieee11073.build_prst_measurements(invoke_id, measurements)


def build_pulse_oximeter_prst(spo2_percent, pulse_rate_bpm=None, invoke_id=1):
    measurements = [(MDC_PULS_OXIM_SAT_O2, MDC_DIM_PERCENT, int(spo2_percent), 0)]
    if pulse_rate_bpm is not None:
        measurements.append((MDC_PULS_OXIM_PULS_RATE, MDC_DIM_BEAT_PER_MIN, int(pulse_rate_bpm), 0))
    return build_prst_measurements(measurements, invoke_id)


def build_rlrq(reason=0):
    return _ieee11073.build_rlrq(reason)


def open():
    """Read IEEE 11073 data APDUs on the listener (port 11073).

    The kernel owns the connection and the mutual-TLS check; the returned
    Channel only moves whole messages (recv, send, peers, status, close).
    An operator must first run ``medstream enable ieee11073``.
    """
    import medchan
    return medchan.open(medchan.IEEE11073)


# ── Reading reports and the kept measurements (2026-12-12) ──────────────────

def decode_report(apdu, config_id=0):
    """Decode one PRST APDU holding an event report with the manager's own
    decoder.  ``config_id`` is the agent's dev-config-id from its
    association request (needed for the fixed-format reports of the
    standard configurations; 0 = unknown).

    Returns {"form", "event_type", "invoke_id", "confirmed", "skipped",
    "observations": [dict]}; an observation has person, handle, code,
    code_name, unit, unit_name, value (text exactly as sent, decimal),
    mantissa and exponent (when the value is a number), agent_time (when
    the agent sent a valid one).  Raises ValueError(reason) for an APDU
    that is not a report this device decodes."""
    import medchan
    cfg = bytes([(config_id >> 8) & 0xFF, config_id & 0xFF])
    recs = medchan.records(medchan.proto(medchan.PHD_DECODE, cfg + bytes(apdu)))
    head = dict(recs[0])
    del head["t"]
    obs = []
    for r in recs[1:]:
        o = dict(r)
        del o["t"]
        obs.append(o)
    head["observations"] = obs
    return head


def measurements():
    """The measurements the 11073 manager keeps (RAM only, newest first per
    agent): a list of dicts as in decode_report() plus system_id
    (self-asserted), peer (verified client-certificate fingerprint), config
    and age_s.  PATIENT DATA: needs ``medstream enable ieee11073`` by an
    administrator; OSError (EPERM) otherwise and always for an
    agent-started script."""
    import medchan
    out = []
    for r in medchan.records(medchan.proto(medchan.PHD_KEPT)):
        o = dict(r)
        del o["t"]
        out.append(o)
    return out
