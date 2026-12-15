# Orange Pi 5B — Board Access & Test Cheatsheet

Operational reference for the RK3588S Orange Pi 5B target (bare-metal
NexusAI, boots via `boot/rk3588-skeleton` → BL31 → kernel; U-Boot is
**not** used).

## Serial console (UART, macOS)

The RK3588 debug UART runs at **1.5 Mbaud, 8N1, no flow control**
(`serial2:1500000n8` in the vendor DT). Connect over a USB-serial adapter:

```bash
# Find the adapter (plug it in first):
ls /dev/cu.usbserial-* /dev/cu.usbmodem* 2>/dev/null

# Connect (picocom — preferred):
picocom -b 1500000 --flow n --databits 8 --parity n --stopbits 1 /dev/cu.usbserial-0001

# Or with screen (built into macOS):
screen /dev/cu.usbserial-0001 1500000
```

- Use the **`cu.*`** node, not `tty.*` — `cu` doesn't block on carrier detect.
- The device name varies by adapter (`usbserial-0001`, `usbserial-10`, …);
  substitute what the `ls` above prints.
- **Exit picocom:** `Ctrl-A` then `Ctrl-X`.
- **Exit screen:** `Ctrl-A` then `k`, then `y`.
- Garbage characters ⇒ wrong baud (must be `1500000`).

## Build + flash (macOS, `diskutil`/`dd`)

The flashing command in use is `make flash` (see *Guided flasher* below). It
builds the full image `image-orangepi-5b-full`
(`.state/rk3588-boot/nexusai-5b-full.img`), or with `MODELS=0` the kernel-only
`image-orangepi-5b-nomodels` (`.state/rk3588-boot/nexusai-5b.img`).

The dense-only image (primary model, no OLMoE slots) can still be built and
written with a raw `dd`:

```bash
# Dense-only LLM image (BL31 resident, all 8 cores, A76 matvec workers):
make image-orangepi-5b-llm
make flash-orangepi-5b-llm            # auto-detects the SD card
```

The image recipes default to `SKELETON_VERIFIED_BOOT=pq`, so they need the
boot signing keys (`docs/deployment/VERIFIED_BOOT_PER_BOARD.md`).

Every 5B image runs all 8 cores; there is no single-core board image
(2026-11-29). `flash-orangepi-5b-llm` auto-picks the external/removable
disk; override with `FLASH_DISK=/dev/diskN` if needed.

### Fast reflash — kernel region only

After the card has been imaged once, a kernel change does **not** need a
full reflash. These rebuild the kernel with the same env as the image
target and `dd` just the 8 MiB kernel region; the skeleton/BL31 below it
and the model blob at `ORANGEPI5B_LLM_LBA` are left intact — seconds
instead of minutes.

```bash
make flash-orangepi-5b-llm-kernel       # 8-core kernel, same feature list as the image
```

The chosen `BOARD_FEATURE` is echoed before the write — check it.

### Guided flasher

`scripts/flash.sh` wraps build + device pick + confirm + write for the 5B
too:

```bash
make flash BOARD=orangepi-5b                      # the full image
make flash BOARD=orangepi-5b MODELS=0             # kernel only, no model packs
scripts/flash.sh --board orangepi-5b --no-models --dev --device /dev/disk4
```

There is one image since 2026-11-29: 8-core kernel, the primary model, the
OLMoE slots and the baked prompt seed. `MODELS=0` / `--no-models` is the
small kernel-only image for driver and board work. The 5B is
**`--dev` only** — its RKNS image has no FAT boot partition, so the
`--serial` identity-injection path can't run; provision over the console
or network after boot instead.

After a successful flash the built image is deleted (a 5B image is about
13 GiB). Keep it with `KEEP_IMAGE=1` or `--keep-image`.

## On-board test / bring-up verbs

At the `root@… %` shell prompt over the UART console:

| Verb | Purpose |
|------|---------|
| `smp` | Worker registration + each secondary's raw MPIDR (`worker_count` should be 4) |
| `cpu clk max` | Raise the A55 cluster (LPLL) + A76 clusters to full speed; prints measured MHz before/after |
| `cpu clk status` | Measured CPU MHz + GPLL rate |
| `membench` | Measured CPU MHz + DRAM read/copy/set bandwidth + load latency |
| `dwmmc info` | microSD state (mode/clock/bus-width/UHS + IDMAC counters) |
| `dwmmc bench 32` | Sequential read throughput (MB/s) over 32 MiB |
| `npu clk max` | Raise the NPU clock; prints measured PVTPLL / GPLL-fallback MHz |
| `npu rail` | Read the RK8602 vdd_npu rail (I2C2 0x42) |
| `npu int8-selftest` | NPU INT8 matmul correctness self-test |
| `llm status` | Model/runtime state, resident bytes, prefetch worker counters, NPU backend |
| `llm model select 0` / `llm open selected` | Load the on-SD model pack |
| `llm infer 16 hello` | Generate 16 tokens; prints ms/token + tok/s |

Typical fast-path session:

```
cpu clk max
smp
llm open selected
llm infer 16 hello
```

## Notes

- Reboots do **not** cut PMIC power — a wedged RK806/RK8602 rail persists
  across a soft reboot. Fully unplug for ~10 s to reset the PMIC state.
- The kernel runs the console on UART. The first-stage skeleton brings up
  HDMI and shows the boot logo; the kernel then takes over that scanout for
  its own logo screen and GUI (`src/drivers/vop2_rk3588.rs`).
