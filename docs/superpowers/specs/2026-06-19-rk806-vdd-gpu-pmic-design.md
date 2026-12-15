# RK806 PMIC VDD_GPU enablement (Mali GPU M0 silicon-power) — design

- **Date:** 2026-06-19
- **Status:** Design approved; ready for implementation plan
- **Target:** RK3588 / Orange Pi 5B, booting via the project's own skeleton →
  resident BL31 → kernel (NOT U-Boot). Bare-metal AArch64 kernel.
- **Goal:** Make the Mali-G610 GPU actually power on on silicon by replacing the
  no-op `enable_vdd_gpu()` stub with a real **RK806-over-SPI2 driver** that enables
  the **VDD_GPU rail (RK806 DCDC-REG1)** at a safe voltage before the GPU power
  domain is switched on. This is **sub-project 1 of the "make HW GPU real" effort**
  (M0 silicon-power); it is the hard prerequisite for everything downstream.

---

## 1. Motivation (on-silicon evidence + reference facts)

On real hardware the Mali M0 compute self-test runs the power/clock sequence
without wedging, but `power::soft_reset` **times out** — the GPU does not respond
because its power rail is not up. Root cause: `cru_rk3588::enable_vdd_gpu()` is a
**no-op stub** (`// TODO: call PMIC ... assume PMIC reset default leaves VDD_GPU
on`). In a normal Rockchip boot, U-Boot's RK806 driver programs VDD_GPU on; our
skeleton boot has no U-Boot and never touches the PMIC, so the rail sits at the
RK806 power-on default (off / wrong voltage).

Authoritative facts (studied, not guessed):
- **Orange Pi 5B DTS** (`.state/tmp/rk3588s-orangepi-5b.dts`): the RK806 PMIC is on
  **SPI** — `vdd_gpu_s0 = "/spi@feb20000/pmic@0/regulators/dcdc-reg1"`. So VDD_GPU
  is **RK806 DCDC-REG1**, PMIC on **SPI2 @ `0xFEB2_0000`** (`rockchip,rk3588-spi`,
  CS0, `spi-max-frequency = 1 MHz`). The stub's "I²C" comment is WRONG.
- **DTS regulator constraints** for `dcdc-reg1`/`vdd_gpu_s0`: `regulator-boot-on`,
  **min 0.55 V (0x86470 µV), max 0.95 V (0xe7ef0 µV)**, enable-ramp-delay 400 µs
  (0x190), ramp-delay 12500 µV/µs.
- **GPU node** `gpu@fb000000` (`arm,mali-valhall-csf`) draws `mali-supply` from
  that regulator.
- **RK806 SPI protocol** (mainline `drivers/mfd/rk8xx-spi.c` + `include/linux/mfd/
  rk808.h`): 16-bit register address, **little-endian (low byte first)**, CRC
  disabled. `RK806_CMD_WRITE = BIT(7) = 0x80`, `RK806_CMD_READ = 0`,
  `RK806_CMD_CRC_DIS = 0`, `RK806_CMD_LEN_MSK = 0x0f` (length field = bytes − 1).
- **RK806 registers** (`rk808.h` + `drivers/regulator/rk808-regulator.c`):
  `RK806_POWER_EN0 = 0x00` (DCDC1 enable), `RK806_BUCK1_ON_VSEL = 0x1A` (mask 0xff),
  buck linear range 1 = base 500000 µV, sel 0..159, step 6250 µV; DCDC1 enable =
  `ENABLE_MASK(0) = BIT(0) | BIT(4) = 0x11` written to `POWER_EN0` (high nibble is a
  per-bit write-mask).
- The kernel already has a Rockchip DW-style SPI master driver (`spi_flash.rs`,
  CTRLR0/CTRLR1/TMOD/DFS) bound to SPI0; the same register layout applies to SPI2
  by changing the base. No RK806 driver and no PMIC-bus SPI driver exist yet.

---

## 2. Approach — kernel-side RK806/SPI2 driver, fail-closed

Chosen over (a) doing it in the EL3 skeleton (couples GPU power to the bootloader;
the GPU is a kernel concern; harder to host-test) and (b) an inline un-structured
register poke in `enable_vdd_gpu` (un-testable, un-reusable, violates the project's
"study + structured driver" rule). The driver is kernel-side, structured, with the
pure protocol/voltage logic host-tested and the MMIO hardware-gated.

**Four thin layers (each one clear responsibility):**

