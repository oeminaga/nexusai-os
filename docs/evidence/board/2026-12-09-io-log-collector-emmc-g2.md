# Board gate G2 — interaction-log collector on the 5B eMMC

Status: NOT RUN.  QEMU equivalent passes (`make test-interaction-collector`,
2026-12-09: emulated NVMe + eMMC on PCI SDHCI, failover, foreign-key refusal).

## What it proves

The interaction-log collector runs on the Orange Pi 5B's onboard eMMC
(`blk_emmc`, RK3588 SDHCI at 0xFE2E0000, PIO at identification clock) and
the kernel never writes an eMMC it was not told to use.

## Steps

1. Build an image with `io-log-backup` (needs `kv-raw-region`, which the
   5B LLM images carry), `NEXUSAI_IO_LOG_LEVEL=3` and
   `NEXUSAI_IO_LOG_SEAL_PUBKEY=<vendor .pub>`.  `blk-emmc` is already in
   the 5B bundle.
2. Boot with the eMMC unmarked.  `log io collector` must show
   `dev=emmc verdict=unmarked`.  If it shows `absent`, record `emmc probe`
   output: the eMMC did not come up and the gate stops here.
3. Read eMMC LBA 2048..(2048+8192) from Linux or U-Boot (`mmc read`) and
   confirm it is unchanged from before the boot.
4. Mark it: `tools/iolog_tool.py mark /dev/mmcblkN 2048 65536 --pub <key.pub>`
   from Linux on the board, or write the 512-byte marker through U-Boot.
5. Boot.  `log io collector` must show `dev=emmc verdict=marked
   sectors=65536 ACTIVE`; type `echo board-text-1`, then `log io verify`
   must show `collector region lines=N chain OK`.
6. Copy the region off (`dd if=/dev/mmcblkN skip=2048 count=65536`) and run
   `tools/iolog_tool.py read <copy> 0 --key <pem>`: the echo line must open.
7. Mark the eMMC with `--no-key` and boot: `verdict=foreign-key`, nothing
   written (repeat step 3).

## Record

Board, eMMC part number (EXT_CSD), commit, `log io collector` output for
steps 2/5/7, time per batch if noticeable (PIO at 400 kHz is slow: note
whether typing lags).

## Known limits

- PIO at the identification clock: expect a few KiB/s.  If typing lags,
  the HS200 bring-up (`emmc probe` notes in cli.rs) comes first.
- An NVMe SSD on the 5 Plus / Ultra / AI Station reads `absent` until an
  RK3588 PCIe host driver exists.
