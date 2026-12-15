# wlan.py — WiFi network interface for NexusAI OS (Orange Pi 5 / RK3588)
#
# Provides network.WLAN-compatible API for WiFi connectivity.
#
# Usage:
#   import wlan
#   wifi = wlan.WLAN()
#   wifi.scan()
#   wifi.connect('MySSID', 'password')
#   print(wifi.ipconfig())

import _wlan  # Native module (FFI to Rust drivers/wifi_rk3588.rs)

# ── WiFi modes ────────────────────────────────────────────────────────────────

IF_STA = 0  # Station mode (client)
IF_AP = 1   # Access Point mode (hotspot)

# ── WiFi security types ──────────────────────────────────────────────────────

SEC_OPEN = 0
SEC_WEP = 1
SEC_WPA = 2
SEC_WPA2 = 3
SEC_WPA3 = 4
SEC_WPA_WPA2 = 5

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
        _wlan.set_mode(mode)

    def active(self, is_active=None):
        """
        Activate or deactivate WiFi interface.

        Args:
            is_active: True to activate, False to deactivate, None to query

        Returns:
            Current active state if is_active is None
        """
        if is_active is None:
            return _wlan.mode() != 0  # 0 = Off

        if is_active:
            _wlan.set_mode(self._mode)
        else:
            _wlan.set_mode(0)  # Off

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

    def connect(self, ssid, password=None):
        """
        Connect to an access point.

        Args:
            ssid: SSID string or bytes
            password: Password string or bytes (None for open networks)

        Returns:
            True if connection initiated successfully
        """
        if isinstance(ssid, str):
            ssid = ssid.encode('utf-8')

        if password is None:
            password = b''
        elif isinstance(password, str):
            password = password.encode('utf-8')

        return _wlan.connect(ssid, password)

    def disconnect(self):
        """Disconnect from current access point."""
        _wlan.disconnect()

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
            Status code (STAT_IDLE, STAT_CONNECTING, STAT_GOT_IP, etc.)
        """
        return _wlan.status()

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
        if param == 'ssid':
            ssid = _wlan.connected_ssid()
            return ssid.decode('utf-8') if ssid else None
        elif param == 'mac':
            return self.mac()
        elif param == 'channel':
            # TODO: Add channel getter in native module
            return None
        elif param == 'rssi':
            # TODO: Add RSSI getter in native module
            return None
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
