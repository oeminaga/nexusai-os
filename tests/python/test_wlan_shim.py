"""The `wlan` shim against a fake `_wlan` native (2026-12-20).

Host test of the Python side only: the kernel natives behind it
(`nexusai_wlan_*`) and the radio are not run here.
"""
import importlib
import os
import sys
import types

import pytest

PORT = os.path.join(os.path.dirname(__file__), "..", "..", "micropython_port")


def load(native):
    sys.modules["_wlan"] = native
    sys.path.insert(0, PORT)
    try:
        sys.modules.pop("wlan", None)
        return importlib.import_module("wlan")
    finally:
        sys.path.remove(PORT)


def fake(wait=(0, ""), info=(6, True, 44, -52, b"\x01" * 6, b"Lab", "wpa3-sae")):
    n = types.SimpleNamespace(calls=[])
    n.init = lambda: n.calls.append(("init",))
    n.set_mode = lambda m: n.calls.append(("set_mode", m))
    n.connect = lambda s, p: n.calls.append(("connect", s, p))
    n.wait = lambda ms, had: (n.calls.append(("wait", ms, had)), wait)[1]
    n.info = lambda: info
    n.status = lambda: {"mode": 1, "connected": True}
    return n


def test_creating_the_object_keeps_the_radio_in_station_mode():
    n = fake()
    load(n).WLAN()
    assert ("set_mode", 1) in n.calls
    assert ("set_mode", 0) not in n.calls


def test_connect_waits_and_returns_true_once_online():
    n = fake()
    w = load(n).WLAN()
    assert w.connect("Lab", "secret-for-test") is True
    assert ("connect", b"Lab", b"secret-for-test") in n.calls
    assert ("wait", 30000, True) in n.calls


def test_connect_raises_with_the_kernels_sentence():
    n = fake(wait=(2, "the access point did not accept the password."))
    m = load(n)
    with pytest.raises(m.JoinError) as e:
        m.WLAN().connect("Lab", "wrong-for-test")
    assert e.value.code == 2
    assert "did not accept the password" in str(e.value)


def test_connect_without_wait_only_starts_the_join():
    n = fake()
    assert load(n).WLAN().connect("Lab", None, wait=False) is True
    assert not [c for c in n.calls if c[0] == "wait"]


def test_info_status_and_config_read_the_station():
    m = load(fake())
    w = m.WLAN()
    i = w.info()
    assert i["phase"] == "joined" and i["online"] and i["channel"] == 44
    assert w.status() == m.STAT_GOT_IP
    assert w.config("ssid") == "Lab" and w.config("rssi") == -52


def test_a_radio_without_info_reads_as_none():
    m = load(fake(info=None))
    w = m.WLAN()
    assert w.info() is None and w.config("channel") is None
    assert w.status() == m.STAT_GOT_IP
