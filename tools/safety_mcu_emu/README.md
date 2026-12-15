# safety_mcu_emu

Host emulator of the ICU monitor's safety microcontroller.

It is the real alarm core (`crates/nxsafe-core`) driven by the real vitals
simulator (`src/kernel/vitals_sim.rs`, mounted by `#[path]`). It contains no
alarm logic of its own. Kernel integration tests use it as the MCU on the other
end of the safety link.

```bash
make test-safety-mcu-emu

# Run it: frames over stdin/stdout, each prefixed with a little-endian u16 length.
cargo run --manifest-path tools/safety_mcu_emu/Cargo.toml --target "$(rustc -vV | sed -n 's/^host: //p')" -- \
  .agents/nexusai/medical/scenarios/desaturation.json tools/safety_mcu_emu/timelines/asystole.json
```

- **Scenario**: any medical GUI scenario under `.agents/nexusai/medical/scenarios/`.
- **Timeline** (optional): what a scenario cannot express, layered over it. Beats or
  breaths stopping, a driver technical condition, a probe coming off (`mute`), key
  presses. Format in `src/timeline.rs`; examples in `timelines/`.
- **Device key**: all zeros, or 64 hex digits in `NXSAFE_EMU_KEY`. The host end must
  use the same key.
- Annunciation changes (what the MCU would sound and light) go to stderr.

The emulator uses the generated signal table, so its catalog digest matches a host
built from the same tree. Its clinical values are the unsigned design values
(`CLINICAL_SIGNOFF` is false).
