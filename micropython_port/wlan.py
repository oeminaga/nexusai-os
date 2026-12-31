# wlan.py — WiFi network interface for NexusAI OS (Orange Pi 5 / RK3588)
#
# Provides network.WLAN-compatible API for WiFi connectivity.
#
# Usage:
#   import wlan
#   wifi = wlan.WLAN()
#   for ssid, bssid, channel, rssi, sec in wifi.scan():
#       print(ssid, channel, rssi)
#   wifi.connect('MySSID', 'password')     # waits; raises wlan.JoinError
#   print(wifi.ipconfig())
#
# On the Orange Pi 5 Plus this is the RTL8852BE station the console's
# `wifi` verbs drive (2026-12-20, board-unverified).  A script acting for
# the agent may read (scan, status, info) and, since 2026-12-30, leave a
# network and join one (with a password only while no remote model is in
# use); it never saves or forgets one.
# An app may join, leave, save and forget a network (2026-12-30); a signed
# app needs the right `wifi` in its manifest.

import _wlan  # Native module (kernel/python.rs nexusai_wlan_*)


class JoinError(OSError):
    """connect() did not get the device online.  str(e) says why and what
    to try; e.code is 1 (joined, no address), 2 (failed) or 3 (timed out)."""

    def __init__(self, code, message):
        super().__init__(message)
        self.code = code


# The kernel's native modes: 0 off, 1 station, 2 access point.
_NATIVE_MODE = {0: 1, 1: 2}

# Station phases of info()['phase'] (kernel wifi_ux::Phase::code).
PHASES = ('idle', 'scanning', 'waiting to retry', 'checking the password',
          'joining', 'exchanging keys', 'joined')

# ── WiFi modes ────────────────────────────────────────────────────────────────

IF_STA = 0  # Station mode (client)
IF_AP = 1   # Access Point mode (hotspot)

# ── WiFi security types ──────────────────────────────────────────────────────

SEC_OPEN = 0
SEC_WEP = 1
SEC_WPA = 2
SEC_WPA2 = 3
SEC_WPA3 = 4
SEC_WPA_WPA2 = 5          # on the 5 Plus: WPA2/WPA3 (transition)
SEC_WPA2_WPA3 = 5
SEC_ENTERPRISE = 6        # 802.1X: join from the console (wifi enterprise)
SEC_UNSUPPORTED = 7

# ── WiFi status codes ────────────────────────────────────────────────────────

STAT_IDLE = 0
STAT_SCANNING = 1
STAT_CONNECTING = 2
STAT_GOT_IP = 3
STAT_DISCONNECTED = 4
STAT_AUTH_FAIL = 5
STAT_NO_AP_FOUND = 6
STAT_ERROR = 7

# ── WLAN class ───────────────────────────────────────────────────────────────

