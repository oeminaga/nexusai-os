"""
MicroPython cellular modem driver (SIM / eSIM)

Usage:
    import cellular

    modem = cellular.CellularModem()
    modem.init()
    modem.set_apn('internet')
    modem.connect()

    print(modem.is_connected())
    print(modem.ip())
    print(modem.signal())
    print(modem.imei())
    print(modem.iccid())

    # eSIM profile management
    print(modem.esim_count())
    modem.esim_activate(0)

    # SMS
    modem.send_sms('+1234567890', 'Hello from NexusAI OS')

    modem.disconnect()
"""

import _cellular  # Native FFI module linked from Rust kernel

# ── Status constants ──────────────────────────────────────────────────────────

STAT_OFF = 0
STAT_POWERING_ON = 1
STAT_SIM_READY = 2
STAT_SEARCHING = 3
STAT_REGISTERED = 4
STAT_CONNECTED = 5
STAT_PDP_ACTIVE = 6
STAT_SIM_LOCKED = 7
STAT_SIM_NOT_INSERTED = 8
STAT_ERROR = 9

# ── SIM type constants ───────────────────────────────────────────────────────

SIM_PHYSICAL = 0
SIM_ESIM = 1
SIM_NONE = 2

# ── Network type constants ───────────────────────────────────────────────────

NET_LTE = 0
NET_CAT_M1 = 1
NET_NB_IOT = 2
NET_UMTS = 3
NET_EDGE = 4
NET_GPRS = 5
NET_UNKNOWN = 6

# ── Status labels ─────────────────────────────────────────────────────────────

_STATUS_NAMES = {
    STAT_OFF: 'off',
    STAT_POWERING_ON: 'powering-on',
    STAT_SIM_READY: 'sim-ready',
    STAT_SEARCHING: 'searching',
    STAT_REGISTERED: 'registered',
    STAT_CONNECTED: 'connected',
    STAT_PDP_ACTIVE: 'pdp-active',
    STAT_SIM_LOCKED: 'sim-locked',
    STAT_SIM_NOT_INSERTED: 'sim-not-inserted',
    STAT_ERROR: 'error',
}

_SIM_NAMES = {
    SIM_PHYSICAL: 'physical',
    SIM_ESIM: 'eSIM',
    SIM_NONE: 'none',
}


class CellularModem:
    """High-level cellular modem interface with SIM / eSIM support."""

    def __init__(self):
        self._initialized = False

    def init(self):
        """Initialize the modem hardware (power on, probe chipset, detect SIM)."""
        rc = _cellular.init()
        if rc == 0:
            self._initialized = True
        return rc == 0

    def connect(self):
        """Register on the network and activate a PDP context (data session)."""
        if not self._initialized:
            raise RuntimeError('modem not initialized — call init() first')
        return _cellular.connect() == 0

    def disconnect(self):
        """Deactivate the PDP context."""
        return _cellular.disconnect() == 0

    def is_connected(self):
        """Return True if the modem has an active data connection."""
        return _cellular.is_connected() == 1

    def status(self):
        """Return the current modem status as an integer (see STAT_* constants)."""
        return _cellular.status()

    def status_name(self):
        """Return the current modem status as a human-readable string."""
        return _STATUS_NAMES.get(self.status(), 'unknown')

    def sim_type(self):
        """Return the detected SIM type (see SIM_* constants)."""
        return _cellular.sim_type()

    def sim_type_name(self):
        """Return SIM type as a human-readable string."""
        return _SIM_NAMES.get(self.sim_type(), 'unknown')

    def signal(self):
        """Return signal strength in dBm."""
        return _cellular.signal()

    def ip(self):
        """Return the assigned IP address as a dotted-decimal string."""
        return _cellular.ip()

    def network_config(self):
        """Return (ip, gateway, dns) as dotted-decimal strings."""
        return _cellular.network_config()

    def imei(self):
        """Return the modem IMEI as a string."""
        return _cellular.imei()

    def iccid(self):
        """Return the SIM ICCID as a string."""
        return _cellular.iccid()

    def chipset(self):
        """Return the detected chipset name."""
        return _cellular.chipset()

    def set_apn(self, apn):
        """Set the APN for data connectivity."""
        return _cellular.set_apn(apn) == 0

    def enter_pin(self, pin):
        """Enter the SIM PIN code."""
        return _cellular.enter_pin(pin) == 0

    def send_sms(self, number, message):
        """Send an SMS message. Returns True on success."""
        return _cellular.send_sms(number, message) == 0

    # ── eSIM profile management ───────────────────────────────────────────

    def esim_count(self):
        """Return the number of downloaded eSIM profiles."""
        return _cellular.esim_count()

    def esim_activate(self, index):
        """Activate an eSIM profile by index. Returns True on success."""
        return _cellular.esim_activate(index) == 0

    def print_status(self):
        """Print modem status to console."""
        _cellular.print_status()

    def __repr__(self):
        st = self.status_name()
        sim = self.sim_type_name()
        chip = self.chipset()
        return 'CellularModem(chipset={}, status={}, sim={})'.format(chip, st, sim)


# ── Module-level convenience functions ────────────────────────────────────────

def get_chipset():
    """Return the modem chipset name without creating a CellularModem instance."""
    return _cellular.chipset()


def print_status():
    """Print raw modem status to UART."""
    _cellular.print_status()
