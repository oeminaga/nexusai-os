# Running NexusAI OS under KVM on aarch64 hardware

> Note (2026-12-13): since 2026-08-23 the default pack that `make run-llm`
> stages is Qwen2.5-1.5B-Instruct (`LLM_REAL_FLAT_PACK` in the Makefile), not
> TinyLlama. The TinyLlama rates on this page are estimates from before that
> change and were not re-measured; a 1.5B model is slower. The QEMU memory
> default for these runs is `RUN_LLM_MEM` (10240 MiB) and the image size is
> `RUN_LLM_IMG_SIZE` (16G), so the `-m 4096` and "~1 GB" figures below are
> also from the TinyLlama setup.

The TinyLlama 1.1B model that ships with `make run-llm` runs at roughly
**0.07 tok/s under TCG** on macOS — about 14 seconds per token.  TCG
emulates every NEON FMA serially in userspace, and even with the
cross-core worker pool the host CPU only ever runs one guest vCPU
instruction at a time.

KVM on aarch64 hardware bypasses TCG entirely: the guest's NEON
instructions execute directly on the host's SIMD units.  Expected
inference rates jump from ~0.07 tok/s to:

| Host                                   | Tokens/sec (TinyLlama 1.1B Q4) |
| -------------------------------------- | ------------------------------ |
| Raspberry Pi 5 (Cortex-A76 @ 2.4 GHz)  | ~3–5                           |
| Apple Silicon Asahi Linux (M1/M2/M3)   | ~15–25                         |
| AWS Graviton3 (c7g.xlarge, 4 vCPU)     | ~10–15                         |
| Ampere Altra Q80-30 (Oracle/Hetzner)   | ~12–20                         |

This is a **150–350×** speedup over TCG.  Native HVF on macOS would
deliver similar numbers but the kernel currently triggers a QEMU/HVF
ISV-assertion bug — see the comment block above `run-llm` in the [Makefile](../Makefile).

---

## Path A — Raspberry Pi 5

Cheapest reproducible aarch64 KVM host.  ~$80, runs Debian/Ubuntu out
of the box, KVM enabled in the stock kernel.

### 1. Provision the Pi

- Flash **Raspberry Pi OS 64-bit (Bookworm)** or **Ubuntu Server 24.04
  arm64** to a microSD with `rpi-imager`.  Both ship with `kvm.ko`
  built in.
- Boot, set hostname, attach to your network, enable SSH.
- Verify KVM is alive:

  ```sh
  sudo apt update && sudo apt install -y qemu-system-arm
  ls -la /dev/kvm                    # crw-rw---- 1 root kvm ...
  qemu-system-aarch64 --version      # >= 8.2 recommended
  sudo usermod -aG kvm $USER && newgrp kvm
  ```

### 2. Build the image on macOS, copy to the Pi

The disk image is host-arch agnostic — the kernel inside is aarch64
ELF, the disk is just a raw image with the encrypted FS + Q4 model.

On the macOS dev machine:

```sh
make prepare-run-llm-image
ls -lh .state/nexusai-llm-run.img    # ~1 GB
scp .state/nexusai-llm-run.img pi@raspberry-pi.local:/home/pi/
```

Also copy the kernel ELF (QEMU loads this directly via `-kernel`):

```sh
scp .state/run-llm-target/aarch64-unknown-none/release/nexusai \
    pi@raspberry-pi.local:/home/pi/nexusai-kernel
```

### 3. Launch on the Pi

You can either clone the repo on the Pi and run `make run-llm-kvm`, or
issue QEMU directly with the equivalent flags:

```sh
qemu-system-aarch64 \
  -M virt -accel kvm -cpu host \
  -smp 4 -m 4096 \
  -kernel ./nexusai-kernel \
  -drive if=none,file=./nexusai-llm-run.img,format=raw,id=vdisk0 \
  -device virtio-blk-pci,drive=vdisk0 \
  -device virtio-net-pci,netdev=net0 \
  -netdev user,id=net0,hostfwd=tcp::2222-:22 \
  -nographic
```

The Pi 5 has 4 cores; the kernel's worker pool will use 3 of them for
matvec/attention and reserve core 0 for the primary forward pass.

### 4. Talk to it

`-nographic` redirects the UART to your SSH terminal.  You'll see the
boot banner, then the `root@DigiCyst ~ %` prompt.  Try:

```
llm infer 32 "Why is the sky blue?"
```

