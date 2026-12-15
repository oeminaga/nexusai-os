# Flash Tooling Smoke Tests

## Purpose
This document defines the CI-safe smoke tests for NexusAI board flashing tooling.

The goal is to verify that packaging, preflight checks, sync behavior, firmware gating, and manifest generation all work without requiring physical hardware.

## Command
Run the full smoke test suite with:

```bash
make test-flash-tools
```

This target runs entirely in a temporary directory and removes all test artifacts on exit.

## What The Target Validates
The target performs these checks:

1. Orange Pi AI Station package check
- Builds a staged Orange Pi bundle from a fake `kernel.bin`.
- Verifies required files exist in staging (`kernel.bin`, `boot.cmd`).

2. Orange Pi 5 Ultra package check
- Builds a staged Orange Pi 5 Ultra bundle from a fake `kernel.bin`.
- Verifies required files exist in staging and that the RK3588 load address is present.

3. Arduino Ventuno Q package check
- Builds a staged Ventuno Q bundle from a fake `kernel.bin`.
- Verifies required files exist in staging and that the generic U-Boot load address is present.

4. TI AM62x package check
- Builds a staged TI AM62x bundle from a fake `kernel.bin`.
- Verifies required files exist in staging and that the generic U-Boot load address is present.

5. Raspberry Pi package check
- Builds a staged Raspberry Pi bundle from a fake `kernel.bin`.
- Verifies required files exist in staging (`kernel8.img`, `config.txt`).

6. Orange Pi preflight check (`--verify-only`)
- Runs preflight against a temporary mount path.
- Confirms verify-only mode is active and no files are written.

7. Raspberry Pi preflight check (`--verify-only`)
- Runs preflight against a temporary mount path.
- Confirms verify-only mode is active and no files are written.

8. TI AM62x preflight check (`--verify-only`)
- Runs preflight against a temporary mount path.
- Confirms verify-only mode is active and no files are written.

9. SD-card helper mounted-volume preflight
- Runs `scripts/prepare_sd_card.sh` in safe mounted-volume mode against a temporary mount path.
- Confirms verify-only mode is active and no files are written.

10. SD-card helper destructive format guard
- Confirms device-format mode fails without `--yes`.
- Confirms dry-run device-format mode plans the destructive operation when `--yes` is supplied.

11. Unified board media script
- Runs `scripts/prepare_board_media.sh` in mounted-volume verify-only mode.
- Confirms package-only dry-run expansion for the `edge` board group.
- Confirms destructive device-format dry-run delegates to the SD-card helper.
- Confirms help includes quick starts, explain mode documents mounted-volume behavior, and device listing dry-run shows the host discovery command.
- Confirms the interactive wizard path prints the guided banner and a plan summary.

12. GUI wizard command builder
- Runs `scripts/prepare_board_media_gui.py --self-test` without opening a display.
- Confirms GUI command preview delegates to `scripts/prepare_board_media.sh` with the selected board and destination.
- Confirms the packaged executable builder dry-run emits a PyInstaller command and the `NEXUSAI_MEDIA_REPO` runtime note.

13. Raspberry Pi firmware-completeness gate
- Runs preflight with `--require-rpi-firmware` and intentionally incomplete staging.
- Confirms the command fails as expected.

14. Real sync + audit artifact check
- Runs a real sync into a temporary mount directory.
- Confirms post-sync SHA-256 output is printed.
- Confirms a timestamped flash manifest is created.

## Expected Success Signals
A successful run includes output lines similar to:

```text
[PASS] OPI package: <path>
[PASS] OPI5 package: <path>
[PASS] Ventuno Q package: <path>
[PASS] TI AM62x package: <path>
[PASS] RPI package: <path>
[PASS] OPI preflight (verify-only)
[PASS] RPI preflight (verify-only)
[PASS] TI AM62x preflight (verify-only)
[PASS] SD-card helper mounted-volume preflight
[PASS] SD-card helper destructive format guard
[PASS] unified board media script
[PASS] GUI wizard command builder
[PASS] RPI firmware-completeness gate (rejected as expected, rc=1)
[PASS] OPI real sync
[PASS] flash manifest created (1 file(s))
[PASS] all test-flash-tools checks passed
```

## Failure Interpretation
Use these quick checks when a test fails:

- `FAIL: OPI kernel.bin missing` or `FAIL: OPI boot.cmd missing`
: Packaging logic for Orange Pi staging regressed.

- `FAIL: RPI kernel8.img missing` or `FAIL: RPI config.txt missing`
: Packaging logic for Raspberry Pi staging regressed.

- `FAIL: SD-card helper verify-only mode not triggered`
: SD-card helper is no longer forwarding safe mounted-volume preflight arguments correctly.

- `FAIL: SD-card helper allowed format without --yes`
: Destructive SD-card formatting guard regressed.

- `FAIL: SD-card helper dry-run did not plan device formatting`
: Device-format dry-run planning regressed.

- `FAIL: unified script verify-only mode not triggered`
: Unified wrapper is no longer forwarding mounted-volume verify-only arguments correctly.

- `FAIL: unified script package-only dry run missing edge boards`
: Unified wrapper board-group expansion regressed.

- `FAIL: unified script dry-run did not plan device formatting`
: Unified wrapper is no longer delegating device-format mode to the SD-card helper correctly.

- `FAIL: <board> verify-only mode not triggered`
: Preflight argument handling or verify-only logic regressed.

- `FAIL: <board> verify-only wrote files`
: Verify-only safety behavior regressed.

- `FAIL: firmware-completeness gate did not reject incomplete staging`
: Raspberry Pi firmware gate is no longer enforcing expected requirements.

- `FAIL: post-sync sha256 output missing`
: Post-sync audit output path regressed.

- `FAIL: flash manifest not created`
: Manifest write logic or manifest path handling regressed.

## Relationship To Hardware Validation
`make test-flash-tools` validates tooling behavior only.

It does not validate board boot behavior, firmware boot chains, UART output, or display handoff on real devices. Run the post-flash checklist in `docs/architecture/flashing-strategy.md` after writing to real media.

## CI Usage
This target is intended for CI and local pre-commit validation because it:

- Requires no mounted physical boot media
- Performs no raw block-device writes
- Cleans up after itself automatically

Recommended CI step:

```bash
make test-flash-tools
```
