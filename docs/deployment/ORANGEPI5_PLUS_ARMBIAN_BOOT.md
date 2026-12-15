# Orange Pi 5 Plus Armbian Boot Notes

These notes capture the parts of Armbian's `armbian/build` tree that matter for
getting NexusAI OS booting on Orange Pi 5 Plus.

## Board Identity

Armbian's board file is `config/boards/orangepi5-plus.conf`.

Key values:

- `BOOT_SOC="rk3588"`
- `BOOTCONFIG="orangepi-5-plus-rk3588_defconfig"`
- `BOOT_FDT_FILE="rockchip/rk3588-orangepi-5-plus.dtb"`
- `BOOT_SCENARIO="spl-blobs"`
- `BOOT_SUPPORT_SPI="yes"`
- `BOOT_SPI_RKSPI_LOADER="yes"`
- `IMAGE_PARTITION_TABLE="gpt"`

Do not use the non-Plus Orange Pi 5 package or DTB for this board.

## SD / eMMC Loader Placement

Armbian installs the combined Rockchip SD/eMMC loader like this:

```sh
dd if=u-boot-rockchip.bin of=<device> bs=32k seek=1 conv=notrunc status=none
```

That places `u-boot-rockchip.bin` at byte offset 32768, which is sector 64.
The NexusAI Rockchip image composer follows this placement and starts the FAT
payload partition at sector 32768 by default.

## SPI Loader Placement

Armbian flashes SPI NOR using the SPI-specific image:

```sh
flashcp -v -p u-boot-rockchip-spi.bin /dev/mtd0
```

The repo target that wraps this safely is:

```sh
make flash-orangepi-5-plus-spi \
  ORANGEPI5_PLUS_SPI_HOST=<board-ip-or-host> \
  ORANGEPI5_PLUS_SPI_USER=orangepi \
  ORANGEPI5_PLUS_SPI_CONFIRM=1
```

The helper backs up `/dev/mtd0` before flashing and stores the backup under
`.state/rockchip-bootloader/orangepi5-plus-current/spi-backups/`.

## U-Boot Console Defaults

For RK3588, Armbian defaults the serial console to `ttyS2`. Its Linux boot
script uses `console=ttyS2,1500000` when serial is enabled. During NexusAI boot
bring-up, connect UART2 at 1500000 baud to see U-Boot and early kernel output.

## Armbian Linux Boot Script Difference

Armbian's `config/bootscripts/boot-rockchip64.cmd` is for Linux distributions:
it loads `/boot/Image`, `/boot/uInitrd`, and `/boot/dtb/${fdtfile}`, then calls
`booti` with the loaded DTB.

NexusAI OS is a bare-metal payload. Its generated `boot.cmd` therefore loads
`kernel.bin` and uses U-Boot's control FDT (`${fdtcontroladdr}`) for the `booti`
handoff, with a `go` fallback for serial-only debugging.

## Practical Boot Strategy

1. Use the Plus-specific Armbian package to obtain `u-boot-rockchip.bin` and
   `u-boot-rockchip-spi.bin`.
2. For blank SD boot, compose the image with `u-boot-rockchip.bin` at sector 64.
3. If the board ignores the SD card, boot Armbian and flash SPI using
   `u-boot-rockchip-spi.bin` via `/dev/mtd0`.
4. Set U-Boot `boot_targets` to prefer SD if SPI U-Boot still chooses another
   device first.
