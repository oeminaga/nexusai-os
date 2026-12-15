import _mllp

ACK_ACCEPT = 0
ACK_ERROR = 1
ACK_REJECT = 2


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


def wrap(hl7_payload):
    return _mllp.wrap(_b(hl7_payload))


def build_ack(sending_app, sending_facility, receiving_app, recv_facility,
              msg_control_id, orig_control_id, ack_code=ACK_ACCEPT, text=""):
    return _mllp.build_ack(
        _b(sending_app),
        _b(sending_facility),
        _b(receiving_app),
        _b(recv_facility),
        _b(msg_control_id),
        _b(orig_control_id),
        ack_code,
        _b(text),
    )


def open():
    """Read HL7 messages on the MLLP listener (port 2575).

    The kernel owns the connection and the mutual-TLS check; the returned
    Channel only moves whole messages (recv, send, peers, status, close).
    An operator must first run ``medstream enable mllp``.
    """
    import medchan
    return medchan.open(medchan.MLLP)