class WLAN:
    """WiFi interface for Orange Pi 5 (RK3588 platform)."""

    def __init__(self, mode=IF_STA):
        """
        Create WiFi interface.

        Args:
            mode: IF_STA (station/client) or IF_AP (access point)
        """
        self._mode = mode
        _wlan.init()
        # IF_STA is 0, which the kernel reads as "off": until 2026-12-20
        # creating the object switched the radio off.
        _wlan.set_mode(_NATIVE_MODE.get(mode, 1))

    def active(self, is_active=None):
        """
        Activate or deactivate WiFi interface.

        Args:
            is_active: True to activate, False to deactivate, None to query

        Returns:
            Current active state if is_active is None
        """
        if is_active is None:
            return _wlan.status()['mode'] != 0  # 0 = Off

        if is_active:
            _wlan.set_mode(_NATIVE_MODE.get(self._mode, 1))
        else:
            _wlan.set_mode(0)  # Off (on the 5 Plus: leaves the network)

    def scan(self):
        """
        Scan for available access points.

        Returns:
            List of tuples: (ssid, bssid, channel, rssi, security)

        Example:
            results = wifi.scan()
            for ap in results:
                ssid, bssid, channel, rssi, sec = ap
                print(f"{ssid} on channel {channel}, signal {rssi} dBm")
        """
        return _wlan.scan()

    def connect(self, ssid, password=None, wait=True, timeout=30, save=False):
        """
        Join a network.

        Args:
            ssid: network name (str or bytes)
            password: str or bytes; None for an open network
            wait: True (default) = return once the device is online, or
                  raise JoinError saying why not.  False = only start the
                  join; follow it with wait() or isconnected().
            timeout: seconds to wait (60 at most)
            save: True = the device joins this network again after every
                  restart (the password is kept in a file only the kernel
                  reads); forget() removes it.  Default False.

        Returns:
            True once online (wait=True) or once started (wait=False)

        Raises:
            OSError: the join could not be started (no radio, a name or
                     password of the wrong length, or not allowed)
            JoinError: wait=True and the device did not get online
        """
        if isinstance(ssid, str):
            ssid = ssid.encode('utf-8')

        if password is None:
            password = b''
        elif isinstance(password, str):
            password = password.encode('utf-8')

        if save:
            # Kept once wait() saw it joined (wait=False: call wait()).
            _wlan.connect_save(ssid, password)
        else:
            _wlan.connect(ssid, password)
        self._had_password = len(password) > 0
        if wait:
            self.wait(timeout)
        return True

    def wait(self, timeout=30):
        """
        Wait for the join connect(..., wait=False) started.  The kernel
        runs the network while it waits - a loop of time.sleep() does not
        get an address.

        Returns:
            True once online; also on a radio without this wait (older
            boards), where isconnected() is the check.

        Raises:
            JoinError
        """
        code, message = _wlan.wait(int(timeout * 1000),
                                   getattr(self, '_had_password', True))
        if code > 0:
            raise JoinError(code, message)
        return True

    def info(self):
        """
        The station now (Orange Pi 5 Plus), or None on other radios.

        Returns:
            dict: phase (text, see PHASES), online (joined and has an
            address), and while joined: ssid, bssid, channel, rssi,
            security
        """
        t = _wlan.info()
        if t is None:
            return None
        phase, online, channel, rssi, bssid, ssid, security = t
        d = {'phase': PHASES[phase] if phase < len(PHASES) else 'unknown',
             'online': online}
        if channel:
            d['ssid'] = ssid.decode('utf-8', 'replace')
            d['bssid'] = bssid
            d['channel'] = channel
            d['rssi'] = rssi
            d['security'] = security
        return d

    def disconnect(self):
        """Disconnect from current access point."""
        _wlan.disconnect()

    def forget(self):
        """Remove the saved network (the present connection stays).
        True when one was saved.  OSError when not allowed."""
        return _wlan.forget()

    def isconnected(self):
        """
        Check if connected to an access point.

        Returns:
            True if connected and has IP address
        """
        return _wlan.is_connected()

    def status(self):
        """
        Get current WiFi status.

        Returns:
            Status code (STAT_IDLE, STAT_SCANNING, STAT_CONNECTING or
            STAT_GOT_IP; why a join failed is in JoinError)
        """
        t = _wlan.info()
        if t is not None:
            phase, online = t[0], t[1]
            if online:
                return STAT_GOT_IP
            if phase == 0:
                return STAT_IDLE
            if phase == 1:
                return STAT_SCANNING
            return STAT_CONNECTING
        return STAT_GOT_IP if _wlan.status()['connected'] else STAT_IDLE

    def ipconfig(self, key='all'):
        """
        Get IP configuration.

        Args:
            key: 'all' returns (ip, gateway, netmask, dns)
                 'ip' returns IP address string
                 'gateway' returns gateway address
                 'netmask' returns subnet mask
                 'dns' returns primary DNS server

        Returns:
            Depends on key parameter
        """
        ip, gw, mask, dns = _wlan.network_config()

        def format_ip(octets):
            return f"{octets[0]}.{octets[1]}.{octets[2]}.{octets[3]}"

        if key == 'all':
            return (format_ip(ip), format_ip(gw), format_ip(mask), format_ip(dns))
        elif key == 'ip':
            return format_ip(ip)
        elif key == 'gateway':
            return format_ip(gw)
        elif key == 'netmask':
            return format_ip(mask)
        elif key == 'dns':
            return format_ip(dns)
        else:
            raise ValueError(f"Unknown ipconfig key: {key}")

    def mac(self):
        """
        Get WiFi MAC address.

        Returns:
            MAC address as bytes (6 bytes)
        """
        return _wlan.mac_address()

    def config(self, param=None):
        """
        Get WiFi configuration parameter.

        Args:
            param: 'ssid' - current SSID
                   'mac' - MAC address
                   'channel' - current channel
                   'rssi' - signal strength

        Returns:
            Parameter value
        """
        if param == 'mac':
            return self.mac()
        elif param in ('ssid', 'channel', 'rssi'):
            # None while not joined, and on radios without info().
            i = self.info()
            return i.get(param) if i else None
        else:
            raise ValueError(f"Unknown config param: {param}")

    def __repr__(self):
        mode_str = "STA" if self._mode == IF_STA else "AP"
        status = self.status()
        status_names = ["idle", "scanning", "connecting", "connected",
                        "disconnected", "auth-fail", "no-ap", "error"]
        status_str = status_names[status] if status < len(status_names) else "unknown"
        return f"<WLAN mode={mode_str} status={status_str}>"

# ── Convenience functions ─────────────────────────────────────────────────────

def get_chipset():
    """
    Get detected WiFi chipset name.

    Returns:
        String: 'rtl8852bs', 'ap6256', 'aic8800', or 'stub'
    """
    return _wlan.chipset()

def print_status():
    """Print WiFi status to console (uses kernel UART logging)."""
    _wlan.print_status()