### 2.1 SPI2 controller bring-up + blocking transfer
Ungate `clk_spi2` + `pclk_spi2` (CRU @ `0xFD7C_0000`, CLKGATE pattern at offset
`0x0800`) and set the SPI2 pinmux, then a minimal **blocking 8-bit full-duplex
transfer** on the controller @ `0xFEB2_0000`. Reuse the `spi_flash.rs` controller
sequence (CTRLR0 = standard-frame / 8-bit DFS / SPI mode 0, ENR enable, TXD/RXD
FIFO, SR busy-poll) by factoring the low-level transfer into a shared helper that
takes a `spi_base` and a CS index, so both the flash driver and the RK806 driver
use one tested implementation. CS0, ≤1 MHz (set the SPI baud divider from the SPI2
source clock so SCLK ≤ 1 MHz). Bounded busy-poll with timeout → `Err`.
- The exact `clk_spi2`/`pclk_spi2` CLKGATE register+bit and the SPI2 pinmux
  (GRF/BUS_IOC) values are **HARDWARE/CONFIRM anchors** (pin from the RK3588 TRM in
  the plan; verify on silicon — same convention as the mali/rknpu drivers). The
  bring-up MUST be idempotent (safe if BL31/rkbin already left SPI2 clocked).

### 2.2 `rk806.rs` register map (SPI regmap)
- `write_reg(reg: u16, val: u8)` → put `[0x80, reg as u8, (reg >> 8) as u8, val]`
  on the wire (cmd = `RK806_CMD_WRITE | (1 − 1)` = `0x80`; address little-endian).
- `read_reg(reg: u16) -> u8` → put `[0x00, reg as u8, (reg >> 8) as u8]`, then read
  1 byte (cmd = `RK806_CMD_READ | (1 − 1)` = `0x00`).
- Pure frame builders (`rk806_write_frame`, `rk806_read_cmd`) are separate, total,
  host-testable functions; the methods just drive them over layer 2.1.

### 2.3 VDD_GPU regulator op
- `vdd_gpu_uv_to_vsel(uv: u32) -> Option<u8>`: range-1 linear encode
  `vsel = (uv − 500_000) / 6_250`, accepting only `0.55 V..=0.95 V`
  (vsel 8..=72) — out of range → `None` (fail-closed; never program a wild vsel).
- `enable_vdd_gpu_rail()`:
  1. SPI2 init (2.1).
  2. `write_reg(RK806_BUCK1_ON_VSEL=0x1A, vsel)` for the chosen nominal.
  3. `write_reg(RK806_POWER_EN0=0x00, 0x11)` to enable DCDC1.
  4. wait the 400 µs enable-ramp.
  5. **readback verify**: `read_reg(0x1A) == vsel` and DCDC1 reads enabled →
     `Ok`, else `Err`.
- **Nominal voltage:** **0.8 V (vsel 48)** — comfortably inside the DTS 0.55–0.95 V
  window with margin for the GPU clock the mali bring-up programs. Marked a
  CONFIRM/tune anchor in the plan: cross-check against the GPU frequency set in
  `mali::power` and the mainline RK3588 GPU OPP table; lower to save power or raise
  if the self-test under-volts.

### 2.4 Wiring
`cru_rk3588::enable_vdd_gpu()` (today a no-op) calls `rk806::enable_vdd_gpu_rail()`
and returns its result. It already runs **before** `power_on_pd_gpu` per the
RK3588 "VDD_GPU before PD power-on" documented trap (`power.rs:78`). Propagate
failure so `mali::power::soft_reset`'s caller maps it to `MaliError::PowerTimeout`.

---

## 3. Failure stance

Fail-closed at every layer: SPI timeout, vsel-out-of-range, or readback mismatch →
return `Err`; the GPU stays disabled and the GUI keeps its software GLES path
(no regression — software OpenGL is unaffected). Emit one concise UART line on
failure (`mali: VDD_GPU enable failed (<reason>)`) so the on-silicon integration
test is diagnosable. The driver MUST NOT panic.

---

## 4. Testing & DoD

- **Host-testable (`cargo test-host`)** — the pure logic, mounted via `#[path]`:
  - `rk806_write_frame(reg, val)` byte sequence (`0x80`, LE address, data).
  - `rk806_read_cmd(reg)` byte sequence (`0x00`, LE address).
  - `vdd_gpu_uv_to_vsel`: 0.8 V → 48, 0.55 V → 8, 0.95 V → 72, and `None` outside
    0.55–0.95 V.
  - `POWER_EN0` DCDC1 enable value = `0x11`.
