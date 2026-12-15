# Orange Pi 5B Armbian Boot Notes

Target hardware: Orange Pi 5B 16GB with Rockchip RK3588S.

Armbian identifies this board as `config/boards/orangepi5b.csc`.

> This U-Boot path is an alternative, not the boot path in use. The 5B
> images that `make flash` builds boot without U-Boot: NexusAI skeleton
> (`boot/rk3588-skeleton`) -> TF-A BL31 -> kernel at `0x00480000`. See
> [`../ORANGEPI_5B_BOARD.md`](../ORANGEPI_5B_BOARD.md).

Key values:

- `BOOT_SOC="rk3588"`
- `BOOTCONFIG="orangepi-5b-rk3588s_defconfig"`
- `BOOT_FDT_FILE="rockchip/rk3588s-orangepi-5b.dtb"`
- `BOOT_SCENARIO="spl-blobs"`
- `IMAGE_PARTITION_TABLE="gpt"`
- serial console: `ttyS2`

Do not use the Orange Pi 5 Plus package or DTB for this board.

## Armbian U-Boot Package

The working Armbian package path is:

```text
https://apt.armbian.com/pool/main/l/linux-u-boot-orangepi5b-edge/linux-u-boot-orangepi5b-edge_26.2.1_arm64__2017.09-S6c80-Pb178-Hedea-V2c06-B2eb2-R448a.deb
```

Unlike Orange Pi 5 Plus, this package does not provide a combined
`u-boot-rockchip.bin`. It provides split boot stages:

- `idbloader.img`
- `u-boot.itb`

Armbian's installer writes them like this:

```sh
dd if=idbloader.img of=<device> seek=64 conv=notrunc
dd if=u-boot.itb of=<device> seek=16384 conv=notrunc
```

The NexusAI image target follows that layout and places the FAT payload
partition at sector 32768.

## Build And Flash

Build the SD image:

```sh
make image-orangepi-5b-armbian-uboot
```

Flash it to an SD card:

```sh
make flash-orangepi-5b-armbian-uboot-img DEVICE=/dev/diskN FLASH_CONFIRM=1
```

On macOS, raw flashing may require running the underlying `flash_device.py`
command with `sudo`, as done by the operator when `/dev/rdiskN` returns
`Permission denied`.

## Build U-Boot From Source

Yes, we can build our own Orange Pi 5B U-Boot artifacts instead of consuming the
prebuilt Armbian `.deb`. The practical path is to reuse Armbian's build
framework so we keep the board config, patches, and RK3588 boot-stage packaging
aligned with the upstream 5B recipe.

The fetched package metadata says the Armbian 5B bootloader was built from:

- U-Boot source: `https://github.com/radxa/u-boot.git`
- revision: `6c807ac5008722e240f5282229c15a40aba4918f`
- branch label: `next-dev-v2024.10`
- patch directory: `legacy/u-boot-radxa-rk35xx`
- BL31 input: `rk35/rk3588_bl31_v1.48.elf`
- target outputs: `idbloader.img` and `u-boot.itb`

Use the source-build wrapper:

```sh
scripts/build_orangepi5b_uboot_armbian.sh
```

It clones `https://github.com/armbian/build.git` into `.state/armbian-build`,
runs Armbian's non-interactive U-Boot artifact command:

```sh
./compile.sh uboot \
	BOARD=orangepi5b \
	BRANCH=edge \
	RELEASE=bookworm \
	BUILD_MINIMAL=yes \
	BUILD_DESKTOP=no \
	KERNEL_CONFIGURE=no \
	SHARE_LOGS=no \
	ARTIFACT_IGNORE_CACHE=yes
```

The wrapper intentionally disables Armbian's local/remote artifact cache so the
default path compiles U-Boot instead of only downloading a cached `.deb`. Pass
`--allow-cache` only when you want Armbian's faster cached-artifact behavior.

Then it extracts the resulting `linux-u-boot-orangepi5b-edge_*.deb` into:

```text
.state/rockchip-bootloader/orangepi5b-built/
```

Build a NexusAI SD image with those locally built artifacts:

```sh
make image-orangepi-5b-uboot \
	ROCKCHIP_IDBLOADER=.state/rockchip-bootloader/orangepi5b-built/idbloader.img \
	ROCKCHIP_UBOOT_ITB=.state/rockchip-bootloader/orangepi5b-built/u-boot.itb
```

On macOS, the Armbian source build requires Docker Desktop plus Homebrew Bash 5,
`coreutils`, and `git`. The wrapper automatically re-executes itself with
Homebrew Bash 5 when available and prepends Homebrew's GNU tools to `PATH`.
U-Boot is open source, but RK3588 initialization still depends on Rockchip rkbin
firmware inputs such as BL31 and DDR/SPL components.

## SPI Note

The inspected Armbian Orange Pi 5B package did not include
`u-boot-rockchip-spi.bin` or `rkspi_loader.img`, and the board config does not
advertise `BOOT_SUPPORT_SPI="yes"` like the Orange Pi 5 Plus config does.
Treat the 5B path as SD/eMMC bootloader provisioning, not Plus-style SPI flash.
