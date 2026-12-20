# Board device trees: sources

These blobs are the input of `tools/gen_board_desc.py`, which writes the
per-board pin tables in `src/boards/`. The kernel never loads them and
never parses a device tree at run time (owner decision, 2026-12-16). Every
generated table names its blob and that blob's sha256 in its header, and
`make lint-boards` (also run by pre-commit and CI) fails when a blob, the
supplements or a table changes without the others.

## Blobs

| File | sha256 | Upstream source |
| --- | --- | --- |
| `rk3588s-orangepi-5b.dtb` | `36ebdd8e9b591b8a85b53542f7ebbfc43a80633e1e5a3c7a96e6b9c4744b1841` | <https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3588s-orangepi-5b.dts> |
| `rk3588s-orangepi-5.dtb` | `72dede7b5ce57f3441f25ed807be9b74460f41eb4dcb34c854c42d52673edd93` | <https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3588s-orangepi-5.dts> |
| `rk3588-orangepi-5-plus.dtb` | `3a05df8d04c56ddfe5194543a7164ef7c67307de18ac729fe7a62de938585e73` | <https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3588-orangepi-5-plus.dts> |
| `rk3588-orangepi-5-ultra.dtb` | `d6c4706c08e7658a47f3c67d439a75b1beb19f40bc0a5f4d4c1d82e83b7b89d2` | <https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3588-orangepi-5-ultra.dts> |

The 5 and 5B share
<https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3588s-orangepi-5.dtsi>;
the 5 Plus and 5 Ultra share
<https://github.com/torvalds/linux/blob/master/arch/arm64/boot/dts/rockchip/rk3588-orangepi-5.dtsi>.
SoC nodes come from `rk3588s.dtsi`, `rk3588-base.dtsi` and
`rk3588-base-pinctrl.dtsi` in the same directory.

**How they were obtained.** All four were copied unchanged from the
`dtb-7.0.7-edge-rockchip64/rockchip/` directory of an Armbian 7.0.7-edge
(rockchip64) boot partition. Armbian compiled them from the Linux 7.0.7
tree together with its own rockchip64 edge patch set. We did not check
whether that patch set touches these four boards. The tables therefore
cite what the blob says, not the upstream text. To compare the two, run
`python3 tools/gen_board_desc.py --dump <dtb>`: it prints the description
the generator extracts from a blob, as JSON.

**Licence.** The upstream `.dts`/`.dtsi` sources carry
`SPDX-License-Identifier: (GPL-2.0+ OR MIT)`, and the blobs are compiled
from them. Like the other files under `assets/`, they keep their own
licence and are listed in `THIRD_PARTY.md`.

## Supplements

`supplements.json` adds a few `*-gpios` properties that newer mainline
device trees have and these 7.0.7 blobs lack. Today these are the HDMI TX
`frl-enable-gpios` of the 5, 5B and 5 Plus. Entries are grouped under the
blob's name without `.dtb`, and each entry has these fields:

- `node`: a node path;
- `property`: the property name;
- `value`: the value, in dts spelling (`gpio4 RK_PB6 GPIO_ACTIVE_LOW`);
- `source`: the upstream URL the value was read from.

The generator refuses an entry in these cases:

- a field is missing, including `source`;
- the property is not a `*-gpios` property;
- the node does not exist in the blob;
- the blob already holds the property with the same value (the entry is
  stale: delete it) or with a different value (the entry contradicts the
  blob).

A table that uses a supplement prints the entry above the field it fills.