- **Build gates:** `cargo check` (default) and `cargo check --features mali-csf`
  and `--features soc-rk3588` all build; `cargo test-host` green.
- **On-device DoD (Orange Pi 5B, `mali-csf` build):** with VDD_GPU programmed,
  re-run the M0 compute self-test; **success = `power::soft_reset` no longer times
  out** (the GPU acknowledges reset). This is the integration test; it may surface
  further PD-domain / clock / CSF-firmware issues, which are **separate follow-up
  sub-projects**, not failures of this one. Readback verification of DCDC1
  on/voltage over SPI is the in-driver success signal even before reset succeeds.

The HW/CONFIRM anchors (SPI2 CLKGATE bit, SPI2 pinmux, nominal voltage) are
validated by this on-device boot; everything is HARDWARE-UNVERIFIED until then.

---

## 5. Risks

1. **VDD_GPU may not be the only blocker.** soft-reset could still time out due to
   PD_GPU domain, clocks, or the reset sequence. Accepted: VDD_GPU is a hard
   prerequisite regardless; the M0 self-test (DoD §4) tells us what's next.
2. **SPI2 CLKGATE/pinmux anchors** are TRM values verified only on silicon; a wrong
   bit means SPI never clocks (readback fails → fail-closed, diagnosable).
3. **RK806 reset-default vsel/enable** for DCDC1 unknown; we always set both
   explicitly, so we don't depend on the default.
4. **Voltage choice** (0.8 V) is conservative; if the mali bring-up clocks the GPU
   high, it may need raising (tune anchor).
5. HARDWARE-UNVERIFIED until booted on the 5B (like all RK3588 bring-up here).

---

## 6. Scope boundaries

**In scope:** SPI2 controller bring-up (clocks/pinmux/blocking transfer, shared
with `spi_flash.rs`); `rk806.rs` SPI regmap; VDD_GPU (DCDC1) voltage-set + enable +
readback; wiring into `enable_vdd_gpu()`; host tests for the pure protocol/voltage
logic; on-device M0 self-test integration check.

**Explicitly OUT of scope:**
- **M1 pixel/fragment rendering — NOT in this effort at all** (per user decision).
- M2 2D-GL backend; GUI GLES → Mali wiring; GPU DVFS / OPP switching.
- Programming any RK806 rail other than DCDC1 (VDD_GPU); RK806 IRQ / GPIO / RTC.
- Fixing any PD-domain / clock / CSF-firmware issue the M0 self-test may surface
  after VDD_GPU is up (separate follow-up).

---

## 7. References (studied, cited)

- Orange Pi 5B DTS: `.state/tmp/rk3588s-orangepi-5b.dts` (spi@feb20000, pmic@0
  rk806, dcdc-reg1 = vdd_gpu_s0, gpu@fb000000).
- RK806 SPI protocol: mainline `drivers/mfd/rk8xx-spi.c`,
  `include/linux/mfd/rk808.h` (CMD_WRITE=0x80, CMD_READ=0, CRC_DIS, LEN_MSK=0x0f,
  16-bit LE address).
- RK806 regulators: mainline `drivers/regulator/rk808-regulator.c`
  (`rk806_buck_voltage_ranges`: 500000/0..159/6250; `POWER_EN0`; `ENABLE_MASK(0)`
  = 0x11; `BUCK1_ON_VSEL` = 0x1A, mask 0xff). LWN RK806 series
  (lwn.net/Articles/921504).
- Existing in-tree SPI master: `src/drivers/spi_flash.rs` (Rockchip DW controller
  register layout, reusable for SPI2).
- Existing power sequence: `src/drivers/mali/power.rs` (VDD-before-PD trap),
  `src/drivers/cru_rk3588.rs` (`enable_vdd_gpu` stub, CLKGATE helper pattern).

---

## 8. Definition of Done

Host tests green for the RK806 SPI frame builders, the µV→vsel encoder, and the
DCDC1 enable value; both `mali-csf` and default configs build; and on the Orange
Pi 5B the M0 compute self-test no longer fails at `soft_reset` (the GPU powers and
acknowledges reset), with DCDC1 readback confirming VDD_GPU on at the set voltage.
That unblocks the downstream GPU sub-projects (M2 2D-GL backend → GUI), the path to
an actually GPU-accelerated GUI.
