#!/usr/bin/env python3
"""Generate the per-board hardware tables (src/boards/<board>.rs) from the
board's mainline Linux device tree blob.

Why (2026-12-16): drivers hard-coded the Orange Pi 5B's pins, buses and
addresses and grew per-board `#[cfg(feature = "board-...")]` exceptions
afterwards; every Orange Pi 5 Plus bug found that day came from that
(the 5B I2C6-M3 mux stealing the 5 Plus USB-C VBUS enable and HDMI0 tx_on
pads, the codec on the wrong bus/address, the HDMI RX pinmux at a wrong
address).  The board facts now come from ONE place: the board's DTB, read
here on the host.  No runtime DT parsing happens on the device.

  gen_board_desc.py            regenerate every src/boards/<board>.rs
  gen_board_desc.py --check    exit 1 when a generated table differs from
                               what its DTB (+ supplements) produce now
  gen_board_desc.py --dump X   print the description of one DTB as JSON

Inputs (all under assets/boards/, see SOURCES.md there):
  *.dtb             compiled mainline DTBs (includes resolved), FDT v17
  supplements.json  facts a NEWER mainline DT has but the pinned DTB lacks,
                    each with its upstream source; refused once the DTB
                    carries the property itself (stale supplement)

The reader is pure Python (no third-party deps): FDT v17 structure walk,
phandle resolution, pinctrl `rockchip,pins` = <bank pin func &pcfg> quads,
`*-gpios` = <&gpioN pin flags>, regulator-fixed with `gpio(s)` +
`enable-active-high`, i2c controllers (bus number from /aliases) and their
children's `reg`, and `status`.

Traceability: IEC 62304 5.5.2 / 8.1.2 (configuration items), SOC 2 CC8.1.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import pathlib
import re
import struct
import sys

REPO = pathlib.Path(__file__).resolve().parents[1]
ASSETS = REPO / "assets" / "boards"
OUT_DIR = REPO / "src" / "boards"
SUPPLEMENTS = ASSETS / "supplements.json"

# (DTB file, Rust module, cargo feature or None, short name).  The plain
# Orange Pi 5 has no board feature yet; its table is generated (same SoC
# dtsi family as the 5B) and host-tested only.
BOARDS = [
    ("rk3588s-orangepi-5b.dtb", "orangepi_5b", "board-orangepi-5b", "orangepi-5b"),
    ("rk3588s-orangepi-5.dtb", "orangepi_5", None, "orangepi-5"),
    ("rk3588-orangepi-5-plus.dtb", "orangepi_5_plus", "board-orangepi-5-plus", "orangepi-5-plus"),
    ("rk3588-orangepi-5-ultra.dtb", "orangepi_5_ultra", "board-orangepi-5-ultra", "orangepi-5-ultra"),
]

# ── FDT v17 reader ───────────────────────────────────────────────────────────

FDT_MAGIC = 0xD00DFEED
FDT_BEGIN_NODE, FDT_END_NODE, FDT_PROP, FDT_NOP, FDT_END = 1, 2, 3, 4, 9


class DtError(Exception):
    pass


class Node:
    __slots__ = ("name", "props", "children", "parent")

    def __init__(self, name: str, parent: "Node | None"):
        self.name = name
        self.props: dict[str, bytes] = {}
        self.children: list[Node] = []
        self.parent = parent

    @property
    def path(self) -> str:
        parts = []
        n = self
        while n.parent is not None:
            parts.append(n.name)
            n = n.parent
        return "/" + "/".join(reversed(parts))

    def walk(self):
        yield self
        for c in self.children:
            yield from c.walk()

    def child(self, name: str) -> "Node | None":
        for c in self.children:
            if c.name == name:
                return c
        return None

    def u32s(self, prop: str) -> list[int]:
        v = self.props.get(prop)
        if v is None:
            return []
        if len(v) % 4:
            raise DtError(f"{self.path}: {prop} is not a cell list")
        return list(struct.unpack(f">{len(v) // 4}I", v))

    def strings(self, prop: str) -> list[str]:
        v = self.props.get(prop)
        if v is None:
            return []
        return v.decode("ascii").rstrip("\0").split("\0")

    def string(self, prop: str) -> str | None:
        s = self.strings(prop)
        return s[0] if s else None

    def compatible(self) -> list[str]:
        return self.strings("compatible")

    def okay(self) -> bool:
        st = self.string("status")
        return st is None or st in ("okay", "ok")

    def reg_addr(self, index: int = 0) -> int | None:
        """Address of `reg` entry `index` (parent #address-cells / #size-cells)."""
        cells = self.u32s("reg")
        if not cells:
            return None
        ac = self.parent.u32s("#address-cells") if self.parent else []
        sc = self.parent.u32s("#size-cells") if self.parent else []
        ac = ac[0] if ac else 2
        sc = sc[0] if sc else 1
        step = ac + sc
        off = index * step
        if off + ac > len(cells):
            return None
        addr = 0
        for c in cells[off:off + ac]:
            addr = (addr << 32) | c
        return addr


class Fdt:
    def __init__(self, data: bytes):
        if len(data) < 40:
            raise DtError("truncated FDT header")
        (magic, total, off_struct, off_strings, _off_rsv, version, last_comp,
         _cpu, sz_strings, sz_struct) = struct.unpack(">10I", data[:40])
        if magic != FDT_MAGIC:
            raise DtError("not a flattened device tree (bad magic)")
        if version < 17 or last_comp > 17:
            raise DtError(f"unsupported FDT version {version} (last compatible {last_comp})")
        if total > len(data):
            raise DtError("FDT totalsize exceeds the file")
        strings = data[off_strings:off_strings + sz_strings]
        end = off_struct + sz_struct

        def string_at(off: int) -> str:
            e = strings.index(b"\0", off)
            return strings[off:e].decode("ascii")

        pos = off_struct
        stack: list[Node] = []
        self.root: Node | None = None
        while pos < end:
            (tok,) = struct.unpack(">I", data[pos:pos + 4])
            pos += 4
            if tok == FDT_BEGIN_NODE:
                e = data.index(b"\0", pos)
                n = Node(data[pos:e].decode("ascii"), stack[-1] if stack else None)
                pos = (e + 4) & ~3
                if stack:
                    stack[-1].children.append(n)
                elif self.root is None:
                    self.root = n
                else:
                    raise DtError("two root nodes")
                stack.append(n)
            elif tok == FDT_END_NODE:
                if not stack:
                    raise DtError("unbalanced FDT_END_NODE")
                stack.pop()
            elif tok == FDT_PROP:
                ln, nameoff = struct.unpack(">II", data[pos:pos + 8])
                pos += 8
                if not stack:
                    raise DtError("property outside a node")
                stack[-1].props[string_at(nameoff)] = data[pos:pos + ln]
                pos = (pos + ln + 3) & ~3
            elif tok == FDT_NOP:
                pass
            elif tok == FDT_END:
                break
            else:
                raise DtError(f"bad FDT token {tok:#x} at {pos - 4:#x}")
        if self.root is None or stack:
            raise DtError("FDT structure block is not a single balanced tree")
        self.by_phandle: dict[int, Node] = {}
        self.by_path: dict[str, Node] = {}
        for n in self.root.walk():
            self.by_path[n.path] = n
            for p in ("phandle", "linux,phandle"):
                if p in n.props:
                    self.by_phandle[n.u32s(p)[0]] = n
        aliases = self.by_path.get("/aliases")
        self.aliases: dict[str, str] = {}
        if aliases is not None:
            for k in aliases.props:
                self.aliases[k] = aliases.string(k) or ""

    def phandle(self, ph: int, where: str) -> Node:
        n = self.by_phandle.get(ph)
        if n is None:
            raise DtError(f"{where}: dangling phandle {ph:#x}")
        return n

    def alias_index(self, node: Node, prefix: str) -> int | None:
        """Index N of the alias `<prefix>N` that names `node`."""
        for k, v in self.aliases.items():
            m = re.fullmatch(re.escape(prefix) + r"(\d+)", k)
            if m and v == node.path:
                return int(m.group(1))
        return None


# ── RK3588 SoC facts used to name what the DT points at ─────────────────────
# Only SoC-level addresses (rk3588-base.dtsi / rk3588-extra.dtsi), never a
# board pin: they turn a node's `reg` into an instance number.

HDMI_TX_BY_REG = {0xFDE80000: 0, 0xFDEA0000: 1}
PCIE_BY_APB = {
    0xFE150000: "Pcie3x4",
    0xFE160000: "Pcie3x2",
    0xFE170000: "Pcie2x1l0",
    0xFE180000: "Pcie2x1l1",
    0xFE190000: "Pcie2x1l2",
}
PCIE_PHY_BY_REG = {
    0xFEE00000: "PciePhy::Combo(0)",
    0xFEE10000: "PciePhy::Combo(1)",
    0xFEE20000: "PciePhy::Combo(2)",
    0xFEE80000: "PciePhy::Pcie30",
}
GMAC_BY_REG = {0xFE1B0000: 0, 0xFE1C0000: 1}
USB2PHY_BY_GRF = {0xFD5D0000: 0, 0xFD5D4000: 1, 0xFD5D8000: 2, 0xFD5DC000: 3}
I2S_COMPAT = "rockchip,rk3588-i2s-tdm"
GPIO_BANK_BY_REG = {0xFD8A0000: 0, 0xFEC20000: 1, 0xFEC30000: 2, 0xFEC40000: 3, 0xFEC50000: 4}
CODECS = {"everest,es8388": "CodecKind::Es8388", "everest,es8316": "CodecKind::Es8316"}

# dt-bindings/interrupt-controller/irq.h
IRQ_TYPE_EDGE_RISING, IRQ_TYPE_EDGE_FALLING = 1, 2
IRQ_TYPE_LEVEL_HIGH, IRQ_TYPE_LEVEL_LOW = 4, 8


def pin_name(bank: int, pin: int) -> str:
    return f"GPIO{bank}_{'ABCD'[pin // 8]}{pin % 8}"


# ── description extraction ──────────────────────────────────────────────────


class Desc:
    """Board description as plain Python data (rendered to Rust below)."""

    def __init__(self, fdt: Fdt, supplements: list[dict], dtb_name: str):
        self.fdt = fdt
        self.dtb_name = dtb_name
        self.used_supplements: list[dict] = []
        self._apply_supplements(supplements)

    # -- supplements ---------------------------------------------------------

    def _apply_supplements(self, sups: list[dict]) -> None:
        for s in sups:
            node = self.fdt.by_path.get(s["node"])
            if node is None:
                raise DtError(f"{self.dtb_name}: supplement names a missing node {s['node']}")
            prop = s["property"]
            cells = self._parse_gpio_text(s["value"], s["node"])
            raw = struct.pack(">3I", *cells)
            if prop in node.props:
                if node.props[prop] == raw:
                    raise DtError(
                        f"{self.dtb_name}: supplement {s['node']} {prop} is now in the DTB itself; "
                        "remove it from assets/boards/supplements.json"
                    )
                raise DtError(
                    f"{self.dtb_name}: supplement {s['node']} {prop} = {s['value']} contradicts the DTB"
                )
            node.props[prop] = raw
            self.used_supplements.append(s)

    def _parse_gpio_text(self, text: str, where: str) -> list[int]:
        """`gpio4 RK_PB6 GPIO_ACTIVE_LOW` (upstream DTS spelling) -> cells."""
        m = re.fullmatch(r"(gpio[0-4])\s+RK_P([A-D])([0-7])\s+GPIO_ACTIVE_(LOW|HIGH)", text.strip())
        if not m:
            raise DtError(f"{where}: supplement value {text!r} is not '<gpioN> RK_P<X><n> GPIO_ACTIVE_<LOW|HIGH>'")
        ctl_path = self.fdt.aliases.get(m.group(1))
        ctl = self.fdt.by_path.get(ctl_path or "")
        if ctl is None or "phandle" not in ctl.props:
            raise DtError(f"{where}: supplement controller {m.group(1)} has no phandle in this DTB")
        pin = "ABCD".index(m.group(2)) * 8 + int(m.group(3))
        return [ctl.u32s("phandle")[0], pin, 1 if m.group(4) == "LOW" else 0]

    def supplement_note(self, node: Node, prop: str) -> str | None:
        for s in self.used_supplements:
            if s["node"] == node.path and s["property"] == prop:
                return s["source"]
        return None

    # -- primitives ----------------------------------------------------------

    def gpio_bank(self, ctl: Node) -> int:
        idx = self.fdt.alias_index(ctl, "gpio")
        if idx is None:
            idx = GPIO_BANK_BY_REG.get(ctl.reg_addr() or -1)
        if idx is None or "gpio-controller" not in ctl.props:
            raise DtError(f"{ctl.path} is not an RK3588 GPIO bank")
        return idx

    def gpios(self, node: Node, prop: str) -> list[dict]:
        cells = node.u32s(prop)
        if len(cells) % 3:
            raise DtError(f"{node.path}: {prop} is not <&gpioN pin flags> triples")
        out = []
        for i in range(0, len(cells), 3):
            ctl = self.fdt.phandle(cells[i], f"{node.path}:{prop}")
            pin = cells[i + 1]
            if pin > 31:
                raise DtError(f"{node.path}: {prop} pin {pin} out of range")
            out.append({"bank": self.gpio_bank(ctl), "pin": pin, "active_low": bool(cells[i + 2] & 1)})
        return out

    def gpio(self, node: Node, prop: str) -> dict | None:
        g = self.gpios(node, prop)
        if len(g) > 1:
            raise DtError(f"{node.path}: {prop} lists {len(g)} GPIOs, one expected")
        if g:
            g[0]["note"] = self.supplement_note(node, prop)
            return g[0]
        return None

    def pads(self, node: Node) -> list[dict]:
        names = node.strings("pinctrl-names")
        idx = names.index("default") if "default" in names else (0 if "pinctrl-0" in node.props else None)
        if idx is None:
            return []
        out = []
        for ph in node.u32s(f"pinctrl-{idx}"):
            grp = self.fdt.phandle(ph, f"{node.path}:pinctrl-{idx}")
            cells = grp.u32s("rockchip,pins")
            if len(cells) % 4:
                raise DtError(f"{grp.path}: rockchip,pins is not <bank pin func &pcfg> quads")
            for i in range(0, len(cells), 4):
                bank, pin, func = cells[i], cells[i + 1], cells[i + 2]
                if bank > 4 or pin > 31 or func > 15:
                    raise DtError(f"{grp.path}: pad {bank}/{pin}/{func} out of range")
                out.append({"bank": bank, "pin": pin, "func": func, "group": grp.name})
        return out

    def regulator(self, node: Node, prop: str) -> dict | None:
        """GPIO-switched regulator-fixed behind `<prop>` (None = no switch)."""
        cells = node.u32s(prop)
        if not cells:
            return None
        reg = self.fdt.phandle(cells[0], f"{node.path}:{prop}")
        if "regulator-fixed" not in reg.compatible():
            return None
        gprop = "gpios" if "gpios" in reg.props else ("gpio" if "gpio" in reg.props else None)
        if gprop is None:
            return None
        g = self.gpio(reg, gprop)
        # Linux gpiolib-of `of_gpio_flags_quirks`: for regulator-fixed "the
        # presence or absence of 'enable-active-high' solely controls the
        # polarity of the GPIO line. Any phandle flags must be ignored."
        g["active_low"] = "enable-active-high" not in reg.props
        su = reg.u32s("startup-delay-us")
        return {
            "name": reg.string("regulator-name") or reg.name,
            "gpio": g,
            "startup_us": su[0] if su else 0,
        }

    def interrupt_gpio(self, node: Node) -> dict | None:
        """`interrupts` on a GPIO interrupt-parent -> the line as a GPIO."""
        if "interrupts" not in node.props:
            return None
        n = node
        while n is not None and "interrupt-parent" not in n.props:
            n = n.parent
        if n is None:
            return None
        ctl = self.fdt.phandle(n.u32s("interrupt-parent")[0], f"{node.path}:interrupt-parent")
        if "gpio-controller" not in ctl.props:
            return None
        cells = node.u32s("interrupts")
        if len(cells) != 2:
            raise DtError(f"{node.path}: interrupts on a GPIO bank must be <pin type>")
        pin, typ = cells
        return {
            "bank": self.gpio_bank(ctl),
            "pin": pin,
            "active_low": typ in (IRQ_TYPE_LEVEL_LOW, IRQ_TYPE_EDGE_FALLING),
            "note": None,
        }

    def i2c_dev(self, node: Node) -> dict:
        bus_node = node.parent
        bus = self.fdt.alias_index(bus_node, "i2c")
        if bus is None:
            raise DtError(f"{bus_node.path}: i2c controller without an i2cN alias")
        if not bus_node.okay():
            raise DtError(f"{node.path}: device on a disabled i2c controller")
        addr = node.u32s("reg")
        if len(addr) != 1 or addr[0] > 0x7F:
            raise DtError(f"{node.path}: not a 7-bit i2c address")
        return {"bus": bus, "bus_pads": self.pads(bus_node), "addr": addr[0], "int": self.interrupt_gpio(node)}

    def nodes(self, compat: str):
        for n in self.fdt.root.walk():
            if compat in n.compatible() and n.okay():
                yield n

    def one(self, compat: str) -> Node | None:
        found = list(self.nodes(compat))
        if len(found) > 1:
            raise DtError(f"{len(found)} enabled '{compat}' nodes, one expected")
        return found[0] if found else None

    # -- blocks --------------------------------------------------------------

    def hdmi_tx(self) -> list[dict]:
        out = []
        vop = self.one("rockchip,rk3588-vop")
        for n in self.nodes("rockchip,rk3588-dw-hdmi-qp"):
            hid = HDMI_TX_BY_REG.get(n.reg_addr() or -1)
            if hid is None:
                raise DtError(f"{n.path}: unknown HDMI TX instance")
            vps = set()
            ports = n.child("ports")
            port0 = ports.child("port@0") if ports else None
            for ep in (port0.children if port0 else []):
                rem = ep.u32s("remote-endpoint")
                if not rem:
                    continue
                far = self.fdt.phandle(rem[0], f"{ep.path}:remote-endpoint")
                vp_port = far.parent
                if vop is not None and vp_port.parent is not None and vp_port.parent.parent is vop:
                    vps.add(vp_port.u32s("reg")[0])
            if len(vps) > 1:
                raise DtError(f"{n.path}: driven by several video ports {sorted(vps)}")
            out.append({
                "id": hid,
                "pads": self.pads(n),
                "frl": self.gpio(n, "frl-enable-gpios"),
                "vp": next(iter(vps)) if vps else None,
            })
        return sorted(out, key=lambda h: h["id"])

    def hdmi_rx(self) -> dict | None:
        n = self.one("rockchip,rk3588-hdmirx-ctrler")
        if n is None:
            return None
        return {"pads": self.pads(n), "det": self.gpio(n, "hpd-gpios")}

    def pcie(self) -> list[dict]:
        out = []
        for n in self.nodes("rockchip,rk3588-pcie"):
            names = n.strings("reg-names")
            if "apb" not in names:
                raise DtError(f"{n.path}: no apb reg")
            ctl = PCIE_BY_APB.get(n.reg_addr(names.index("apb")) or -1)
            if ctl is None:
                raise DtError(f"{n.path}: unknown PCIe controller")
            phys = n.u32s("phys")
            if not phys:
                raise DtError(f"{n.path}: no phys")
            phy_node = self.fdt.phandle(phys[0], f"{n.path}:phys")
            phy = PCIE_PHY_BY_REG.get(phy_node.reg_addr() or -1)
            if phy is None:
                raise DtError(f"{n.path}: unknown PCIe PHY {phy_node.path}")
            # Endpoint the DT names under the root port (`pcie@0,0/<dev>`),
            # e.g. the 5B's soldered AP6275P `pci14e4,449d`.  Most boards
            # name none: the device is found by enumeration.
            endpoint = None
            for rp in n.children:
                if rp.string("device_type") != "pci":
                    continue
                for dev in rp.children:
                    if dev.compatible() and dev.okay():
                        if endpoint is not None:
                            raise DtError(f"{n.path}: several endpoint nodes")
                        endpoint = dev.compatible()[0]
            out.append({
                "ctl": ctl,
                "phy": phy,
                "perst": self.gpio(n, "reset-gpios"),
                "supply": self.regulator(n, "vpcie3v3-supply"),
                "endpoint": endpoint,
            })
        order = list(PCIE_BY_APB.values())
        return sorted(out, key=lambda p: order.index(p["ctl"]))

    def codec(self) -> dict | None:
        found = []
        for n in self.fdt.root.walk():
            c = n.compatible()
            if c and c[0] in CODECS and n.okay():
                found.append(n)
        if len(found) > 1:
            raise DtError(f"{len(found)} enabled codecs, one expected")
        if not found:
            return None
        n = found[0]
        out = {"kind": CODECS[n.compatible()[0]], "compatible": n.compatible()[0], "dev": self.i2c_dev(n),
               "i2s": None, "hp_det": None, "hp_amp": None}
        ph = n.u32s("phandle")
        for card in self.nodes("simple-audio-card"):
            cdc = card.child("simple-audio-card,codec")
            cpu = card.child("simple-audio-card,cpu")
            if not (cdc and cpu and ph and cdc.u32s("sound-dai")[:1] == ph[:1]):
                continue
            i2s = self.fdt.phandle(cpu.u32s("sound-dai")[0], f"{cpu.path}:sound-dai")
            if I2S_COMPAT not in i2s.compatible() or not i2s.okay():
                raise DtError(f"{card.path}: codec's cpu dai is not an enabled RK3588 I2S")
            out["i2s"] = {
                "base": i2s.reg_addr(),
                "pads": self.pads(i2s),
                "tx_route": i2s.u32s("rockchip,i2s-tx-route"),
                "rx_route": i2s.u32s("rockchip,i2s-rx-route"),
                "clock_master": self.clock_master(card, cdc),
                "trcm": self.trcm(i2s),
                "irq_spi": self.gic_spi(i2s),
            }
            out["hp_det"] = self.gpio(card, "simple-audio-card,hp-det-gpios")
            out["hp_amp"] = self.hp_amp(card)
        return out

    def clock_master(self, card: Node, cdc: Node) -> str:
        """Who drives BCLK/LRCK (2026-12-16), as mainline simple-card-utils.c
        `simple_util_parse_daifmt`: card-level `bitclock-master` /
        `frame-master` phandles compared with the codec sub-node; with
        neither, the codec sub-node's legacy boolean flags
        (`snd_soc_daifmt_parse_clock_provider_as_flag`); with none, the
        codec is the consumer (soc-core.c
        `snd_soc_daifmt_clock_provider_from_bitmap` default CBC_CFC)."""
        pre = "simple-audio-card,"
        bit_p = card.u32s(pre + "bitclock-master")
        frm_p = card.u32s(pre + "frame-master")
        cph = cdc.u32s("phandle")
        if bit_p or frm_p:
            bit = bool(bit_p and cph and bit_p[0] == cph[0])
            frm = bool(frm_p and cph and frm_p[0] == cph[0])
        else:
            bit = "bitclock-master" in cdc.props
            frm = "frame-master" in cdc.props
        if bit != frm:
            raise DtError(f"{card.path}: bit clock and frame clock from different providers (not supported)")
        return "Codec" if bit else "Cpu"

    def trcm(self, i2s: Node) -> str:
        """`rockchip,trcm-sync-tx-only` / `-rx-only` (mainline
        rockchip_i2s_tdm.c probe: both at once is -EINVAL)."""
        tx = "rockchip,trcm-sync-tx-only" in i2s.props
        rx = "rockchip,trcm-sync-rx-only" in i2s.props
        if tx and rx:
            raise DtError(f"{i2s.path}: both trcm-sync-tx-only and trcm-sync-rx-only")
        return "TxOnly" if tx else ("RxOnly" if rx else "Independent")

    def gic_spi(self, node: Node) -> int | None:
        """`interrupts = <GIC_SPI n flags ...>` on the GIC -> n.  GIC_SPI = 0
        (dt-bindings/interrupt-controller/arm-gic.h); the RK3588 GICv3 node
        has #interrupt-cells = 4 (type, number, flags, PPI partition)."""
        cells = node.u32s("interrupts")
        if not cells:
            return None
        n = node
        while n is not None and "interrupt-parent" not in n.props:
            n = n.parent
        if n is None:
            raise DtError(f"{node.path}: interrupts without an interrupt-parent")
        gic = self.fdt.phandle(n.u32s("interrupt-parent")[0], f"{n.path}:interrupt-parent")
        if "arm,gic-v3" not in gic.compatible():
            raise DtError(f"{node.path}: interrupt parent {gic.path} is not the GICv3")
        width = gic.u32s("#interrupt-cells")
        if not width or len(cells) != width[0]:
            raise DtError(f"{node.path}: interrupts is not exactly one GIC specifier")
        if cells[0] != 0:
            raise DtError(f"{node.path}: interrupt is not a GIC_SPI")
        return cells[1]

    def hp_amp(self, card: Node) -> dict | None:
        """Enable line of the amplifier in front of the headphone jack
        (2026-12-16): an `aux-devs` amplifier whose `<prefix> OUTL`/`OUTR`
        the card's `routing` (sink, source pairs) feeds to a `Headphone`
        widget.  That is exactly when Linux powers it (simple-amplifier.c
        `drv_event`, DAPM path to the Headphone endpoint); an aux-dev no
        route reaches stays at its probe level (GPIOD_OUT_LOW) in Linux, so
        it is not reported."""
        pre = "simple-audio-card,"
        widgets = card.strings(pre + "widgets")
        routing = card.strings(pre + "routing")
        if len(widgets) % 2 or len(routing) % 2:
            raise DtError(f"{card.path}: widgets/routing are not pairs")
        phones = {widgets[i + 1] for i in range(0, len(widgets), 2) if widgets[i] == "Headphone"}
        found = []
        for ph in card.u32s(pre + "aux-devs"):
            amp = self.fdt.phandle(ph, f"{card.path}:aux-devs")
            if not amp.okay():
                continue
            prefix = amp.string("sound-name-prefix")
            outs = {f"{prefix} {o}" if prefix else o for o in ("OUTL", "OUTR")}
            if not any(routing[i] in phones and routing[i + 1] in outs for i in range(0, len(routing), 2)):
                continue
            if "simple-audio-amplifier" not in amp.compatible():
                raise DtError(f"{amp.path}: headphone amplifier of an unsupported kind {amp.compatible()}")
            found.append(amp)
        if len(found) > 1:
            raise DtError(f"{card.path}: several headphone amplifiers")
        return self.gpio(found[0], "enable-gpios") if found else None

    def typec(self) -> dict | None:
        n = self.one("fcs,fusb302")
        if n is None:
            return None
        return {"dev": self.i2c_dev(n), "vbus": self.regulator(n, "vbus-supply")}

    def rtc(self) -> dict | None:
        n = self.one("haoyu,hym8563")
        return None if n is None else self.i2c_dev(n)

    def vdd_npu(self) -> dict | None:
        """The NPU core supply `vdd_npu_s0` (2026-12-17).  The driver
        (`cru_rk3588::npu_rail_set_uv`) speaks the mainline fan53555.c RK8602
        recipe with `fcs,suspend-voltage-selector = <1>` (active voltage =
        reg 0x06): any other part or selector is refused here so a new board
        cannot silently get the wrong register map.  Why a table field: the
        5B/5 put this buck on I2C2 (i2c2m0, GPIO0_B7/C0), the 5 Plus/Ultra on
        I2C1 (i2c1m2, GPIO0_D4/D5); the hard-coded I2C2 never reached the
        5 Plus rail, so its NPU ran on the 900 MHz no-rail fallback."""
        found = [n for n in self.fdt.root.walk()
                 if n.okay() and n.string("regulator-name") == "vdd_npu_s0"]
        if not found:
            return None
        if len(found) > 1:
            raise DtError(f"{len(found)} enabled vdd_npu_s0 regulators, one expected")
        n = found[0]
        if "rockchip,rk8602" not in n.compatible():
            raise DtError(f"{n.path}: vdd_npu_s0 is {n.compatible()}, the driver speaks rockchip,rk8602 only")
        if n.u32s("fcs,suspend-voltage-selector") != [1]:
            raise DtError(f"{n.path}: vdd_npu_s0 suspend-voltage-selector is not <1>; the driver's active "
                          "voltage register (0x06) assumes it")
        return self.i2c_dev(n)

    def wlan_rfkill(self) -> dict | None:
        for n in self.nodes("rfkill-gpio"):
            if n.string("radio-type") == "wlan":
                return self.gpio(n, "shutdown-gpios")
        return None

    def bluetooth(self) -> dict | None:
        found = []
        for n in self.fdt.root.walk():
            if n.name.split("@")[0] == "bluetooth" and n.okay() and n.parent and n.parent.okay():
                found.append(n)
        if len(found) > 1:
            raise DtError("several bluetooth nodes")
        if not found:
            return None
        n = found[0]
        uart = self.fdt.alias_index(n.parent, "serial")
        if uart is None:
            raise DtError(f"{n.parent.path}: serial controller without a serialN alias")
        return {
            "uart": uart,
            "compatible": n.compatible()[0] if n.compatible() else "",
            "shutdown": self.gpio(n, "shutdown-gpios"),
            "device_wakeup": self.gpio(n, "device-wakeup-gpios"),
            "host_wakeup": self.gpio(n, "host-wakeup-gpios"),
        }

    def gmac(self) -> dict | None:
        found = list(self.nodes("rockchip,rk3588-gmac"))
        if len(found) > 1:
            raise DtError("several enabled GMACs; the table holds one")
        if not found:
            return None
        n = found[0]
        gid = GMAC_BY_REG.get(n.reg_addr() or -1)
        if gid is None:
            raise DtError(f"{n.path}: unknown GMAC instance")
        phy = None
        ph = n.u32s("phy-handle")
        if ph:
            p = self.fdt.phandle(ph[0], f"{n.path}:phy-handle")
            ra = p.u32s("reset-assert-us")
            rd = p.u32s("reset-deassert-us")
            reg = p.u32s("reg")
            if len(reg) != 1 or reg[0] > 31:
                raise DtError(f"{p.path}: MDIO PHY without a 5-bit address")
            phy = {
                "addr": reg[0],
                "reset": self.gpio(p, "reset-gpios"),
                "reset_assert_us": ra[0] if ra else 0,
                "reset_deassert_us": rd[0] if rd else 0,
            }
        tx = n.u32s("tx_delay")
        rx = n.u32s("rx_delay")
        return {
            "id": gid,
            "phy_mode": n.string("phy-mode") or "",
            "clock_in_out": n.string("clock_in_out") or "",
            "pads": self.pads(n),
            "tx_delay": tx[0] if tx else None,
            "rx_delay": rx[0] if rx else None,
            "phy": phy,
        }

    def usb_vbus(self) -> list[dict]:
        out = []
        for phy in self.fdt.root.walk():
            if "rockchip,rk3588-usb2phy" not in phy.compatible() or not phy.okay():
                continue
            idx = USB2PHY_BY_GRF.get(phy.parent.reg_addr() if phy.parent else -1)
            if idx is None:
                raise DtError(f"{phy.path}: unknown usb2phy instance")
            for port in phy.children:
                kind = {"otg-port": "UsbPort::Otg", "host-port": "UsbPort::Host"}.get(port.name)
                if kind is None or not port.okay():
                    continue
                for prop in ("vbus-supply", "phy-supply"):
                    r = self.regulator(port, prop)
                    if r is not None:
                        out.append({"phy": idx, "port": kind, "supply": r})
        return sorted(out, key=lambda u: (u["phy"], u["port"]))

    def describe(self) -> dict:
        root = self.fdt.root
        return {
            "model": root.string("model") or "",
            "compatible": root.string("compatible") or "",
            "hdmi_tx": self.hdmi_tx(),
            "hdmi_rx": self.hdmi_rx(),
            "pcie": self.pcie(),
            "codec": self.codec(),
            "typec": self.typec(),
            "rtc": self.rtc(),
            "vdd_npu": self.vdd_npu(),
            "wlan_rfkill": self.wlan_rfkill(),
            "bluetooth": self.bluetooth(),
            "gmac": self.gmac(),
            "usb_vbus": self.usb_vbus(),
        }


# ── Rust rendering ──────────────────────────────────────────────────────────


def r_pad(p: dict) -> str:
    return f"Pad::new({p['bank']}, {p['pin']}, {p['func']}), // {pin_name(p['bank'], p['pin'])} {p['group']}"


def r_pads(pads: list[dict], ind: str) -> str:
    if not pads:
        return "&[]"
    lines = "".join(f"{ind}    {r_pad(p)}\n" for p in pads)
    return "&[\n" + lines + f"{ind}]"


def r_gpio(g: dict | None) -> str:
    if g is None:
        return "None"
    return f"Some(Gpio::new({g['bank']}, {g['pin']}, {'true' if g['active_low'] else 'false'}))"


def r_gpio_comment(g: dict | None, what: str) -> str:
    if g is None:
        return ""
    pol = "active low" if g["active_low"] else "active high"
    return f" // {pin_name(g['bank'], g['pin'])}, {pol}" + (f" ({what})" if what else "")


def r_note(g: dict | None, ind: str) -> str:
    """Supplement provenance, printed above the field it fills."""
    if g is None or not g.get("note"):
        return ""
    words = ("SUPPLEMENT, not in the pinned DTB: " + g["note"]).split()
    lines, cur = [], ""
    for w in words:
        if len(cur) + len(w) + 1 > 88 - len(ind):
            lines.append(cur)
            cur = w
        else:
            cur = f"{cur} {w}".strip()
    lines.append(cur)
    return "".join(f"{ind}// {line}\n" for line in lines)


def r_reg_body(r: dict, ind: str) -> str:
    g = r["gpio"]
    return (
        "Regulator {\n"
        f"{ind}    name: \"{r['name']}\",\n"
        f"{ind}    enable: Gpio::new({g['bank']}, {g['pin']}, {'true' if g['active_low'] else 'false'}),"
        f"{r_gpio_comment(g, '')}\n"
        f"{ind}    startup_us: {r['startup_us']},\n"
        f"{ind}}}"
    )


def r_reg(r: dict | None, ind: str) -> str:
    return "None" if r is None else f"Some({r_reg_body(r, ind)})"


def r_i2c(d: dict, ind: str) -> str:
    return (
        "I2cDev {\n"
        f"{ind}    bus: {d['bus']},\n"
        f"{ind}    bus_pads: {r_pads(d['bus_pads'], ind + '    ')},\n"
        f"{ind}    addr: {d['addr']:#04x},\n"
        f"{r_note(d['int'], ind + '    ')}"
        f"{ind}    int: {r_gpio(d['int'])},{r_gpio_comment(d['int'], 'interrupt line')}\n"
        f"{ind}}}"
    )


def r_u8s(v: list[int]) -> str:
    return "&[" + ", ".join(str(x) for x in v) + "]"


def r_opt_str(v: str | None) -> str:
    return "None" if v is None else f"Some({json.dumps(v)})"


def render(dtb_name: str, sha: str, module: str, feature: str | None, short: str, d: dict,
           supplements: list[dict]) -> str:
    o = []
    o.append("// @generated by tools/gen_board_desc.py - DO NOT EDIT.\n")
    o.append(f"// Source: assets/boards/{dtb_name}\n")
    o.append(f"// sha256: {sha}\n")
    o.append("// Regenerate with `make gen-boards`; `make lint-boards` fails when this file\n")
    o.append("// and the DTB (+ assets/boards/supplements.json) disagree.\n")
    o.append(f"// Selected by: {('feature `' + feature + '`') if feature else 'no board feature yet (host-tested only)'}.\n")
    if supplements:
        o.append(f"// Supplements applied: {len(supplements)} (see the SUPPLEMENT notes below).\n")
    o.append("\nuse super::*;\n\n")
    o.append(f"/// {d['model']} ({d['compatible']}).\n")
    o.append("pub static BOARD: Board = Board {\n")
    o.append(f"    name: \"{short}\",\n")
    o.append(f"    model: \"{d['model']}\",\n")
    o.append(f"    compatible: \"{d['compatible']}\",\n")
    o.append(f"    source: Source::Dtb {{\n        file: \"{dtb_name}\",\n        sha256: \"{sha}\",\n    }},\n")

    # HDMI TX
    if d["hdmi_tx"]:
        o.append("    hdmi_tx: &[\n")
        for h in d["hdmi_tx"]:
            o.append("        HdmiTx {\n")
            o.append(f"            id: {h['id']},\n")
            o.append(f"            pads: {r_pads(h['pads'], '            ')},\n")
            o.append(r_note(h["frl"], "            "))
            o.append(f"            frl_enable: {r_gpio(h['frl'])},{r_gpio_comment(h['frl'], 'asserted = FRL, TMDS = deasserted')}\n")
            o.append(f"            vp: {'None' if h['vp'] is None else 'Some(' + str(h['vp']) + ')'},\n")
            o.append("        },\n")
        o.append("    ],\n")
    else:
        o.append("    hdmi_tx: &[],\n")

    # HDMI RX
    rx = d["hdmi_rx"]
    if rx is None:
        o.append("    hdmi_rx: None,\n")
    else:
        o.append("    hdmi_rx: Some(HdmiRx {\n")
        o.append(f"        pads: {r_pads(rx['pads'], '        ')},\n")
        o.append(f"        det_5v: {r_gpio(rx['det'])},{r_gpio_comment(rx['det'], 'asserted = source +5 V present')}\n")
        o.append("    }),\n")

    # PCIe
    if d["pcie"]:
        o.append("    pcie: &[\n")
        for p in d["pcie"]:
            o.append("        Pcie {\n")
            o.append(f"            ctl: PcieCtl::{p['ctl']},\n")
            o.append(f"            phy: {p['phy']},\n")
            o.append(f"            perst: {r_gpio(p['perst'])},{r_gpio_comment(p['perst'], 'PERST#')}\n")
            o.append(f"            supply: {r_reg(p['supply'], '            ')},\n")
            o.append(f"            endpoint: {r_opt_str(p['endpoint'])},\n")
            o.append("        },\n")
        o.append("    ],\n")
    else:
        o.append("    pcie: &[],\n")

    # Codec
    c = d["codec"]
    if c is None:
        o.append("    codec: None,\n")
    else:
        o.append("    codec: Some(Codec {\n")
        o.append(f"        kind: {c['kind']},\n")
        o.append(f"        compatible: \"{c['compatible']}\",\n")
        o.append(f"        dev: {r_i2c(c['dev'], '        ')},\n")
        i = c["i2s"]
        if i is None:
            o.append("        i2s: None,\n")
        else:
            o.append("        i2s: Some(I2sLink {\n")
            o.append(f"            base: 0x{i['base'] >> 16:04X}_{i['base'] & 0xFFFF:04X},\n")
            o.append(f"            pads: {r_pads(i['pads'], '            ')},\n")
            o.append(f"            tx_route: {r_u8s(i['tx_route'])},\n")
            o.append(f"            rx_route: {r_u8s(i['rx_route'])},\n")
            o.append(f"            clock_master: ClockMaster::{i['clock_master']},\n")
            o.append(f"            trcm: Trcm::{i['trcm']},\n")
            irq = "None" if i["irq_spi"] is None else f"Some({i['irq_spi']})"
            gic = "" if i["irq_spi"] is None else f" // GIC_SPI {i['irq_spi']} = GIC id {32 + i['irq_spi']}"
            o.append(f"            irq_spi: {irq},{gic}\n")
            o.append("        }),\n")
        o.append(f"        hp_det: {r_gpio(c['hp_det'])},{r_gpio_comment(c['hp_det'], 'headphone detect')}\n")
        o.append(r_note(c["hp_amp"], "        "))
        o.append(f"        hp_amp: {r_gpio(c['hp_amp'])},{r_gpio_comment(c['hp_amp'], 'headphone amplifier enable')}\n")
        o.append("    }),\n")

    # Type-C
    t = d["typec"]
    if t is None:
        o.append("    typec: None,\n")
    else:
        o.append("    typec: Some(TypeC {\n")
        o.append(f"        dev: {r_i2c(t['dev'], '        ')},\n")
        o.append(f"        vbus: {r_reg(t['vbus'], '        ')},\n")
        o.append("    }),\n")

    # RTC
    r = d["rtc"]
    o.append("    rtc: None,\n" if r is None else f"    rtc: Some({r_i2c(r, '    ')}),\n")

    # NPU core supply
    v = d["vdd_npu"]
    o.append("    vdd_npu: None,\n" if v is None else f"    vdd_npu: Some({r_i2c(v, '    ')}),\n")

    # Wi-Fi / Bluetooth
    o.append(f"    wlan_rfkill: {r_gpio(d['wlan_rfkill'])},{r_gpio_comment(d['wlan_rfkill'], 'rfkill shutdown')}\n")
    b = d["bluetooth"]
    if b is None:
        o.append("    bluetooth: None,\n")
    else:
        o.append("    bluetooth: Some(Bluetooth {\n")
        o.append(f"        uart: {b['uart']},\n")
        o.append(f"        compatible: \"{b['compatible']}\",\n")
        for k in ("shutdown", "device_wakeup", "host_wakeup"):
            o.append(f"        {k}: {r_gpio(b[k])},{r_gpio_comment(b[k], '')}\n")
        o.append("    }),\n")

    # GMAC
    g = d["gmac"]
    if g is None:
        o.append("    gmac: None,\n")
    else:
        o.append("    gmac: Some(Gmac {\n")
        o.append(f"        id: {g['id']},\n")
        o.append(f"        phy_mode: \"{g['phy_mode']}\",\n")
        o.append(f"        clock_in_out: \"{g['clock_in_out']}\",\n")
        o.append(f"        pads: {r_pads(g['pads'], '        ')},\n")
        for k in ("tx_delay", "rx_delay"):
            v = g[k]
            o.append(f"        {k}: {'None' if v is None else 'Some(' + format(v, '#04x') + ')'},\n")
        p = g["phy"]
        if p is None:
            o.append("        phy: None,\n")
        else:
            o.append("        phy: Some(EthPhy {\n")
            o.append(f"            addr: {p['addr']},\n")
            o.append(f"            reset: {r_gpio(p['reset'])},{r_gpio_comment(p['reset'], '')}\n")
            o.append(f"            reset_assert_us: {p['reset_assert_us']},\n")
            o.append(f"            reset_deassert_us: {p['reset_deassert_us']},\n")
            o.append("        }),\n")
        o.append("    }),\n")

    # USB VBUS
    if d["usb_vbus"]:
        o.append("    usb_vbus: &[\n")
        for u in d["usb_vbus"]:
            o.append("        UsbVbus {\n")
            o.append(f"            phy: {u['phy']},\n")
            o.append(f"            port: {u['port']},\n")
            o.append(f"            supply: {r_reg_body(u['supply'], '            ')},\n")
            o.append("        },\n")
        o.append("    ],\n")
    else:
        o.append("    usb_vbus: &[],\n")
    o.append("};\n")
    return "".join(o)


# ── driver ──────────────────────────────────────────────────────────────────


def load_supplements() -> dict:
    if not SUPPLEMENTS.exists():
        return {}
    data = json.loads(SUPPLEMENTS.read_text(encoding="utf-8"))
    out = {}
    for dtb, items in data.items():
        if dtb.startswith("_"):
            continue
        for s in items:
            for k in ("node", "property", "value", "source"):
                if not isinstance(s.get(k), str) or not s[k].strip():
                    raise DtError(f"supplements.json {dtb}: entry without '{k}'")
            if not s["property"].endswith("-gpios"):
                raise DtError(f"supplements.json {dtb}: only *-gpios properties may be supplemented")
        out[dtb] = items
    return out


def generate(dtb_name: str, module: str, feature: str | None, short: str, sups: dict) -> tuple[str, dict]:
    data = (ASSETS / dtb_name).read_bytes()
    sha = hashlib.sha256(data).hexdigest()
    desc = Desc(Fdt(data), sups.get(dtb_name.removesuffix(".dtb"), []), dtb_name)
    d = desc.describe()
    return render(dtb_name, sha, module, feature, short, d, desc.used_supplements), d


def check_mod_rs(errors: list[str]) -> None:
    mod_rs = OUT_DIR / "mod.rs"
    if not mod_rs.exists():
        errors.append(f"{mod_rs.relative_to(REPO)} is missing")
        return
    text = mod_rs.read_text(encoding="utf-8")
    for _dtb, module, feature, _short in BOARDS:
        # rustfmt must leave tool output alone: `--check` compares bytes
        # (same rule as crates/nxsafe-link `generated`).
        if not re.search(rf"^#\[rustfmt::skip\]\npub mod {module};", text, re.M):
            errors.append(f"src/boards/mod.rs does not declare `#[rustfmt::skip] pub mod {module};`")
        if feature and f'"{feature}"' not in text:
            errors.append(f"src/boards/mod.rs `current()` never names feature {feature}")


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--check", action="store_true", help="fail when a generated table is stale")
    ap.add_argument("--dump", metavar="DTB", help="print one DTB's description as JSON")
    ap.add_argument("--root", metavar="DIR", help="tree to read/write instead of this repo (tests)")
    args = ap.parse_args(argv)
    if args.root:
        global REPO, ASSETS, OUT_DIR, SUPPLEMENTS
        REPO = pathlib.Path(args.root).resolve()
        ASSETS = REPO / "assets" / "boards"
        OUT_DIR = REPO / "src" / "boards"
        SUPPLEMENTS = ASSETS / "supplements.json"
    try:
        sups = load_supplements()
        known = {b[0].removesuffix(".dtb") for b in BOARDS}
        for k in sups:
            if k not in known:
                raise DtError(f"supplements.json names an unknown board {k}")
        if args.dump:
            for b in BOARDS:
                if b[0] == args.dump or b[0].removesuffix(".dtb") == args.dump:
                    _, d = generate(*b, sups)
                    print(json.dumps(d, indent=2, sort_keys=True))
                    return 0
            print(f"unknown board {args.dump}", file=sys.stderr)
            return 2
        errors: list[str] = []
        for b in BOARDS:
            text, _ = generate(*b, sups)
            out = OUT_DIR / f"{b[1]}.rs"
            if args.check:
                cur = out.read_text(encoding="utf-8") if out.exists() else None
                if cur != text:
                    errors.append(f"{out.relative_to(REPO)} is stale (run `make gen-boards`)")
            else:
                OUT_DIR.mkdir(parents=True, exist_ok=True)
                out.write_text(text, encoding="utf-8")
                print(f"wrote {out.relative_to(REPO)}")
        check_mod_rs(errors)
        if errors:
            for e in errors:
                print(f"gen_board_desc: {e}", file=sys.stderr)
            return 1
        if args.check:
            print(f"board tables match their DTBs ({len(BOARDS)} boards)")
        return 0
    except (DtError, OSError, ValueError) as e:
        print(f"gen_board_desc: {e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
