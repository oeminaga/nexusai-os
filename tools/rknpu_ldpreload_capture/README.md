# rknpu_ldpreload_capture

Userspace (no kernel module, no root) RKNPU2 regcmd capture for reverse
engineering the INT4 weight-decode programming. See
[`docs/npu/int4-decode-reverse-engineering.md`](../../docs/npu/int4-decode-reverse-engineering.md)
for the why and how it fits the overall RE plan (§5b, §5c).

## What it captures

By interposing `ioctl` and `mmap` in the vendor `librknnrt` process, it records:

- **`cap<NNN>.regcmd`** — raw register-command bytes for each submitted task.
  Directly consumable by [`tools/rknpu_diff_offsets.py`](../rknpu_diff_offsets.py).
- **`cap<NNN>.meta`** — task fields (`regcfg_amount`, `regcmd_addr`, resolution
  status) and the geometry marker.
- **`cap<NNN>.bufNN_dma0x….bin`** — every DMA buffer known at submit time,
  including the **packed weight tile** whose INT4 layout you want to inspect.

## Why a second capture path

The kprobe module (`tools/rknpu_capture_regcmd_mod/`) and bpftrace script
(`tools/rknpu_capture_regcmd.sh`) capture from kernel side and need root +
`CONFIG_KPROBES` (and, for `/dev/mem`, `CONFIG_STRICT_DEVMEM=n`). This shim
needs none of that — it runs inside the vendor process. It also dumps the
referenced weight buffer, which the kernel-side paths do not.

## Build

On the RK3588 board (native aarch64):

```sh
make
```

Or cross-compile: `make CC=aarch64-linux-gnu-gcc`.

> This targets Linux/aarch64. It will not compile on macOS/other hosts — it
> interposes `mmap`/`ioctl` and uses `RTLD_NEXT`.

## Run

```sh
export RKNPU_CAPTURE_DIR=/tmp/rkcap
export RKNPU_CAPTURE_MARKER=/tmp/rknpu_capture_marker   # optional; same
                                                        # convention as the
                                                        # kprobe path
mkdir -p "$RKNPU_CAPTURE_DIR"
LD_PRELOAD=$PWD/rknpu_ldpreload_capture.so <your rknn inference command>
```

Then diff an INT4 capture against its INT8 baseline:

```sh
python3 ../rknpu_diff_offsets.py /tmp/rkcap/cap000.regcmd /tmp/rkcap/cap001.regcmd
```

and decode the register writes per the checklist in the RE doc §5c — in
particular: is `0x1100` (DCOMP_CTRL) written at all, what is `0x100C`
(precision), and how does `0x1030` (weight_bytes) compare to the INT8 baseline.

## Validate the correlation once

The shim assumes `task.regcmd_addr` equals the `dma_addr` from `MEM_CREATE`
(true when the IOVA the NPU sees is that dma_addr). On a new board, validate
once by capturing the same submit with both this shim and the kprobe path and
confirming the `.regcmd` bytes match. If a task logs `resolved=0` in its
`.meta`, the correlation assumption doesn't hold on your kernel — fall back to
the kprobe path and note it in the RE doc.