Expect ~6–10 s for a 32-token answer instead of 7+ minutes under TCG.

---

## Path B — Apple Silicon Asahi Linux VM

Best raw performance per dollar if you already own an M1/M2/M3 Mac.

### 1. Install Asahi Linux

Follow https://asahilinux.org — the installer (`curl ... | sh`)
partitions a chunk of your APFS volume and installs Fedora Asahi Remix.
Allow ≥ 60 GB.  KVM is enabled in the Asahi kernel by default.

### 2. Verify KVM and install QEMU

Boot into Asahi.  In a terminal:

```sh
sudo dnf install -y qemu-system-aarch64
ls -la /dev/kvm                       # crw-rw---- 1 root kvm
sudo usermod -aG kvm $USER && newgrp kvm
```

### 3. Build natively in Asahi

The Mac dev workflow (`make prepare-run-llm-image`) works unchanged
inside Asahi — Cargo + LLVM target the same `aarch64-unknown-none`
triple from a Linux/aarch64 host.  Clone the repo, install rustup (it picks
up the toolchain pinned in `rust-toolchain.toml`), then:

```sh
make prepare-run-llm-image
make run-llm-kvm
```

The new `run-llm-kvm` target verifies the host is Linux/aarch64 with a
usable `/dev/kvm` and falls back to a friendly error otherwise.

### 4. Performance notes

Apple Silicon under Asahi gives the best aarch64-Linux performance
available today — expect ~15–25 tok/s on TinyLlama 1.1B.  The cores are
performance-asymmetric (P+E), but KVM honors `taskset` if you want to
pin the QEMU process to performance cores only:

```sh
taskset -c 0-3 make run-llm-kvm    # M1: cores 4-7 are P-cores; check `lstopo`
```

---

## Path C — Cloud (AWS Graviton, Oracle/Hetzner Ampere)

Zero hardware purchase, ready in 5 minutes.

### AWS Graviton3 (c7g.xlarge, 4 vCPU, 8 GB)

```sh
aws ec2 run-instances --image-id resolve:ssm:/aws/service/canonical/ubuntu/server/24.04/stable/current/arm64/hvm/ebs-gp3/ami-id \
  --instance-type c7g.xlarge --key-name your-key
ssh ubuntu@<public-ip>
sudo apt update && sudo apt install -y qemu-system-arm git build-essential
# install rustup, clone repo, follow steps from Path A step 3 onwards
```

Caveat: nested virtualization is not exposed, but `c7g` instances are
bare-metal-class so KVM works directly — `ls /dev/kvm` should succeed.

### Oracle Cloud Free Tier — Ampere A1 (4 OCPU, 24 GB, free forever)

The single best free option.  Provision an Ampere A1 instance with
Ubuntu 24.04 arm64; the rest is identical to AWS.

---

## Make-target reference

| Target              | Host requirement              | Speed                |
| ------------------- | ----------------------------- | -------------------- |
| `make run-llm`      | macOS (TCG)                   | ~0.07 tok/s          |
| `make run-llm-kvm`  | aarch64 Linux + `/dev/kvm`    | 3–25 tok/s (per HW)  |
| `make run-llm-real-hvf` | macOS HVF (TinyStories 20M only) | fast but tiny model |

The `run-llm-kvm` target reuses the same image-staging pipeline and
parameter contract as `run-llm` (`QEMU_SMP`, `QEMU_MEM`, etc.) — only
the accelerator and CPU model differ.

## Troubleshooting

**`/dev/kvm: permission denied`** — add yourself to the `kvm` group:
`sudo usermod -aG kvm $USER && newgrp kvm`.

**`KVM: failed to create VM`** — check that virtualization is enabled
in firmware (Pi: always on; cloud: most aarch64 instance types support
KVM, but check the instance documentation).

**Boot hangs after `nexusai: PSCI bring-up...`** — the kernel currently
expects PSCI 0.2.  Older firmware (some embedded boards) may need
`-machine virt,gic-version=3` or `-machine virt,secure=on`.  All
mainstream cloud / Pi setups work without overrides.

**Same `Assertion failed: (isv)` crash as HVF** — KVM on Linux has
`KVM_CAP_ARM_NISV_TO_USER` (kernel ≥ 5.7) which lets QEMU handle the
ISV=0 case in userspace.  This is the default on all modern distros and
the kernel's MMIO patterns work correctly under KVM.  If you do hit
this on an ancient kernel, upgrade the host kernel.
