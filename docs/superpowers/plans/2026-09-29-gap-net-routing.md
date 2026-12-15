# Real-LAN IPv4 Routing (NET) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Make every device-originated flow (DNS, NTP, OTA fetch, remote LLM, cloud, webhooks, `ping`) work on a real LAN such as the Orange Pi 5B's, by routing according to the DHCP lease or a persisted static configuration. Today everything goes to QEMU SLiRP's literal 10.0.2.2.

**Architecture:** Three new pure, host-mounted modules hold the logic: `net_route.rs` (IPv4 config model, on-link/off-link next hop, a 16-entry ARP cache that learns only solicited replies, link debounce), `dhcp_wire.rs` (RFC 2131/2132 parse/build and lease arithmetic) and `net_conf.rs` (the `/etc/net.conf` format). `tcp_window.rs` holds the peer-window arithmetic. `net.rs`, `dhcp.rs` and `dns.rs` become thin kernel wiring around them. The new `netcfg.rs` owns the policy: static config first, then DHCP, then a QEMU-only SLiRP fallback, plus link-event handling.

**Tech Stack:** Rust `no_std` (core + alloc), AArch64 bare metal, virtio-net (QEMU) and DWMAC GMAC1 + RTL8211F (RK3588), QEMU user-mode networking (libslirp), host unit tests in `tests/kernel_unit_tests.rs`, Makefile QEMU expect tests.

**Spec:** `docs/OS_GAP_REVIEW_2026-09-29.md`, findings networking-01, networking-03, networking-04, networking-13, networking-14, networking-25, networking-v01, storage-fs-ota-19 and reliability-resilience-v05. Also see top-15 gap #4, theme T4, Tier-1 item 1 and contradiction #3. The program roadmap is `docs/superpowers/plans/2026-09-29-gap-remediation-roadmap.md`.

## Global Constraints

- The kernel is `no_std` (core + alloc only). The new pure modules (`net_route.rs`, `net_conf.rs`, `dhcp_wire.rs`, `tcp_window.rs`) must not reference `crate::` at all: no clocks, no MMIO, no logging. Every time input is a caller-supplied millisecond or second value.
- `net_conf.rs` reaches the config model as `super::net_route`. The host test file therefore mounts both modules at the crate root under their real names (`mod net_route;` / `mod net_conf;`). The other pure modules mount as `kernel_<name>`.
- Keep platform code feature-gated. The QEMU SLiRP fallback address plan (10.0.2.15/24, gw 10.0.2.2, dns 10.0.2.3) may appear only in `src/kernel/netcfg.rs`, under `#[cfg(not(feature = "soc-rk3588"))]`. `net.rs` and `dns.rs` must never contain a 10.0.2.x literal, and source-guard tests enforce this.
- Do not add any RK3588 register, offset or bitfield. The link monitor reuses the existing TRM/mainline-cited `phy_link_info` and `apply_link_speed` in `src/drivers/net_gmac_rk3588.rs`. Its behaviour on silicon is **board-verify** (check B12).
- Keep the existing log line `nexusai: dhcp lease acquired` exactly as it is. `tools/medical_test_env/run_e2e.sh:140` waits for it.
- ARP must never learn from an unsolicited packet, and a `Reachable` entry must never change MAC except through a solicited refresh. This generalises the old "Important 10" gateway lock (`net.rs:1635-1640`) and must not regress.
- Nothing may ever be sent to the broadcast MAC as a stand-in for an unresolved unicast next hop. This keeps DNS "CRITICAL fix #6" (`dns.rs:1290-1297`) intact, and it now applies to TCP SYNs as well.
- Every configuration change made through `net config` emits `AuditAction::ConfigChange` (SOC2 CC8.1, ISO 27001 A.8.9) plus a `logging::log_security` line.
- `COMPLIANCE_*_CONTROLS.md` is generated. This plan changes no UCF control status, so it does not edit `docs/compliance/UCF_CONTROLS.yaml`. If a reviewer asks for a control to change, edit the YAML and run `python3 tools/compliance/ucf_export.py --emit`. Never hand-edit the generated files.
- Never enable the danger flags (`npu-high-dram-model-heap`, `smp-secondary-tasks`, `*-stub-blobs`).
- Run `cargo fmt` before every commit (CI enforces `cargo fmt --check`). Where rustfmt may wrap the text a source guard looks for, the guard compares whitespace-normalised source.
- Run cargo builds and tests one at a time (the disk is 96% full and `target/` lock contention is severe). Host tests use `cargo test --test kernel_unit_tests --target aarch64-apple-darwin <filter>`.
- Commit hygiene: never use `git add -A`, `git add .` or `git commit -a`. Stage only the paths each task lists. Other people's staged work lives in `src/main.rs`, `src/kernel/cli.rs`, `Makefile`, `tests/kernel_unit_tests.rs`, `HANDBOOK.md` and `README.md` (Task 0 decides how to handle it). Every commit message ends with the line `Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>`.
- Board time is scarce. Every board check lives in the single "Board verification batch" at the end. No task blocks on the board.
- Line numbers below come from the working tree on 2026-09-29. Always locate code by the quoted anchor text; the numbers are only hints.

## Review Focus

The five input classes or failure modes below are implied by the findings. No task's happy-path test would exercise them, so each one gets its own test in the task named:

1. **ARP poisoning of the pinned gateway.** An unsolicited reply, a gratuitous ARP, or an ARP *request* carrying the gateway's IP with a different MAC must not redirect egress. Test: `pinned_gateway_rejects_spoofed_mac_change` and `unsolicited_reply_is_not_cached` in Task 2.
2. **Hostile or malformed DHCP options.** This covers truncated option lengths, a router or DNS of 0.0.0.0 or 255.255.255.255, a wrong-length netmask, T1 ≥ T2, 1-second leases and infinite leases. Tests: `truncated_option_does_not_panic_and_keeps_earlier_options`, `unusable_router_and_dns_values_are_dropped` and `lease_times_defaults_and_sanitising` in Task 3, plus `validate_rejects_bad_configs` in Task 1.
3. **Destinations that must never be ARPed.** These are our own address, subnet and limited broadcast, loopback, multicast/reserved, off-link with no gateway, and the /31 and /32 edge cases. Tests: `special_destinations_have_no_route`, `broadcasts_are_not_arped`, `slash_32_sends_everything_to_gateway` and `slash_31_peer_is_on_link` in Task 1.
4. **The network changing mid-lease.** A renewal ACK may carry a new router or netmask. A NAK may arrive. The lease may expire with no server. Tests: `renewal_merge_keeps_what_the_ack_omits` in Task 3, `arp_action_for_changes` in Task 1, the `dhcp_state_machine_source_guard` in Task 5, and the `net dhcp renew` step of `make test-net-routing` in Task 9.
5. **Single-sample link flaps.** This is the lesson of the USB single-sample teardown bug. A lone PHY "down" sample must not flush ARP or trigger DHCP, and a BMSR-only sample (speed 0) must not reprogram the MAC. Tests: `link_monitor_debounces_single_sample_flaps` in Task 2 and `link_reprogram_only_on_real_mode_changes` in Task 8.

## Findings covered

| Finding | Severity | Status in current tree (verified 2026-09-29) | Closed by |
|---|---|---|---|
| networking-01 | blocker | **confirmed**. `src/kernel/net.rs:446` (`send_gratuitous_arp` ARPs `[10,0,2,2]`), `:1652` (`cache_arp_reply` accepts only 10.0.2.2), `:1762-1767` (`tcp_connect` uses `GW_MAC` or ARPs 10.0.2.2 and SYNs to broadcast), `:2012-2018` (`ping_send` gateway-only, "gap is documented rather than implemented"). `src/main.rs:3737-3763` logs `lease.router` and never installs it. `src/kernel/dns.rs:421,647-666,1299-1320` refuse to send without `net::gw_mac()`. `HANDBOOK.md:937` and `README.md:91` claim `ping` works on the 5B. | Tasks 4, 5, 9, 10 |
| networking-03 | medium | **confirmed**. No netmask (`net.rs:905-906` "we don't track a netmask"). A single ARP entry `GW_MAC` (`:1631-1640`). `arp_unlock_for_dhcp_renew` (`:1645`) has zero callers. `tcp_connect` sends everything through the gateway (`:1759-1767`). The verifier's correction still holds: `set_our_ip` (`:487-499`) clears the entry on an IP change, so only same-IP renewals keep a stale router MAC. | Tasks 1, 2, 4, 5 |
| networking-04 | medium | **confirmed** (partially in scope here). `net.rs:19-27` picks the NIC by cfg alias. `GmacNet::link_status` (`net_gmac_rk3588.rs:815-818`) has no caller. `apply_link_speed` runs only from probe (`:997`). The M.2 GbE scaffold is `net_m2_pcie_gbe.rs:268-275`. This plan closes the link monitor, speed re-apply and DHCP-on-link-up. The multi-interface abstraction goes to **NETSTK**; the M.2 GbE scaffold goes to **BOARD**. | Task 8 (+ handoffs) |
| networking-13 | medium | **confirmed, and wider than reported.** `dhcp.rs:249-262` parses only options 53/54/3/6/51 and throws away option 1, which it requests at `:115-123`. The QEMU static fallback on every board is at `main.rs:3761-3763`. There is no DAD, DECLINE or RELEASE, and no persisted static config. **New, found during verification:** renew/rebind (`dhcp.rs:480-507`) send the SELECTING/INIT-REBOOT form (ciaddr 0, option 50, option 54). That violates RFC 2131 §4.3.2 and Table 5 for RENEWING/REBINDING. DHCPNAK is also never recognised, because `wait_for_message` (`:273-318`) waits only for ACK. | Tasks 3, 4, 5, 6, 7 |
| networking-14 | medium | **confirmed, and wider than reported.** Google defaults are at `dns.rs:212-213`, and `set_nameserver` replaces only the primary (`:316-320`). There are also Wi-Fi/cellular/SLiRP fallbacks (`:381-418`). The docs contradict the code: `SECURITY.md:90`, `README.md:911`, `https_client.rs:447`. **New:** (a) `set_nameserver` is a silent no-op at boot. `dns::init()` is never called (it happens lazily inside `resolve`, `:343-345`), so `state()` is `None` when `main.rs:3741` installs the DHCP resolver. Every boot therefore used 8.8.8.8. (b) `poll_udp_response` drops any reply whose source port is not 53 (`dns.rs:1478`), and NTP reuses it (`ntp.rs:261`). SNTP replies from port 123 were therefore discarded on any non-SLiRP network. DoT, DNSSEC and TCP fallback go to **EGRESS** (see Open decisions). | Task 10 |
| networking-25 | medium | **confirmed**. `client_send` carries the "caller MUST retry" doc and a TODO to make it `#[must_use]` (`net.rs:1836-1866`). The return value is ignored at `grpc_client.rs:251,272,300,356,497,518,546,626`, `miot.rs:873,905,927,960`, `weather.rs:544`, `ota_doorbell.rs:503` and `syscall.rs:1797`, where `sys_net_tcp_send` returns `buf_len` regardless. | Task 12 |
| networking-v01 | medium | **confirmed**. `handle_tcp` never reads `tcp[14..16]` (`net.rs:1100-1105`). `flush_tx` pushes the whole unsent buffer (`:1391-1418`). A zero-window peer goes through `rto_poll` to an abort (`:1496-1521`, `:626-641`). The peer-window and zero-window probe are closed here. Congestion window, MSS and window scale stay with **NETSTK** (networking-05). | Task 13 |
| storage-fs-ota-19 | medium | **confirmed**. `cloud_storage.rs:617` reads `let dst_ip: [u8; 4] = [8, 8, 8, 8];` in `put_object`, while `fetch_object` resolves the host (`:486`). This plan fixes the resolve. TLS chain gating before PHI upload and credential persistence go to **EGRESS**. | Task 11 (+ handoff) |
| reliability-resilience-v05 | low | **confirmed**. On expiry with a failed re-acquire the client keeps the stale address (`dhcp.rs:592-610`: "keeping last address"). This plan makes the client relinquish per RFC 2131 §4.4.5 and documents the behaviour. The risk-register entry goes to **COMPLY**. | Tasks 5, 14 |

## Contracts

### Produced: C-NET (owner NET)

The contract is kept by name. Two adaptations: (1) `Ipv4Config` and `ConfigSource` are *defined* in the pure `src/kernel/net_route.rs` and *re-exported* from `net.rs`, so consumers still write `net::Ipv4Config`. (2) `resolve_mac` takes a **next-hop** address, as the sketch implied. Consumers that hold a *destination* call `resolve_dst_mac_blocking`.

```rust
// src/kernel/net_route.rs — pure, host-mounted
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Ipv4Config {
    pub addr: [u8; 4],
    pub netmask: [u8; 4],
    pub gateway: Option<[u8; 4]>,
    pub dns: [Option<[u8; 4]>; 2],
}
impl Ipv4Config {
    pub const UNSET: Ipv4Config;                    // addr 0.0.0.0, no gateway, no DNS
    pub fn is_configured(&self) -> bool;
    pub fn prefix_len(&self) -> Option<u8>;         // None for a non-contiguous mask
}
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ConfigSource { None, Dhcp, Static, QemuFallback }
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NextHop { Direct([u8; 4]), Gateway([u8; 4]), Broadcast, NoRoute }
pub fn next_hop(cfg: &Ipv4Config, dst: [u8; 4]) -> NextHop;
pub fn validate(cfg: &Ipv4Config) -> Result<(), ConfigError>;
pub fn describe(cfg: &Ipv4Config, src: ConfigSource) -> alloc::string::String;

// src/kernel/net.rs — kernel wiring
pub use crate::kernel::net_route::{ConfigSource, Ipv4Config};
pub fn ipv4_config() -> Ipv4Config;
pub fn ipv4_config_source() -> ConfigSource;
pub fn set_ipv4_config(cfg: Ipv4Config, src: ConfigSource) -> bool;
pub fn next_hop(dst: [u8; 4]) -> Option<[u8; 4]>;          // None = broadcast or no route
pub fn resolve_mac(next_hop_ip: [u8; 4]) -> Option<[u8; 6]>; // cache hit, or sends ARP and returns None
pub fn resolve_dst_mac_blocking(dst: [u8; 4], timeout_ms: u64) -> Option<[u8; 6]>;
pub fn cached_mac(ip: [u8; 4]) -> Option<[u8; 6]>;          // no side effects
pub fn gw_mac() -> Option<[u8; 6]>;                           // compat wrapper
pub fn link_is_up() -> bool;
pub fn client_send_all(slot: usize, data: &[u8], timeout_ms: u64) -> Result<(), SendError>;
pub const CLIENT_SEND_TIMEOUT_MS: u64 = 10_000;

// src/kernel/dhcp.rs — extra, for TIME
pub fn ntp_servers() -> [Option<[u8; 4]>; 2];              // DHCP option 42 of the bound lease
```

Host-mountable part: everything in `net_route.rs`, `dhcp_wire.rs`, `net_conf.rs` and `tcp_window.rs`.

### Consumed

- **C-SVC (owner SVC).** `netcfg::poll()` replaces `dhcp::poll()` in `task_service_io` (`src/main.rs:554`). When SVC introduces `service_pump(origin)`, `netcfg::poll()` must be one of its pumped calls. NET does not implement the pump. The blocking DHCP and ARP waits stay bounded, as documented in each task, and turning them into state machines is SVC's networking-17.
- **Not consumed: C-TIME.** ARP ageing, link polling and DHCP timers need only relative time, which comes from the arch counter (`net::now_ms()` is private). TIME may later swap in `wallclock::monotonic_ms()`. **Not consumed: C-SIGNEDCONF.** `/etc/net.conf` is unsigned but audited (see Open decisions).

## File Structure

| Path | Action | Single responsibility |
|---|---|---|
| `src/kernel/net_route.rs` | Create | Pure L3 model: `Ipv4Config`, validation, next-hop decision, ARP neighbour cache, RFC 5227 conflict predicate, ARP frame builder, link debounce, operator-facing formatting |
| `src/kernel/dhcp_wire.rs` | Create | Pure DHCPv4 wire format: parse replies (options 1/3/6/42/51/53/54/58/59), build DISCOVER/REQUEST/DECLINE/RELEASE per RFC 2131 Table 5, Ethernet/IPv4/UDP framing, lease timers, selecting backoff |
| `src/kernel/net_conf.rs` | Create | Pure `/etc/net.conf` encode/decode and `net config static` argument parsing |
| `src/kernel/tcp_window.rs` | Create | Pure TCP send-window arithmetic: sequence compare, RFC 9293 window-update rule, send budget with zero-window probe |
| `src/kernel/netcfg.rs` | Create | Kernel IPv4 policy: boot bring-up (static, then DHCP, then QEMU fallback), `net config` apply/persist/audit, link-event handling, the periodic poll |
| `src/kernel/mod.rs` | Modify (lines 39, 140-142) | Declare the five new modules |
| `src/kernel/net.rs` | Modify | Data-path wiring: config state, next hop, ARP cache, DAD, link poll, TCP peer window, `client_send_all` |
| `src/kernel/dhcp.rs` | Rewrite | DHCP client exchanges and state machine (Stopped/Selecting/Bound), lease install |
| `src/kernel/dns.rs` | Modify | Resolvers from `Ipv4Config`, next-hop MAC resolution, strict reply source checks, no public fallback |
| `src/kernel/ntp.rs` | Modify (line 261 only) | Pass the SNTP source port to `poll_udp_response` |
| `src/drivers/net_gmac_rk3588.rs` | Modify | `link_needs_reprogram` (pure) and `GmacNet::poll_link` |
| `src/drivers/net_virtio.rs` | Modify | `VirtioNet::poll_link` (always up; STATUS feature not negotiated) |
| `src/main.rs` | Modify (3711-3763, 3788-3790, 552-554) | Boot calls `netcfg::boot_bring_up`; the service loop calls `netcfg::poll` |
| `src/kernel/cli.rs` | Modify | `net status` ipv4/link/dhcp lines, `net arp [flush]`, `net config …`, `net dhcp [renew]`, `ping` error mapping, `net-reach` slot close, delegation tiers |
| `src/kernel/cloud_storage.rs` | Modify (line 617) | `put_object` resolves the provider host |
| `src/kernel/grpc_client.rs`, `miot.rs`, `weather.rs`, `ota_doorbell.rs`, `syscall.rs` | Modify | Switch to `client_send_all`; the syscall reports the number of bytes actually accepted |
| `src/kernel/https_client.rs` | Modify (lines 445-448) | Correct the "DNS not implemented" comment |
| `tests/kernel_unit_tests.rs` | Modify | Mount the pure modules; add routing, ARP, DHCP, config and window tests plus the source guards |
| `Makefile` | Modify (after `test-ota-delivery`, around line 3856) | New `test-net-routing` QEMU expect test |
| `SECURITY.md`, `README.md`, `HANDBOOK.md` | Modify | Remove the "no DNS" claim, document routing, static config, DHCP expiry behaviour and the new CLI verbs |

---

### Task 0: Pre-flight — isolate from in-flight work and record a baseline

**Files:** none modified.
**Interfaces:** none.

- [ ] **Step 1: Check whether the shared files still carry other people's uncommitted work.**

```bash
cd /path/to/nexusai-os
git status --short -- src/main.rs src/kernel/cli.rs Makefile tests/kernel_unit_tests.rs HANDBOOK.md README.md
```

If this prints nothing, work in `/path/to/nexusai-os` directly and skip to Step 3. If it prints any line (on 2026-09-29 all six files show `M `), do **not** commit those files from the root tree, because the commit would sweep in someone else's hunks. Ask the owner either to commit that work first (preferred), or to approve Step 2.

- [ ] **Step 2 (only with owner approval): work in an external worktree that shares the build cache.**

```bash
git -C /path/to/nexusai-os worktree add -b gap/net-routing /path/to/OS-net-routing HEAD
cd /path/to/OS-net-routing
git submodule update --init --reference /path/to/nexusai-os/third_party/micropython third_party/micropython
export CARGO_TARGET_DIR=/path/to/nexusai-os/target   # do NOT create a second target/ — the disk is 96% full
```

The worktree lives *outside* the repo, so AGENTS.md's "never edit `.worktrees/`" rule is not affected. All later paths are relative to whichever tree you chose.

- [ ] **Step 3: Record the baseline for the GMAC host tests, which already exist.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_gmac_rk3588_tests`
Expected: `test result: ok.` with every `net_gmac_rk3588_tests::*` test passing. If anything fails before you have changed anything, stop and report. Do not build on a red baseline.

---

### Task 1: Pure IPv4 config model and next-hop decision (`net_route.rs`, part 1)

**Files:**
- Create: `src/kernel/net_route.rs`
- Modify: `src/kernel/mod.rs:140-142` (add `pub mod net_route;` after `pub mod net;`)
- Test: `tests/kernel_unit_tests.rs` (mount after the `sd_math_under_test` mount at lines 29-31; append the test module at end of file)

**Interfaces:**
- Consumes: nothing.
- Produces: `Ipv4Config`, `ConfigSource`, `NextHop`, `ConfigError`, `ArpAction`, `prefix_from_mask`, `mask_from_prefix`, `same_subnet`, `subnet_broadcast`, `next_hop`, `validate`, `arp_action_for_change`, `format_ipv4`, `describe_addressing`, `describe`.

- [ ] **Step 1: Write the failing tests.**

Mount the module near the top of `tests/kernel_unit_tests.rs`, right after `mod sd_math_under_test;`:

```rust
// ── IPv4 L3 (gap review 2026-09-29 NET) ─────────────────────────────────────
// `net_route` / `net_conf` are mounted at the crate root under their REAL
// names: net_conf.rs reaches the config model as `super::net_route` (in the
// kernel `super` is `crate::kernel`; here it is this test crate's root).
#[allow(dead_code)]
#[path = "../src/kernel/net_route.rs"]
mod net_route;
```

Append at the end of the file:

```rust
mod net_route_tests {
    use super::net_route::*;

    fn cfg(addr: [u8; 4], prefix: u8, gw: Option<[u8; 4]>) -> Ipv4Config {
        Ipv4Config {
            addr,
            netmask: mask_from_prefix(prefix).unwrap(),
            gateway: gw,
            dns: [None, None],
        }
    }

    #[test]
    fn mask_prefix_round_trip() {
        for p in 0..=32u8 {
            assert_eq!(prefix_from_mask(mask_from_prefix(p).unwrap()), Some(p), "prefix {p}");
        }
        assert_eq!(mask_from_prefix(33), None);
    }

    #[test]
    fn non_contiguous_mask_rejected() {
        assert_eq!(prefix_from_mask([255, 0, 255, 0]), None);
        assert_eq!(prefix_from_mask([255, 255, 255, 1]), None);
    }

    #[test]
    fn on_link_destination_is_direct() {
        let c = cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 1]));
        assert_eq!(next_hop(&c, [192, 168, 1, 77]), NextHop::Direct([192, 168, 1, 77]));
    }

    #[test]
    fn off_link_destination_goes_via_gateway() {
        let c = cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 1]));
        assert_eq!(next_hop(&c, [8, 8, 8, 8]), NextHop::Gateway([192, 168, 1, 1]));
    }

    #[test]
    fn gateway_itself_is_direct() {
        let c = cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 1]));
        assert_eq!(next_hop(&c, [192, 168, 1, 1]), NextHop::Direct([192, 168, 1, 1]));
    }

    #[test]
    fn off_link_without_gateway_has_no_route() {
        let c = cfg([192, 168, 1, 50], 24, None);
        assert_eq!(next_hop(&c, [8, 8, 8, 8]), NextHop::NoRoute);
    }

    #[test]
    fn broadcasts_are_not_arped() {
        let c = cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 1]));
        assert_eq!(next_hop(&c, [255, 255, 255, 255]), NextHop::Broadcast);
        assert_eq!(next_hop(&c, [192, 168, 1, 255]), NextHop::Broadcast);
    }

    #[test]
    fn special_destinations_have_no_route() {
        let c = cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 1]));
        for dst in [
            [192, 168, 1, 50], // ourselves (no loopback interface)
            [0, 0, 0, 0],
            [127, 0, 0, 1],
            [224, 0, 0, 251], // multicast: no IGMP / multicast support
            [240, 0, 0, 1],   // reserved
        ] {
            assert_eq!(next_hop(&c, dst), NextHop::NoRoute, "{dst:?}");
        }
    }

    #[test]
    fn unconfigured_interface_routes_nothing() {
        assert_eq!(next_hop(&Ipv4Config::UNSET, [8, 8, 8, 8]), NextHop::NoRoute);
        assert_eq!(next_hop(&Ipv4Config::UNSET, [255, 255, 255, 255]), NextHop::Broadcast);
    }

    #[test]
    fn slash_32_sends_everything_to_gateway() {
        let c = cfg([100, 64, 5, 9], 32, Some([100, 64, 0, 1]));
        assert_eq!(next_hop(&c, [100, 64, 5, 10]), NextHop::Gateway([100, 64, 0, 1]));
        assert!(validate(&c).is_ok(), "/32 with an off-subnet gateway is legal (RFC 3021-style links)");
    }

    #[test]
    fn slash_31_peer_is_on_link() {
        let c = cfg([10, 0, 0, 0], 31, None);
        assert_eq!(next_hop(&c, [10, 0, 0, 1]), NextHop::Direct([10, 0, 0, 1]));
        assert!(validate(&c).is_ok(), "/31 has no network/broadcast address (RFC 3021)");
    }

    #[test]
    fn qemu_slirp_plan_still_routes() {
        let c = cfg([10, 0, 2, 15], 24, Some([10, 0, 2, 2]));
        assert_eq!(next_hop(&c, [10, 0, 2, 2]), NextHop::Direct([10, 0, 2, 2]));
        assert_eq!(next_hop(&c, [10, 0, 2, 3]), NextHop::Direct([10, 0, 2, 3]));
        assert_eq!(next_hop(&c, [93, 184, 216, 34]), NextHop::Gateway([10, 0, 2, 2]));
    }

    #[test]
    fn validate_accepts_typical_lan() {
        let mut c = cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 1]));
        c.dns = [Some([192, 168, 1, 1]), Some([9, 9, 9, 9])];
        assert_eq!(validate(&c), Ok(()));
    }

    #[test]
    fn validate_rejects_bad_configs() {
        let gw = Some([192, 168, 1, 1]);
        assert_eq!(validate(&Ipv4Config::UNSET), Err(ConfigError::Unconfigured));
        assert_eq!(validate(&cfg([192, 168, 1, 0], 24, gw)), Err(ConfigError::NetworkOrBroadcastAddress));
        assert_eq!(validate(&cfg([192, 168, 1, 255], 24, gw)), Err(ConfigError::NetworkOrBroadcastAddress));
        let mut bad_mask = cfg([192, 168, 1, 50], 24, gw);
        bad_mask.netmask = [255, 0, 255, 0];
        assert_eq!(validate(&bad_mask), Err(ConfigError::BadNetmask));
        assert_eq!(validate(&cfg([192, 168, 1, 50], 0, None)), Err(ConfigError::BadNetmask));
        assert_eq!(validate(&cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 50]))), Err(ConfigError::GatewayIsSelf));
        assert_eq!(validate(&cfg([192, 168, 1, 50], 24, Some([192, 168, 2, 1]))), Err(ConfigError::GatewayOffLink));
        assert_eq!(validate(&cfg([192, 168, 1, 50], 24, Some([255, 255, 255, 255]))), Err(ConfigError::SpecialGateway));
        assert_eq!(validate(&cfg([127, 0, 0, 1], 8, None)), Err(ConfigError::SpecialAddress));
        let mut bad_dns = cfg([192, 168, 1, 50], 24, gw);
        bad_dns.dns = [Some([224, 0, 0, 1]), None];
        assert_eq!(validate(&bad_dns), Err(ConfigError::SpecialResolver));
    }

    #[test]
    fn arp_action_for_changes() {
        let a = cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 1]));
        assert_eq!(arp_action_for_change(&a, &a), ArpAction::Keep);
        let new_gw = cfg([192, 168, 1, 50], 24, Some([192, 168, 1, 254]));
        assert_eq!(
            arp_action_for_change(&a, &new_gw),
            ArpAction::Repin { old: Some([192, 168, 1, 1]), new: Some([192, 168, 1, 254]) }
        );
        assert_eq!(arp_action_for_change(&a, &cfg([192, 168, 1, 51], 24, Some([192, 168, 1, 1]))), ArpAction::FlushAll);
        assert_eq!(arp_action_for_change(&a, &cfg([192, 168, 1, 50], 16, Some([192, 168, 1, 1]))), ArpAction::FlushAll);
    }

    #[test]
    fn describe_formats_operator_line() {
        let mut c = cfg([192, 168, 76, 15], 24, Some([192, 168, 76, 2]));
        c.dns = [Some([192, 168, 76, 3]), None];
        assert_eq!(
            describe(&c, ConfigSource::Dhcp),
            "addr=192.168.76.15/24 gw=192.168.76.2 dns=192.168.76.3 src=dhcp"
        );
        assert_eq!(describe(&Ipv4Config::UNSET, ConfigSource::None), "addr=none src=none");
        let no_gw = cfg([192, 168, 76, 50], 24, None);
        assert_eq!(describe_addressing(&no_gw), "addr=192.168.76.50/24 gw=none dns=none");
    }
}
```

- [ ] **Step 2: Run the tests and confirm they fail.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_route_tests`
Expected: a compile error, `file not found for module 'net_route'` (the source does not exist yet).

- [ ] **Step 3: Implement `src/kernel/net_route.rs` (part 1).**

```rust
//! Pure IPv4 L3 model for the kernel network stack (gap review 2026-09-29,
//! networking-01/03/04): interface configuration (address, netmask, default
//! gateway, resolvers), the on-link vs off-link next-hop decision, a small
//! ARP neighbour cache with solicited-only learning, and link-state debounce.
//!
//! No kernel imports and no clocks — every time input is a caller-supplied
//! millisecond timestamp — so `tests/kernel_unit_tests.rs` `#[path]`-mounts
//! this file verbatim (as `net_route` at the test-crate root, because
//! `net_conf.rs` reaches it as `super::net_route`).
//!
//! History: until 2026-09 the stack had exactly one ARP entry, hard-wired to
//! QEMU SLiRP's 10.0.2.2, and no netmask.  Inbound SSH still worked on the
//! Orange Pi 5B (replies reuse the SYN's source MAC), which is why nobody
//! noticed that every device-originated flow — DNS, NTP, OTA fetch, remote
//! LLM, cloud, `ping` — dead-ended on any real LAN.

/// Installed IPv4 interface configuration (contract C-NET).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Ipv4Config {
    pub addr: [u8; 4],
    pub netmask: [u8; 4],
    pub gateway: Option<[u8; 4]>,
    pub dns: [Option<[u8; 4]>; 2],
}

impl Ipv4Config {
    /// No address: the state before DHCP binds and after a lease is
    /// relinquished.  Routes nothing but the limited broadcast.
    pub const UNSET: Ipv4Config = Ipv4Config {
        addr: [0; 4],
        netmask: [0; 4],
        gateway: None,
        dns: [None, None],
    };

    pub fn is_configured(&self) -> bool {
        self.addr != [0; 4]
    }

    /// Prefix length, or `None` for a non-contiguous mask.
    pub fn prefix_len(&self) -> Option<u8> {
        prefix_from_mask(self.netmask)
    }
}

/// Where the installed configuration came from (shown by `net status`).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ConfigSource {
    None,
    Dhcp,
    Static,
    /// QEMU virt only: SLiRP's fixed 10.0.2.0/24 plan, used when DHCP gave
    /// no lease.  Never compiled into RK3588 images (see netcfg.rs).
    QemuFallback,
}

impl ConfigSource {
    pub fn as_str(self) -> &'static str {
        match self {
            ConfigSource::None => "none",
            ConfigSource::Dhcp => "dhcp",
            ConfigSource::Static => "static",
            ConfigSource::QemuFallback => "qemu-fallback",
        }
    }
}

fn u32_of(ip: [u8; 4]) -> u32 {
    u32::from_be_bytes(ip)
}

/// Prefix length of a contiguous netmask; `None` when the one-bits are not
/// a single leading run (e.g. 255.0.255.0).
pub fn prefix_from_mask(mask: [u8; 4]) -> Option<u8> {
    let m = u32_of(mask);
    let ones = m.leading_ones();
    // Everything after the leading run must be zero.  checked_shl(32) is
    // None (the all-ones /32 mask) and counts as "nothing left".
    if m.checked_shl(ones).unwrap_or(0) != 0 {
        return None;
    }
    Some(ones as u8)
}

pub fn mask_from_prefix(prefix: u8) -> Option<[u8; 4]> {
    if prefix > 32 {
        return None;
    }
    let m: u32 = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - u32::from(prefix))
    };
    Some(m.to_be_bytes())
}

pub fn same_subnet(a: [u8; 4], b: [u8; 4], mask: [u8; 4]) -> bool {
    u32_of(a) & u32_of(mask) == u32_of(b) & u32_of(mask)
}

/// Subnet-directed broadcast, or `None` for /31, /32 (RFC 3021: no
/// broadcast address) and unconfigured interfaces.
pub fn subnet_broadcast(cfg: &Ipv4Config) -> Option<[u8; 4]> {
    let p = cfg.prefix_len()?;
    if p == 0 || p >= 31 || !cfg.is_configured() {
        return None;
    }
    Some((u32_of(cfg.addr) | !u32_of(cfg.netmask)).to_be_bytes())
}

/// 0.0.0.0/8, 127.0.0.0/8, 224.0.0.0/4 (multicast) and 240.0.0.0/4
/// (reserved, incl. 255.255.255.255) — never a unicast next hop.
fn is_special(ip: [u8; 4]) -> bool {
    ip[0] == 0 || ip[0] == 127 || ip[0] >= 224
}

/// Where a datagram for `dst` goes on the wire.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NextHop {
    /// On-link: ARP for the destination itself.
    Direct([u8; 4]),
    /// Off-link: ARP for the default gateway.
    Gateway([u8; 4]),
    /// Limited or subnet-directed broadcast: ff:ff:ff:ff:ff:ff, no ARP.
    Broadcast,
    /// Unconfigured interface, special destination, or off-link with no
    /// default gateway.
    NoRoute,
}

pub fn next_hop(cfg: &Ipv4Config, dst: [u8; 4]) -> NextHop {
    if dst == [255; 4] {
        return NextHop::Broadcast;
    }
    if !cfg.is_configured() {
        return NextHop::NoRoute;
    }
    if Some(dst) == subnet_broadcast(cfg) {
        return NextHop::Broadcast;
    }
    if dst == cfg.addr || is_special(dst) {
        return NextHop::NoRoute;
    }
    let Some(prefix) = cfg.prefix_len() else {
        return NextHop::NoRoute;
    };
    if prefix > 0 && same_subnet(cfg.addr, dst, cfg.netmask) {
        return NextHop::Direct(dst);
    }
    match cfg.gateway {
        Some(g) => NextHop::Gateway(g),
        None => NextHop::NoRoute,
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ConfigError {
    Unconfigured,
    SpecialAddress,
    BadNetmask,
    NetworkOrBroadcastAddress,
    GatewayIsSelf,
    GatewayOffLink,
    SpecialGateway,
    SpecialResolver,
}

/// Reject configurations the data path cannot use safely.  Applied to DHCP
/// leases (a hostile or broken server must not install a /0 or a multicast
/// gateway) and to operator static config alike.
pub fn validate(cfg: &Ipv4Config) -> Result<(), ConfigError> {
    if !cfg.is_configured() {
        return Err(ConfigError::Unconfigured);
    }
    if is_special(cfg.addr) {
        return Err(ConfigError::SpecialAddress);
    }
    let prefix = match cfg.prefix_len() {
        Some(p) if (1..=32).contains(&p) => p,
        _ => return Err(ConfigError::BadNetmask),
    };
    if prefix <= 30 {
        let host_bits = !u32_of(cfg.netmask);
        let host = u32_of(cfg.addr) & host_bits;
        if host == 0 || host == host_bits {
            return Err(ConfigError::NetworkOrBroadcastAddress);
        }
    }
    if let Some(g) = cfg.gateway {
        if g == cfg.addr {
            return Err(ConfigError::GatewayIsSelf);
        }
        if is_special(g) {
            return Err(ConfigError::SpecialGateway);
        }
        if prefix <= 30 && !same_subnet(g, cfg.addr, cfg.netmask) {
            return Err(ConfigError::GatewayOffLink);
        }
    }
    for d in cfg.dns.iter().flatten() {
        if is_special(*d) {
            return Err(ConfigError::SpecialResolver);
        }
    }
    Ok(())
}

/// What a configuration change means for the neighbour cache.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArpAction {
    Keep,
    /// Address or netmask changed: every cached neighbour is suspect.
    FlushAll,
    /// Only the default gateway changed: drop the old pin, pin the new one.
    Repin {
        old: Option<[u8; 4]>,
        new: Option<[u8; 4]>,
    },
}

pub fn arp_action_for_change(old: &Ipv4Config, new: &Ipv4Config) -> ArpAction {
    if old.addr != new.addr || old.netmask != new.netmask {
        return ArpAction::FlushAll;
    }
    if old.gateway != new.gateway {
        return ArpAction::Repin {
            old: old.gateway,
            new: new.gateway,
        };
    }
    ArpAction::Keep
}

pub fn format_ipv4(ip: [u8; 4]) -> alloc::string::String {
    alloc::format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}

/// `addr=A/P gw=G dns=D1,D2` — shared by `net status` and `net config`.
pub fn describe_addressing(cfg: &Ipv4Config) -> alloc::string::String {
    let prefix = match cfg.prefix_len() {
        Some(p) => alloc::format!("{p}"),
        None => alloc::string::String::from("?"),
    };
    let gw = match cfg.gateway {
        Some(g) => format_ipv4(g),
        None => alloc::string::String::from("none"),
    };
    let mut dns = alloc::string::String::new();
    for d in cfg.dns.iter().flatten() {
        if !dns.is_empty() {
            dns.push(',');
        }
        dns.push_str(&format_ipv4(*d));
    }
    if dns.is_empty() {
        dns.push_str("none");
    }
    alloc::format!("addr={}/{} gw={} dns={}", format_ipv4(cfg.addr), prefix, gw, dns)
}

/// One-line operator summary (`net ipv4: …`); the QEMU expect test greps it.
pub fn describe(cfg: &Ipv4Config, src: ConfigSource) -> alloc::string::String {
    if !cfg.is_configured() {
        return alloc::format!("addr=none src={}", src.as_str());
    }
    alloc::format!("{} src={}", describe_addressing(cfg), src.as_str())
}
```

In `src/kernel/mod.rs`, add `pub mod net_route;` immediately after `pub mod net;` (line 140).

- [ ] **Step 4: Run the tests and confirm they pass.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_route_tests`
Expected: `test result: ok. 16 passed; 0 failed`.

Run: `cargo check --target aarch64-unknown-none --no-default-features`
Expected: `Finished` with no errors. `net_route` is not referenced yet, so dead-code warnings are acceptable.

- [ ] **Step 5: Commit.**

```bash
git add src/kernel/net_route.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(net): pure IPv4 config model and on-link/off-link next hop

Adds src/kernel/net_route.rs (host-mounted): Ipv4Config, validation,
next-hop decision with broadcast/special/no-gateway handling, and the
operator summary line. Groundwork for removing the QEMU 10.0.2.2
gateway literal (gap review networking-01/03).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 2: ARP neighbour cache, RFC 5227 conflict predicate, ARP frames, link debounce (`net_route.rs`, part 2)

**Files:**
- Modify: `src/kernel/net_route.rs` (append)
- Test: `tests/kernel_unit_tests.rs` (append the module `net_arp_tests`)

**Interfaces:**
- Consumes: `format_ipv4` (Task 1).
- Produces: `ArpCache`, `ArpEntry`, `ArpState`, `ArpLookup`, `ArpUpdate`, the `ARP_*` constants, `format_mac`, `describe_arp`, `arp_claims_address`, `build_arp_frame`, `ARP_FRAME_LEN`, `ARP_OP_REQUEST`, `ARP_OP_REPLY`, `LinkMonitor`, `LinkEvent`, `LINK_DEBOUNCE_SAMPLES`.

- [ ] **Step 1: Write the failing tests** (append to `tests/kernel_unit_tests.rs`).

```rust
mod net_arp_tests {
    use super::net_route::*;

    const GW: [u8; 4] = [192, 168, 1, 1];
    const GW_MAC: [u8; 6] = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
    const NEW_MAC: [u8; 6] = [0x00, 0x11, 0x22, 0x33, 0x44, 0x66];
    const EVIL: [u8; 6] = [0x02, 0xba, 0xd0, 0x00, 0x00, 0x01];
    const T0: u64 = 1_000_000;

    fn learned_gateway() -> ArpCache {
        let mut c = ArpCache::new();
        c.pin(GW, T0);
        assert_eq!(c.lookup(GW, T0), ArpLookup::SendRequest);
        assert_eq!(c.on_arp(GW, GW_MAC, T0 + 5), ArpUpdate::Learned);
        c
    }

    #[test]
    fn miss_requests_then_learns_solicited_reply() {
        let mut c = ArpCache::new();
        let host = [192, 168, 1, 77];
        assert_eq!(c.lookup(host, T0), ArpLookup::SendRequest);
        assert_eq!(c.lookup(host, T0 + 100), ArpLookup::Pending, "rate-limited to one request per ARP_RETRY_MS");
        assert_eq!(c.on_arp(host, GW_MAC, T0 + 200), ArpUpdate::Learned);
        assert_eq!(c.lookup(host, T0 + 300), ArpLookup::Hit(GW_MAC));
        assert_eq!(c.peek(host, T0 + 300), Some(GW_MAC));
    }

    #[test]
    fn unsolicited_reply_is_not_cached() {
        let mut c = ArpCache::new();
        assert_eq!(c.on_arp([192, 168, 1, 9], EVIL, T0), ArpUpdate::Unsolicited);
        assert_eq!(c.peek([192, 168, 1, 9], T0), None);
        assert_eq!(c.state_of([192, 168, 1, 9]), ArpState::Empty);
    }

    #[test]
    fn pinned_gateway_rejects_spoofed_mac_change() {
        let mut c = learned_gateway();
        // Unsolicited reply, gratuitous ARP and ARP request all arrive via on_arp.
        assert_eq!(c.on_arp(GW, EVIL, T0 + 10), ArpUpdate::RejectedMacChange);
        // Pinned entries never age out.
        assert_eq!(c.lookup(GW, T0 + 10 * ARP_REACHABLE_MS), ArpLookup::Hit(GW_MAC));
    }

    #[test]
    fn solicited_refresh_accepts_router_replacement_only_inside_window() {
        let mut c = learned_gateway();
        assert!(c.begin_refresh(GW, T0 + 1_000));
        assert_eq!(c.on_arp(GW, NEW_MAC, T0 + 1_500), ArpUpdate::Replaced);
        assert_eq!(c.lookup(GW, T0 + 1_600), ArpLookup::Hit(NEW_MAC));

        let mut late = learned_gateway();
        assert!(late.begin_refresh(GW, T0 + 1_000));
        assert_eq!(
            late.on_arp(GW, NEW_MAC, T0 + 1_000 + ARP_SOLICIT_WINDOW_MS + 1),
            ArpUpdate::RejectedMacChange
        );
    }

    #[test]
    fn same_mac_refreshes_timestamp() {
        let mut c = learned_gateway();
        assert_eq!(c.on_arp(GW, GW_MAC, T0 + 50), ArpUpdate::Refreshed);
    }

    #[test]
    fn unpinned_entry_ages_out_and_re_resolves() {
        let mut c = ArpCache::new();
        let host = [192, 168, 1, 77];
        assert_eq!(c.lookup(host, T0), ArpLookup::SendRequest);
        assert_eq!(c.on_arp(host, GW_MAC, T0), ArpUpdate::Learned);
        assert_eq!(c.peek(host, T0 + ARP_REACHABLE_MS), None);
        assert_eq!(c.lookup(host, T0 + ARP_REACHABLE_MS), ArpLookup::SendRequest);
        // An aged-out entry re-learns a changed MAC from the solicited reply.
        assert_eq!(c.on_arp(host, NEW_MAC, T0 + ARP_REACHABLE_MS + 5), ArpUpdate::Learned);
    }

    #[test]
    fn unresolvable_host_fails_then_holds_then_retries() {
        let mut c = ArpCache::new();
        let host = [192, 168, 1, 99];
        assert_eq!(c.lookup(host, 0), ArpLookup::SendRequest);
        assert_eq!(c.lookup(host, ARP_RETRY_MS), ArpLookup::SendRequest);
        assert_eq!(c.lookup(host, 2 * ARP_RETRY_MS), ArpLookup::SendRequest);
        assert_eq!(c.lookup(host, 3 * ARP_RETRY_MS), ArpLookup::Failed);
        assert_eq!(c.state_of(host), ArpState::Failed);
        assert_eq!(c.lookup(host, 4 * ARP_RETRY_MS), ArpLookup::Failed);
        assert_eq!(c.lookup(host, 3 * ARP_RETRY_MS + ARP_FAILED_HOLD_MS), ArpLookup::SendRequest);
    }

    #[test]
    fn broadcast_multicast_or_zero_sender_mac_is_ignored() {
        let mut c = ArpCache::new();
        assert_eq!(c.lookup(GW, T0), ArpLookup::SendRequest);
        assert_eq!(c.on_arp(GW, [0xff; 6], T0), ArpUpdate::Ignored);
        assert_eq!(c.on_arp(GW, [0x01, 0x00, 0x5e, 0, 0, 1], T0), ArpUpdate::Ignored);
        assert_eq!(c.on_arp(GW, [0; 6], T0), ArpUpdate::Ignored);
        assert_eq!(c.on_arp([0, 0, 0, 0], GW_MAC, T0), ArpUpdate::Ignored);
        assert_eq!(c.state_of(GW), ArpState::Incomplete);
    }

    #[test]
    fn full_cache_never_evicts_pinned_gateway() {
        let mut c = learned_gateway();
        for i in 0..(ARP_CACHE_SLOTS as u8 + 8) {
            let ip = [192, 168, 1, 100 + i];
            let _ = c.lookup(ip, T0 + u64::from(i));
            let _ = c.on_arp(ip, [0x00, 0x22, 0, 0, 0, i], T0 + u64::from(i));
        }
        assert_eq!(c.lookup(GW, T0 + 1_000), ArpLookup::Hit(GW_MAC));
    }

    #[test]
    fn flush_keeps_pins_but_forces_re_resolution() {
        let mut c = learned_gateway();
        let host = [192, 168, 1, 77];
        let _ = c.lookup(host, T0);
        let _ = c.on_arp(host, NEW_MAC, T0);
        c.flush();
        assert_eq!(c.state_of(host), ArpState::Empty);
        assert_eq!(c.state_of(GW), ArpState::Incomplete);
        assert_eq!(c.lookup(GW, T0 + 10), ArpLookup::SendRequest);
    }

    #[test]
    fn clear_and_invalidate_drop_entries() {
        let mut c = learned_gateway();
        c.invalidate(GW);
        assert_eq!(c.state_of(GW), ArpState::Empty);
        let mut d = learned_gateway();
        d.clear();
        assert!(d.entries().iter().all(|e| e.state == ArpState::Empty));
    }

    #[test]
    fn rfc5227_conflict_detection() {
        let ours = [0x02, 0x4e, 0x58, 0x41, 0x49, 0x01];
        let w = [192, 168, 1, 50];
        // Someone already using the address answers or announces.
        assert!(arp_claims_address(w, ours, ARP_OP_REPLY, w, EVIL, [192, 168, 1, 1]));
        assert!(arp_claims_address(w, ours, ARP_OP_REQUEST, w, EVIL, w));
        // Simultaneous probe for the same address from another host (RFC 5227 §2.1.1).
        assert!(arp_claims_address(w, ours, ARP_OP_REQUEST, [0; 4], EVIL, w));
        // Our own frames, unrelated traffic, and "no probe running" never count.
        assert!(!arp_claims_address(w, ours, ARP_OP_REQUEST, [0; 4], ours, w));
        assert!(!arp_claims_address(w, ours, ARP_OP_REPLY, [192, 168, 1, 9], EVIL, [192, 168, 1, 1]));
        assert!(!arp_claims_address([0; 4], ours, ARP_OP_REPLY, [0; 4], EVIL, [0; 4]));
    }

    #[test]
    fn arp_frame_layouts() {
        let me = [0x02, 0x4e, 0x58, 0x41, 0x49, 0x01];
        let probe = build_arp_frame(ARP_OP_REQUEST, [0xff; 6], me, [0; 4], [0; 6], [192, 168, 1, 50]);
        assert_eq!(probe.len(), ARP_FRAME_LEN);
        assert_eq!(&probe[0..6], &[0xff; 6]);
        assert_eq!(&probe[6..12], &me);
        assert_eq!(&probe[12..14], &[0x08, 0x06]);
        assert_eq!(&probe[14..22], &[0, 1, 0x08, 0x00, 6, 4, 0, 1]);
        assert_eq!(&probe[22..28], &me);
        assert_eq!(&probe[28..32], &[0, 0, 0, 0], "RFC 5227 probe: sender IP all-zero");
        assert_eq!(&probe[32..38], &[0; 6]);
        assert_eq!(&probe[38..42], &[192, 168, 1, 50]);
        let reply = build_arp_frame(ARP_OP_REPLY, GW_MAC, me, [192, 168, 1, 50], GW_MAC, GW);
        assert_eq!(&reply[20..22], &[0, 2]);
        assert_eq!(&reply[0..6], &GW_MAC);
    }

    #[test]
    fn link_monitor_debounces_single_sample_flaps() {
        let mut m = LinkMonitor::new(true);
        assert_eq!(m.sample(false), None, "one down sample is noise");
        assert_eq!(m.sample(true), None);
        assert_eq!(m.sample(false), None);
        assert_eq!(m.sample(false), Some(LinkEvent::WentDown));
        assert!(!m.is_up());
        assert_eq!(m.sample(true), None);
        assert_eq!(m.sample(true), Some(LinkEvent::CameUp));
        assert!(m.is_up());
    }

    #[test]
    fn describe_arp_line() {
        let c = learned_gateway();
        let e = c.entries().iter().find(|e| e.ip == GW).copied().unwrap();
        assert_eq!(describe_arp(&e, T0 + 3_005), "192.168.1.1 00:11:22:33:44:55 reachable pinned age=3s");
    }
}
```

- [ ] **Step 2: Run the tests and confirm they fail.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_arp_tests`
Expected: compile errors: `cannot find type 'ArpCache'`, `cannot find function 'arp_claims_address'`, and so on.

- [ ] **Step 3: Implement.** Append to `src/kernel/net_route.rs`:

```rust
// ── ARP neighbour cache ──────────────────────────────────────────────────────
//
// Replaces the single `GW_MAC` entry (net.rs, pre-2026-09).  Policy:
//   * learn ONLY for an address we asked about (entry Incomplete/Failed) —
//     an unsolicited reply, GARP or request never creates an entry;
//   * a Reachable entry never changes MAC except through a solicited
//     refresh (`begin_refresh` + reply within ARP_SOLICIT_WINDOW_MS) — the
//     generalisation of "Important 10" (gateway MAC lock against GARP spam);
//   * the default gateway is pinned: it never ages and is never evicted;
//     it is re-resolved on DHCP renew and link-up (router replacement,
//     networking-03) instead of staying locked until reboot.

pub const ARP_CACHE_SLOTS: usize = 16;
/// Unpinned entries re-resolve after 5 minutes.
pub const ARP_REACHABLE_MS: u64 = 300_000;
/// Minimum spacing between requests for one address (RFC 1122 §2.3.2.1
/// "SHOULD NOT flood": at most one per second).
pub const ARP_RETRY_MS: u64 = 1_000;
/// Requests sent before an address is declared unreachable.
pub const ARP_MAX_PROBES: u8 = 3;
/// How long a failed address short-circuits lookups before retrying.
pub const ARP_FAILED_HOLD_MS: u64 = 10_000;
/// A refresh reply is accepted as solicited only this long after the request.
pub const ARP_SOLICIT_WINDOW_MS: u64 = 3_000;

pub const ARP_OP_REQUEST: u16 = 1;
pub const ARP_OP_REPLY: u16 = 2;
pub const ARP_FRAME_LEN: usize = 42;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArpState {
    Empty,
    Incomplete,
    Reachable,
    Failed,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct ArpEntry {
    pub ip: [u8; 4],
    pub mac: [u8; 6],
    pub state: ArpState,
    pub pinned: bool,
    pub refreshing: bool,
    pub updated_ms: u64,
    pub last_request_ms: u64,
    pub probes: u8,
}

impl ArpEntry {
    pub const EMPTY: ArpEntry = ArpEntry {
        ip: [0; 4],
        mac: [0; 6],
        state: ArpState::Empty,
        pinned: false,
        refreshing: false,
        updated_ms: 0,
        last_request_ms: 0,
        probes: 0,
    };
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArpLookup {
    Hit([u8; 6]),
    /// Caller must transmit an ARP request for this address now.
    SendRequest,
    /// A request is in flight; try again later.
    Pending,
    /// ARP_MAX_PROBES went unanswered; held for ARP_FAILED_HOLD_MS.
    Failed,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArpUpdate {
    Learned,
    Refreshed,
    /// Solicited refresh installed a new MAC (router replaced).
    Replaced,
    /// Reachable entry, different MAC, not solicited — possible spoof.
    RejectedMacChange,
    Unsolicited,
    Ignored,
}

fn mac_is_unicast(mac: [u8; 6]) -> bool {
    mac != [0; 6] && mac[0] & 1 == 0
}

pub struct ArpCache {
    entries: [ArpEntry; ARP_CACHE_SLOTS],
}

impl ArpCache {
    pub const fn new() -> Self {
        Self {
            entries: [ArpEntry::EMPTY; ARP_CACHE_SLOTS],
        }
    }

    fn find(&self, ip: [u8; 4]) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.state != ArpState::Empty && e.ip == ip)
    }

    /// Empty slot, else the best unpinned victim: Failed, then Incomplete,
    /// then the least recently confirmed Reachable.
    fn alloc_slot(&self) -> Option<usize> {
        if let Some(i) = self.entries.iter().position(|e| e.state == ArpState::Empty) {
            return Some(i);
        }
        let mut best: Option<(usize, u8, u64)> = None;
        for (i, e) in self.entries.iter().enumerate() {
            if e.pinned {
                continue;
            }
            let rank = match e.state {
                ArpState::Failed => 0,
                ArpState::Incomplete => 1,
                _ => 2,
            };
            let better = match best {
                None => true,
                Some((_, br, bt)) => rank < br || (rank == br && e.updated_ms < bt),
            };
            if better {
                best = Some((i, rank, e.updated_ms));
            }
        }
        best.map(|b| b.0)
    }

    pub fn state_of(&self, ip: [u8; 4]) -> ArpState {
        self.find(ip).map_or(ArpState::Empty, |i| self.entries[i].state)
    }

    /// Side-effect-free lookup (used by `net::cached_mac` / `gw_mac`).
    pub fn peek(&self, ip: [u8; 4], now_ms: u64) -> Option<[u8; 6]> {
        let e = &self.entries[self.find(ip)?];
        if e.state == ArpState::Reachable
            && (e.pinned || now_ms.saturating_sub(e.updated_ms) < ARP_REACHABLE_MS)
        {
            Some(e.mac)
        } else {
            None
        }
    }

    pub fn lookup(&mut self, ip: [u8; 4], now_ms: u64) -> ArpLookup {
        let Some(idx) = self.find(ip) else {
            let Some(i) = self.alloc_slot() else {
                return ArpLookup::Pending;
            };
            self.entries[i] = ArpEntry {
                ip,
                state: ArpState::Incomplete,
                probes: 1,
                last_request_ms: now_ms,
                updated_ms: now_ms,
                ..ArpEntry::EMPTY
            };
            return ArpLookup::SendRequest;
        };
        let e = &mut self.entries[idx];
        match e.state {
            ArpState::Reachable => {
                if e.pinned || now_ms.saturating_sub(e.updated_ms) < ARP_REACHABLE_MS {
                    return ArpLookup::Hit(e.mac);
                }
                // Aged out: re-resolve from scratch so a replaced host's new
                // MAC is learned from the solicited reply.
                e.state = ArpState::Incomplete;
                e.mac = [0; 6];
                e.refreshing = false;
                e.probes = 1;
                e.last_request_ms = now_ms;
                e.updated_ms = now_ms;
                ArpLookup::SendRequest
            }
            ArpState::Incomplete => {
                if now_ms.saturating_sub(e.last_request_ms) < ARP_RETRY_MS {
                    return ArpLookup::Pending;
                }
                if e.probes >= ARP_MAX_PROBES {
                    e.state = ArpState::Failed;
                    e.updated_ms = now_ms;
                    return ArpLookup::Failed;
                }
                e.probes += 1;
                e.last_request_ms = now_ms;
                ArpLookup::SendRequest
            }
            ArpState::Failed => {
                if now_ms.saturating_sub(e.updated_ms) < ARP_FAILED_HOLD_MS {
                    return ArpLookup::Failed;
                }
                e.state = ArpState::Incomplete;
                e.probes = 1;
                e.last_request_ms = now_ms;
                ArpLookup::SendRequest
            }
            ArpState::Empty => ArpLookup::Pending,
        }
    }

    /// Feed the sender binding of any received ARP request or reply.
    pub fn on_arp(&mut self, sender_ip: [u8; 4], sender_mac: [u8; 6], now_ms: u64) -> ArpUpdate {
        if !mac_is_unicast(sender_mac) || sender_ip == [0; 4] {
            return ArpUpdate::Ignored;
        }
        let Some(i) = self.find(sender_ip) else {
            return ArpUpdate::Unsolicited;
        };
        let e = &mut self.entries[i];
        match e.state {
            ArpState::Incomplete | ArpState::Failed => {
                e.mac = sender_mac;
                e.state = ArpState::Reachable;
                e.updated_ms = now_ms;
                e.probes = 0;
                e.refreshing = false;
                ArpUpdate::Learned
            }
            ArpState::Reachable => {
                if e.mac == sender_mac {
                    e.updated_ms = now_ms;
                    e.refreshing = false;
                    return ArpUpdate::Refreshed;
                }
                if e.refreshing && now_ms.saturating_sub(e.last_request_ms) <= ARP_SOLICIT_WINDOW_MS {
                    e.mac = sender_mac;
                    e.updated_ms = now_ms;
                    e.refreshing = false;
                    return ArpUpdate::Replaced;
                }
                ArpUpdate::RejectedMacChange
            }
            ArpState::Empty => ArpUpdate::Unsolicited,
        }
    }

    /// Pin `ip` (the default gateway).  Creates an Incomplete entry whose
    /// first request is due immediately.
    pub fn pin(&mut self, ip: [u8; 4], now_ms: u64) {
        if let Some(i) = self.find(ip) {
            self.entries[i].pinned = true;
            return;
        }
        if let Some(i) = self.alloc_slot() {
            self.entries[i] = ArpEntry {
                ip,
                state: ArpState::Incomplete,
                pinned: true,
                probes: 0,
                last_request_ms: now_ms.saturating_sub(ARP_RETRY_MS),
                updated_ms: now_ms,
                ..ArpEntry::EMPTY
            };
        }
    }

    /// Mark a Reachable entry as awaiting a solicited refresh.  Returns true
    /// when the caller must send the ARP request now; false when the entry
    /// is not Reachable (a normal `lookup` resolves it instead).
    pub fn begin_refresh(&mut self, ip: [u8; 4], now_ms: u64) -> bool {
        match self.find(ip) {
            Some(i) if self.entries[i].state == ArpState::Reachable => {
                self.entries[i].refreshing = true;
                self.entries[i].last_request_ms = now_ms;
                true
            }
            _ => false,
        }
    }

    /// Drop one entry entirely (including its pin).
    pub fn invalidate(&mut self, ip: [u8; 4]) {
        if let Some(i) = self.find(ip) {
            self.entries[i] = ArpEntry::EMPTY;
        }
    }

    /// Link down / operator flush: forget every neighbour but keep pinned
    /// entries (reset to Incomplete) so the gateway re-resolves at once.
    pub fn flush(&mut self) {
        for e in self.entries.iter_mut() {
            if e.pinned {
                *e = ArpEntry {
                    ip: e.ip,
                    state: ArpState::Incomplete,
                    pinned: true,
                    ..ArpEntry::EMPTY
                };
            } else {
                *e = ArpEntry::EMPTY;
            }
        }
    }

    /// Address/netmask change: nothing cached is trustworthy.
    pub fn clear(&mut self) {
        self.entries = [ArpEntry::EMPTY; ARP_CACHE_SLOTS];
    }

    pub fn entries(&self) -> &[ArpEntry; ARP_CACHE_SLOTS] {
        &self.entries
    }
}

pub fn format_mac(m: [u8; 6]) -> alloc::string::String {
    alloc::format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        m[0], m[1], m[2], m[3], m[4], m[5]
    )
}

/// `net arp` line: `IP MAC state[ pinned] age=Ns|probes=N`.
pub fn describe_arp(e: &ArpEntry, now_ms: u64) -> alloc::string::String {
    let state = match e.state {
        ArpState::Empty => "empty",
        ArpState::Incomplete => "incomplete",
        ArpState::Reachable => "reachable",
        ArpState::Failed => "failed",
    };
    let pin = if e.pinned { " pinned" } else { "" };
    let mac = if e.state == ArpState::Reachable {
        format_mac(e.mac)
    } else {
        alloc::string::String::from("--:--:--:--:--:--")
    };
    let tail = if e.state == ArpState::Reachable {
        alloc::format!("age={}s", now_ms.saturating_sub(e.updated_ms) / 1000)
    } else {
        alloc::format!("probes={}", e.probes)
    };
    alloc::format!("{} {} {}{} {}", format_ipv4(e.ip), mac, state, pin, tail)
}

/// RFC 5227 §2.1.1: while probing `watch_ip`, another host claims it if it
/// sends ANY ARP with sender IP == watch_ip, or an ARP probe (sender IP
/// 0.0.0.0) for the same target.  `watch_ip == 0.0.0.0` means no probe.
pub fn arp_claims_address(
    watch_ip: [u8; 4],
    our_mac: [u8; 6],
    op: u16,
    sender_ip: [u8; 4],
    sender_mac: [u8; 6],
    target_ip: [u8; 4],
) -> bool {
    if watch_ip == [0; 4] || sender_mac == our_mac {
        return false;
    }
    if sender_ip == watch_ip {
        return true;
    }
    op == ARP_OP_REQUEST && sender_ip == [0; 4] && target_ip == watch_ip
}

/// Ethernet + ARP (RFC 826, Ethernet/IPv4) frame.
pub fn build_arp_frame(
    op: u16,
    eth_dst: [u8; 6],
    sender_mac: [u8; 6],
    sender_ip: [u8; 4],
    target_mac: [u8; 6],
    target_ip: [u8; 4],
) -> [u8; ARP_FRAME_LEN] {
    let mut p = [0u8; ARP_FRAME_LEN];
    p[0..6].copy_from_slice(&eth_dst);
    p[6..12].copy_from_slice(&sender_mac);
    p[12..14].copy_from_slice(&0x0806u16.to_be_bytes());
    p[14..16].copy_from_slice(&1u16.to_be_bytes()); // htype Ethernet
    p[16..18].copy_from_slice(&0x0800u16.to_be_bytes()); // ptype IPv4
    p[18] = 6;
    p[19] = 4;
    p[20..22].copy_from_slice(&op.to_be_bytes());
    p[22..28].copy_from_slice(&sender_mac);
    p[28..32].copy_from_slice(&sender_ip);
    p[32..38].copy_from_slice(&target_mac);
    p[38..42].copy_from_slice(&target_ip);
    p
}

// ── Link debounce ────────────────────────────────────────────────────────────
//
// A PHY link state must be seen LINK_DEBOUNCE_SAMPLES times in a row before
// it counts.  Same lesson as the xHCI single-sample teardown (2026-09, USB
// disconnect on one CCS=0 read): one noisy MDIO read must not flush ARP or
// restart DHCP.

pub const LINK_DEBOUNCE_SAMPLES: u8 = 2;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum LinkEvent {
    WentDown,
    CameUp,
}

pub struct LinkMonitor {
    up: bool,
    contrary: u8,
}

impl LinkMonitor {
    pub const fn new(initial_up: bool) -> Self {
        Self {
            up: initial_up,
            contrary: 0,
        }
    }

    pub fn is_up(&self) -> bool {
        self.up
    }

    pub fn sample(&mut self, up: bool) -> Option<LinkEvent> {
        if up == self.up {
            self.contrary = 0;
            return None;
        }
        self.contrary = self.contrary.saturating_add(1);
        if self.contrary < LINK_DEBOUNCE_SAMPLES {
            return None;
        }
        self.up = up;
        self.contrary = 0;
        Some(if up { LinkEvent::CameUp } else { LinkEvent::WentDown })
    }
}
```

- [ ] **Step 4: Run the tests and confirm they pass.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_arp_tests`
Expected: `test result: ok. 15 passed; 0 failed`.
Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_route_tests`
Expected: still `16 passed`.

- [ ] **Step 5: Commit.**

```bash
git add src/kernel/net_route.rs tests/kernel_unit_tests.rs
git commit -m "feat(net): solicited-only ARP neighbour cache, RFC 5227 predicate, link debounce

16-entry cache with a pinned, never-evicted gateway, solicited refresh
for router replacement, per-address request rate limiting and failure
hold; generalises the gateway-MAC lock against GARP spoofing.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 3: Pure DHCPv4 wire format and lease arithmetic (`dhcp_wire.rs`)

**Files:**
- Create: `src/kernel/dhcp_wire.rs`
- Modify: `src/kernel/mod.rs:39` (add `pub mod dhcp_wire;` after `pub mod dhcp;`)
- Test: `tests/kernel_unit_tests.rs` (mount `kernel_dhcp_wire` next to `net_route`; append the module `dhcp_wire_tests`)

**Interfaces:**
- Consumes: nothing. The module is standalone: it deliberately does not import `net_route`, so it mounts under any name.
- Produces: `ParsedReply`, `DhcpLease` (with `EMPTY`), `parse_reply`, `lease_from`, `merge_renewal`, `classful_mask`, `RequestKind`, `Message`, `discover`, `request`, `decline`, `release`, `encode_payload`, `find_option`, `FrameAddrs`, `encode_frame`, `LeaseTimes`, `lease_times`, `LeasePhase` (+ `as_str`), `lease_phase`, `selecting_backoff_secs`, and the message-type and port constants.

- [ ] **Step 1: Write the failing tests.** Add the mount after `mod net_route;`:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/dhcp_wire.rs"]
mod kernel_dhcp_wire;
```

Append:

```rust
mod dhcp_wire_tests {
    use super::kernel_dhcp_wire as w;

    const MAC: [u8; 6] = [0x02, 0x4e, 0x58, 0x41, 0x49, 0x01];
    const XID: u32 = 0x1234_5678;
    const SRV: [u8; 4] = [192, 168, 76, 2];
    const IP: [u8; 4] = [192, 168, 76, 15];

    /// Server→client frame (Ethernet/IPv4/UDP 67→68/BOOTREPLY) with option
    /// 53 = `msg_type`, then `options` verbatim, then the end marker.
    fn reply(msg_type: u8, yiaddr: [u8; 4], options: &[u8]) -> Vec<u8> {
        let mut dhcp = vec![0u8; 240];
        dhcp[0] = 2;
        dhcp[1] = 1;
        dhcp[2] = 6;
        dhcp[4..8].copy_from_slice(&XID.to_be_bytes());
        dhcp[16..20].copy_from_slice(&yiaddr);
        dhcp[28..34].copy_from_slice(&MAC);
        dhcp[236..240].copy_from_slice(&w::DHCP_COOKIE);
        dhcp.extend_from_slice(&[53, 1, msg_type]);
        dhcp.extend_from_slice(options);
        dhcp.push(255);
        let udp_len = 8 + dhcp.len();
        let mut f = vec![0u8; 34];
        f[0..6].copy_from_slice(&MAC);
        f[6..12].copy_from_slice(&[0x52, 0x55, 0xc0, 0xa8, 0x4c, 0x02]);
        f[12..14].copy_from_slice(&[0x08, 0x00]);
        f[14] = 0x45;
        f[16..18].copy_from_slice(&((20 + udp_len) as u16).to_be_bytes());
        f[22] = 64;
        f[23] = 17;
        f[26..30].copy_from_slice(&SRV);
        f[30..34].copy_from_slice(&[255, 255, 255, 255]);
        f.extend_from_slice(&67u16.to_be_bytes());
        f.extend_from_slice(&68u16.to_be_bytes());
        f.extend_from_slice(&(udp_len as u16).to_be_bytes());
        f.extend_from_slice(&[0, 0]);
        f.extend_from_slice(&dhcp);
        f
    }

    fn ip_header_ok(h: &[u8]) -> bool {
        let mut s: u32 = 0;
        for i in (0..20).step_by(2) {
            s += u32::from(u16::from_be_bytes([h[i], h[i + 1]]));
        }
        while s >> 16 != 0 {
            s = (s & 0xFFFF) + (s >> 16);
        }
        s == 0xFFFF
    }

    #[test]
    fn parses_mask_router_dns_ntp_and_timers() {
        let opts = [
            1, 4, 255, 255, 255, 0, //
            3, 4, 192, 168, 76, 2, //
            6, 8, 192, 168, 76, 3, 9, 9, 9, 9, //
            42, 4, 192, 168, 76, 4, //
            51, 4, 0, 1, 81, 128, // 86400
            54, 4, 192, 168, 76, 2, //
            58, 4, 0, 0, 168, 192, // 43200
            59, 4, 0, 1, 39, 80, // 75600
        ];
        let r = w::parse_reply(&reply(w::DHCP_ACK, IP, &opts), XID, MAC).unwrap();
        assert_eq!(r.msg_type, w::DHCP_ACK);
        assert_eq!(r.yiaddr, IP);
        assert_eq!(r.netmask, Some([255, 255, 255, 0]));
        assert_eq!(r.router, Some([192, 168, 76, 2]));
        assert_eq!(r.dns, [Some([192, 168, 76, 3]), Some([9, 9, 9, 9])]);
        assert_eq!(r.ntp, [Some([192, 168, 76, 4]), None]);
        assert_eq!((r.lease_secs, r.t1_secs, r.t2_secs), (86_400, 43_200, 75_600));
        assert_eq!(r.server_id, SRV);
    }

    #[test]
    fn first_of_several_routers_wins() {
        let r = w::parse_reply(&reply(w::DHCP_ACK, IP, &[3, 8, 10, 0, 0, 1, 10, 0, 0, 2]), XID, MAC).unwrap();
        assert_eq!(r.router, Some([10, 0, 0, 1]));
    }

    #[test]
    fn unusable_router_and_dns_values_are_dropped() {
        let opts = [3, 4, 0, 0, 0, 0, 6, 8, 255, 255, 255, 255, 127, 0, 0, 1];
        let r = w::parse_reply(&reply(w::DHCP_ACK, IP, &opts), XID, MAC).unwrap();
        assert_eq!(r.router, None);
        assert_eq!(r.dns, [None, None]);
    }

    #[test]
    fn wrong_length_netmask_is_ignored() {
        let r = w::parse_reply(&reply(w::DHCP_ACK, IP, &[1, 3, 255, 255, 255]), XID, MAC).unwrap();
        assert_eq!(r.netmask, None);
    }

    #[test]
    fn truncated_option_does_not_panic_and_keeps_earlier_options() {
        let opts = [3, 4, 192, 168, 1, 1, 6, 40, 1, 2];
        let r = w::parse_reply(&reply(w::DHCP_ACK, IP, &opts), XID, MAC).unwrap();
        assert_eq!(r.router, Some([192, 168, 1, 1]));
        assert_eq!(r.dns, [None, None]);
    }

    #[test]
    fn foreign_replies_are_rejected() {
        let f = reply(w::DHCP_ACK, IP, &[]);
        assert!(w::parse_reply(&f, XID ^ 1, MAC).is_none(), "xid mismatch");
        assert!(w::parse_reply(&f, XID, [0x02, 0, 0, 0, 0, 9]).is_none(), "chaddr mismatch");
        let mut swapped = f.clone();
        swapped[34..36].copy_from_slice(&68u16.to_be_bytes());
        swapped[36..38].copy_from_slice(&67u16.to_be_bytes());
        assert!(w::parse_reply(&swapped, XID, MAC).is_none(), "client→server direction");
        assert!(w::parse_reply(&f[..100], XID, MAC).is_none(), "short frame");
    }

    #[test]
    fn nak_is_recognised() {
        let r = w::parse_reply(&reply(w::DHCP_NAK, [0; 4], &[54, 4, 192, 168, 76, 2]), XID, MAC).unwrap();
        assert_eq!(r.msg_type, w::DHCP_NAK);
    }

    #[test]
    fn missing_netmask_falls_back_to_classful() {
        let ack = w::parse_reply(&reply(w::DHCP_ACK, IP, &[]), XID, MAC).unwrap();
        assert_eq!(w::lease_from(None, &ack).unwrap().netmask, [255, 255, 255, 0]);
        assert_eq!(w::classful_mask([10, 1, 2, 3]), [255, 0, 0, 0]);
        assert_eq!(w::classful_mask([172, 16, 0, 5]), [255, 255, 0, 0]);
    }

    #[test]
    fn ack_fields_override_offer_and_offer_fills_gaps() {
        let offer = w::parse_reply(
            &reply(w::DHCP_OFFER, IP, &[3, 4, 192, 168, 76, 1, 6, 4, 192, 168, 76, 3, 51, 4, 0, 0, 14, 16, 54, 4, 192, 168, 76, 2]),
            XID,
            MAC,
        )
        .unwrap();
        let ack = w::parse_reply(&reply(w::DHCP_ACK, IP, &[3, 4, 192, 168, 76, 254]), XID, MAC).unwrap();
        let l = w::lease_from(Some(&offer), &ack).unwrap();
        assert_eq!(l.router, Some([192, 168, 76, 254]));
        assert_eq!(l.dns, [Some([192, 168, 76, 3]), None]);
        assert_eq!(l.lease_secs, 3600);
        assert_eq!(l.server_id, SRV);
    }

    #[test]
    fn lease_from_rejects_unusable_yiaddr() {
        let zero = w::parse_reply(&reply(w::DHCP_ACK, [0; 4], &[]), XID, MAC).unwrap();
        assert!(w::lease_from(None, &zero).is_none());
        let bcast = w::parse_reply(&reply(w::DHCP_ACK, [255; 4], &[]), XID, MAC).unwrap();
        assert!(w::lease_from(None, &bcast).is_none());
    }

    #[test]
    fn renewal_merge_keeps_what_the_ack_omits() {
        let old = w::DhcpLease {
            ip: IP,
            netmask: [255, 255, 255, 0],
            router: Some([192, 168, 76, 1]),
            dns: [Some([192, 168, 76, 3]), None],
            ntp: [None, None],
            server_id: SRV,
            lease_secs: 3600,
            t1_secs: 0,
            t2_secs: 0,
        };
        let ack = w::parse_reply(&reply(w::DHCP_ACK, IP, &[3, 4, 192, 168, 76, 254, 51, 4, 0, 0, 28, 32]), XID, MAC).unwrap();
        let m = w::merge_renewal(&old, &ack);
        assert_eq!(m.router, Some([192, 168, 76, 254]));
        assert_eq!(m.dns, old.dns);
        assert_eq!(m.netmask, old.netmask);
        assert_eq!(m.lease_secs, 7200);
        assert_eq!(m.ip, IP);
    }

    #[test]
    fn request_forms_follow_rfc2131_table5() {
        let enc = |m: &w::Message| {
            let mut p = [0u8; w::DHCP_PAYLOAD_LEN];
            w::encode_payload(m, &mut p);
            p
        };
        let sel = enc(&w::request(w::RequestKind::Selecting { offered: IP, server: SRV }, XID, MAC));
        assert_eq!(&sel[12..16], &[0; 4]);
        assert_eq!(w::find_option(&sel, 50), Some(&IP[..]));
        assert_eq!(w::find_option(&sel, 54), Some(&SRV[..]));
        assert_eq!(&sel[10..12], &[0x80, 0x00]);
        assert_eq!(w::find_option(&sel, 53), Some(&[w::DHCP_REQUEST][..]));
        let prl = w::find_option(&sel, 55).unwrap();
        for c in [1u8, 3, 6, 42, 51, 54, 58, 59] {
            assert!(prl.contains(&c), "parameter request list lacks {c}");
        }

        let reboot = enc(&w::request(w::RequestKind::InitReboot { ip: IP }, XID, MAC));
        assert_eq!(&reboot[12..16], &[0; 4]);
        assert_eq!(w::find_option(&reboot, 50), Some(&IP[..]));
        assert_eq!(w::find_option(&reboot, 54), None);

        for kind in [w::RequestKind::Renewing { ip: IP }, w::RequestKind::Rebinding { ip: IP }] {
            let p = enc(&w::request(kind, XID, MAC));
            assert_eq!(&p[12..16], &IP, "{kind:?}: ciaddr MUST be the leased address");
            assert_eq!(w::find_option(&p, 50), None, "{kind:?}: option 50 MUST NOT be sent");
            assert_eq!(w::find_option(&p, 54), None, "{kind:?}: option 54 MUST NOT be sent");
            assert_eq!(&p[10..12], &[0, 0], "{kind:?}: client has an address; no broadcast flag");
        }
    }

    #[test]
    fn decline_and_release_forms() {
        let mut p = [0u8; w::DHCP_PAYLOAD_LEN];
        w::encode_payload(&w::decline(XID, MAC, IP, SRV), &mut p);
        assert_eq!(w::find_option(&p, 53), Some(&[w::DHCP_DECLINE][..]));
        assert_eq!(&p[12..16], &[0; 4]);
        assert_eq!(w::find_option(&p, 50), Some(&IP[..]));
        assert_eq!(w::find_option(&p, 54), Some(&SRV[..]));
        assert_eq!(w::find_option(&p, 55), None);

        w::encode_payload(&w::release(XID, MAC, IP, SRV), &mut p);
        assert_eq!(w::find_option(&p, 53), Some(&[w::DHCP_RELEASE][..]));
        assert_eq!(&p[12..16], &IP);
        assert_eq!(w::find_option(&p, 50), None);
        assert_eq!(w::find_option(&p, 54), Some(&SRV[..]));
        assert_eq!(w::find_option(&p, 55), None);
    }

    #[test]
    fn lease_times_defaults_and_sanitising() {
        let d = w::lease_times(3600, 0, 0);
        assert_eq!((d.t1, d.t2, d.expiry), (1800, 3150, 3600));
        let s = w::lease_times(86_400, 43_200, 75_600);
        assert_eq!((s.t1, s.t2, s.expiry), (43_200, 75_600, 86_400));
        let bad = w::lease_times(3600, 3000, 2000);
        assert_eq!((bad.t1, bad.t2), (1800, 3150), "T1 >= T2 → defaults");
        let zero = w::lease_times(0, 0, 0);
        assert_eq!(zero.expiry, 3600, "missing option 51 → DEFAULT_LEASE_SECS");
        let tiny = w::lease_times(1, 0, 0);
        assert_eq!((tiny.t1, tiny.t2, tiny.expiry), (30, 52, 60), "clamped to MIN_LEASE_SECS");
        let inf = w::lease_times(w::INFINITE_LEASE, 0, 0);
        assert_eq!((inf.t1, inf.t2, inf.expiry), (u64::MAX, u64::MAX, u64::MAX));
    }

    #[test]
    fn lease_phase_boundaries() {
        let t = w::lease_times(3600, 0, 0);
        assert_eq!(w::lease_phase(0, &t), w::LeasePhase::Bound);
        assert_eq!(w::lease_phase(1799, &t), w::LeasePhase::Bound);
        assert_eq!(w::lease_phase(1800, &t), w::LeasePhase::Renewing);
        assert_eq!(w::lease_phase(3149, &t), w::LeasePhase::Renewing);
        assert_eq!(w::lease_phase(3150, &t), w::LeasePhase::Rebinding);
        assert_eq!(w::lease_phase(3600, &t), w::LeasePhase::Expired);
        let inf = w::lease_times(w::INFINITE_LEASE, 0, 0);
        assert_eq!(w::lease_phase(u64::MAX - 1, &inf), w::LeasePhase::Bound);
        assert_eq!(w::LeasePhase::Rebinding.as_str(), "rebinding");
    }

    #[test]
    fn selecting_backoff_is_capped() {
        let got: Vec<u64> = [0u32, 1, 2, 3, 4, 5, 9, u32::MAX].iter().map(|&a| w::selecting_backoff_secs(a)).collect();
        assert_eq!(got, vec![0, 30, 60, 120, 240, 300, 300, 300]);
    }

    #[test]
    fn frames_are_well_formed() {
        let mut payload = [0u8; w::DHCP_PAYLOAD_LEN];
        w::encode_payload(&w::discover(XID, MAC), &mut payload);
        let mut out = [0u8; w::DHCP_FRAME_LEN];
        let a = w::FrameAddrs { src_mac: MAC, dst_mac: [0xff; 6], src_ip: [0; 4], dst_ip: [255; 4] };
        let n = w::encode_frame(&a, &payload, &mut out).unwrap();
        assert_eq!(n, w::DHCP_FRAME_LEN);
        assert_eq!(&out[0..6], &[0xff; 6]);
        assert!(ip_header_ok(&out[14..34]));
        assert_eq!(&out[26..30], &[0; 4]);
        assert_eq!(&out[30..34], &[255; 4]);
        assert_eq!(&out[34..38], &[0, 68, 0, 67]);

        let u = w::FrameAddrs { src_mac: MAC, dst_mac: [0x52, 0x55, 0xc0, 0xa8, 0x4c, 0x02], src_ip: IP, dst_ip: SRV };
        let n = w::encode_frame(&u, &payload, &mut out).unwrap();
        assert_eq!(&out[26..30], &IP);
        assert_eq!(&out[30..34], &SRV);
        assert!(ip_header_ok(&out[14..34]));
        assert!(w::encode_frame(&u, &payload, &mut out[..n - 1]).is_none(), "short buffer refused");
    }
}
```

- [ ] **Step 2: Run the tests and confirm they fail.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin dhcp_wire_tests`
Expected: `file not found for module 'kernel_dhcp_wire'`.

- [ ] **Step 3: Implement `src/kernel/dhcp_wire.rs`.**

```rust
//! Pure DHCPv4 wire format and lease arithmetic (RFC 2131, RFC 2132) for
//! `kernel::dhcp`.  No kernel imports: `tests/kernel_unit_tests.rs`
//! `#[path]`-mounts this file, which gives DHCP option parsing its first
//! executed tests (gap review 2026-09-29 networking-13/23 — the old parser
//! read options 53/54/3/6/51 only and discarded the netmask it requested,
//! and renew/rebind sent the SELECTING message form).
//!
//! References: RFC 2131 §4.3.2 + Table 5 (per-state REQUEST fields),
//! §4.4.5 (T1/T2/expiry), RFC 2132 §3.3 (option 1), §3.5 (3), §3.8 (6),
//! §8.3 (42), §9.2 (51, 0xFFFFFFFF = infinite), §9.11/§9.12 (58/59).
//! https://www.rfc-editor.org/rfc/rfc2131  https://www.rfc-editor.org/rfc/rfc2132

pub const ETH_HDR: usize = 14;
pub const IP_HDR: usize = 20;
pub const UDP_HDR: usize = 8;
const ET_IPV4: u16 = 0x0800;
const IPPROTO_UDP: u8 = 17;
pub const DHCP_CLIENT_PORT: u16 = 68;
pub const DHCP_SERVER_PORT: u16 = 67;

pub const DHCP_DISCOVER: u8 = 1;
pub const DHCP_OFFER: u8 = 2;
pub const DHCP_REQUEST: u8 = 3;
pub const DHCP_DECLINE: u8 = 4;
pub const DHCP_ACK: u8 = 5;
pub const DHCP_NAK: u8 = 6;
pub const DHCP_RELEASE: u8 = 7;

pub const DHCP_COOKIE: [u8; 4] = [99, 130, 83, 99];
pub const DHCP_PAYLOAD_LEN: usize = 300;
pub const DHCP_FRAME_LEN: usize = ETH_HDR + IP_HDR + UDP_HDR + DHCP_PAYLOAD_LEN;
pub const MAX_DNS: usize = 2;
pub const MAX_NTP: usize = 2;
pub const INFINITE_LEASE: u32 = u32::MAX;
/// Server omitted option 51.
pub const DEFAULT_LEASE_SECS: u32 = 3600;
/// Floor for hostile/broken 1-second leases (renewal storm guard).
pub const MIN_LEASE_SECS: u32 = 60;

/// Fields we use from one OFFER/ACK/NAK.  `None`/0 = option absent.
#[derive(Copy, Clone, PartialEq, Eq, Debug, Default)]
pub struct ParsedReply {
    pub msg_type: u8,
    pub yiaddr: [u8; 4],
    pub server_id: [u8; 4],
    pub netmask: Option<[u8; 4]>,
    pub router: Option<[u8; 4]>,
    pub dns: [Option<[u8; 4]>; MAX_DNS],
    pub ntp: [Option<[u8; 4]>; MAX_NTP],
    pub lease_secs: u32,
    pub t1_secs: u32,
    pub t2_secs: u32,
}

/// A bound lease.  `netmask` is always set (classful default when the
/// server omitted option 1); `t1_secs`/`t2_secs` 0 = RFC defaults.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct DhcpLease {
    pub ip: [u8; 4],
    pub netmask: [u8; 4],
    pub router: Option<[u8; 4]>,
    pub dns: [Option<[u8; 4]>; MAX_DNS],
    pub ntp: [Option<[u8; 4]>; MAX_NTP],
    pub server_id: [u8; 4],
    pub lease_secs: u32,
    pub t1_secs: u32,
    pub t2_secs: u32,
}

impl DhcpLease {
    pub const EMPTY: DhcpLease = DhcpLease {
        ip: [0; 4],
        netmask: [0; 4],
        router: None,
        dns: [None, None],
        ntp: [None, None],
        server_id: [0; 4],
        lease_secs: 0,
        t1_secs: 0,
        t2_secs: 0,
    };
}

fn usable_unicast(ip: [u8; 4]) -> bool {
    ip != [0; 4] && ip[0] != 0 && ip[0] != 127 && ip[0] < 224
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

/// Up to N usable unicast IPv4 addresses from an address-list option.
fn read_ip_list<const N: usize>(data: &[u8]) -> [Option<[u8; 4]>; N] {
    let mut out = [None; N];
    let mut k = 0;
    for chunk in data.chunks_exact(4) {
        if k == N {
            break;
        }
        let ip = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if usable_unicast(ip) {
            out[k] = Some(ip);
            k += 1;
        }
    }
    out
}

/// Parse one server→client DHCP frame addressed to (`xid`, `mac`).
pub fn parse_reply(frame: &[u8], xid: u32, mac: [u8; 6]) -> Option<ParsedReply> {
    if frame.len() < ETH_HDR + IP_HDR + UDP_HDR + 240 {
        return None;
    }
    if u16::from_be_bytes([frame[12], frame[13]]) != ET_IPV4 {
        return None;
    }
    let ip = &frame[ETH_HDR..];
    let ihl = ((ip[0] & 0x0F) as usize) * 4;
    if ihl < IP_HDR || frame.len() < ETH_HDR + ihl + UDP_HDR + 240 || ip[9] != IPPROTO_UDP {
        return None;
    }
    let udp_off = ETH_HDR + ihl;
    let udp = &frame[udp_off..];
    if u16::from_be_bytes([udp[0], udp[1]]) != DHCP_SERVER_PORT
        || u16::from_be_bytes([udp[2], udp[3]]) != DHCP_CLIENT_PORT
    {
        return None;
    }
    let udp_len = u16::from_be_bytes([udp[4], udp[5]]) as usize;
    if udp_len < UDP_HDR + 240 || udp_off + udp_len > frame.len() {
        return None;
    }
    let dhcp = &udp[UDP_HDR..udp_len];
    if dhcp[0] != 2 || dhcp[1] != 1 || dhcp[2] != 6 {
        return None;
    }
    if be32(&dhcp[4..8]) != xid || dhcp[28..34] != mac || dhcp[236..240] != DHCP_COOKIE {
        return None;
    }

    let mut r = ParsedReply {
        yiaddr: [dhcp[16], dhcp[17], dhcp[18], dhcp[19]],
        ..ParsedReply::default()
    };
    let mut i = 240usize;
    while i < dhcp.len() {
        let code = dhcp[i];
        i += 1;
        if code == 0 {
            continue;
        }
        if code == 255 || i >= dhcp.len() {
            break;
        }
        let len = dhcp[i] as usize;
        i += 1;
        if i + len > dhcp.len() {
            break; // truncated option: keep what we already have
        }
        let v = &dhcp[i..i + len];
        match code {
            53 if len >= 1 => r.msg_type = v[0],
            54 if len >= 4 => r.server_id.copy_from_slice(&v[..4]),
            1 if len == 4 => r.netmask = Some([v[0], v[1], v[2], v[3]]),
            3 if len >= 4 => r.router = read_ip_list::<1>(v)[0],
            6 if len >= 4 => r.dns = read_ip_list::<MAX_DNS>(v),
            42 if len >= 4 => r.ntp = read_ip_list::<MAX_NTP>(v),
            51 if len >= 4 => r.lease_secs = be32(v),
            58 if len >= 4 => r.t1_secs = be32(v),
            59 if len >= 4 => r.t2_secs = be32(v),
            _ => {}
        }
        i += len;
    }
    Some(r)
}

/// RFC 791 class default for a lease without option 1 (RFC 2132 §3.3 makes
/// it optional) — the same fallback as Linux net/ipv4/ipconfig.c
/// (`IN_CLASSA/B/C` defaults):
/// https://github.com/torvalds/linux/blob/master/net/ipv4/ipconfig.c
pub fn classful_mask(addr: [u8; 4]) -> [u8; 4] {
    match addr[0] {
        0..=127 => [255, 0, 0, 0],
        128..=191 => [255, 255, 0, 0],
        _ => [255, 255, 255, 0],
    }
}

/// Build the lease from the ACK, filling anything the ACK omitted from the
/// OFFER (servers commonly repeat only some options in the ACK).
pub fn lease_from(offer: Option<&ParsedReply>, ack: &ParsedReply) -> Option<DhcpLease> {
    if !usable_unicast(ack.yiaddr) {
        return None;
    }
    let o = offer.copied().unwrap_or_default();
    let nz = |a: u32, b: u32| if a != 0 { a } else { b };
    Some(DhcpLease {
        ip: ack.yiaddr,
        netmask: ack.netmask.or(o.netmask).unwrap_or_else(|| classful_mask(ack.yiaddr)),
        router: ack.router.or(o.router),
        dns: if ack.dns[0].is_some() { ack.dns } else { o.dns },
        ntp: if ack.ntp[0].is_some() { ack.ntp } else { o.ntp },
        server_id: if ack.server_id != [0; 4] { ack.server_id } else { o.server_id },
        lease_secs: nz(ack.lease_secs, o.lease_secs),
        t1_secs: nz(ack.t1_secs, o.t1_secs),
        t2_secs: nz(ack.t2_secs, o.t2_secs),
    })
}

/// Apply a RENEWING/REBINDING/INIT-REBOOT ACK to the current lease: fields
/// present in the ACK win, absent ones are kept.  A changed router or mask
/// here is how a mid-lease network change reaches `net::set_ipv4_config`.
pub fn merge_renewal(old: &DhcpLease, ack: &ParsedReply) -> DhcpLease {
    let mut l = *old;
    if usable_unicast(ack.yiaddr) {
        l.ip = ack.yiaddr;
    }
    if let Some(m) = ack.netmask {
        l.netmask = m;
    }
    if ack.router.is_some() {
        l.router = ack.router;
    }
    if ack.dns[0].is_some() {
        l.dns = ack.dns;
    }
    if ack.ntp[0].is_some() {
        l.ntp = ack.ntp;
    }
    if ack.server_id != [0; 4] {
        l.server_id = ack.server_id;
    }
    if ack.lease_secs != 0 {
        l.lease_secs = ack.lease_secs;
    }
    l.t1_secs = ack.t1_secs;
    l.t2_secs = ack.t2_secs;
    l
}

/// Which RFC 2131 §4.3.2 client state a DHCPREQUEST is sent from.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RequestKind {
    /// After an OFFER: ciaddr 0, option 50 + 54, broadcast.
    Selecting { offered: [u8; 4], server: [u8; 4] },
    /// Link came back with a still-valid lease: ciaddr 0, option 50, no 54.
    InitReboot { ip: [u8; 4] },
    /// T1: ciaddr = ip, no 50/54, unicast to the leasing server.
    Renewing { ip: [u8; 4] },
    /// T2: ciaddr = ip, no 50/54, broadcast.
    Rebinding { ip: [u8; 4] },
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Message {
    pub msg_type: u8,
    pub xid: u32,
    pub mac: [u8; 6],
    pub ciaddr: [u8; 4],
    pub requested_ip: Option<[u8; 4]>,
    pub server_id: Option<[u8; 4]>,
    pub broadcast_flag: bool,
}

pub fn discover(xid: u32, mac: [u8; 6]) -> Message {
    Message {
        msg_type: DHCP_DISCOVER,
        xid,
        mac,
        ciaddr: [0; 4],
        requested_ip: None,
        server_id: None,
        broadcast_flag: true,
    }
}

pub fn request(kind: RequestKind, xid: u32, mac: [u8; 6]) -> Message {
    let base = Message {
        msg_type: DHCP_REQUEST,
        xid,
        mac,
        ciaddr: [0; 4],
        requested_ip: None,
        server_id: None,
        broadcast_flag: true,
    };
    match kind {
        RequestKind::Selecting { offered, server } => Message {
            requested_ip: Some(offered),
            server_id: if server != [0; 4] { Some(server) } else { None },
            ..base
        },
        RequestKind::InitReboot { ip } => Message {
            requested_ip: Some(ip),
            ..base
        },
        RequestKind::Renewing { ip } | RequestKind::Rebinding { ip } => Message {
            ciaddr: ip,
            broadcast_flag: false,
            ..base
        },
    }
}

/// RFC 2131 §4.4.1 / Table 5: DECLINE carries the refused address in
/// option 50 and the server id; no parameter request list.
pub fn decline(xid: u32, mac: [u8; 6], ip: [u8; 4], server: [u8; 4]) -> Message {
    Message {
        msg_type: DHCP_DECLINE,
        xid,
        mac,
        ciaddr: [0; 4],
        requested_ip: Some(ip),
        server_id: Some(server),
        broadcast_flag: true,
    }
}

/// RFC 2131 §4.4.6 / Table 5: RELEASE carries ciaddr + server id only.
pub fn release(xid: u32, mac: [u8; 6], ip: [u8; 4], server: [u8; 4]) -> Message {
    Message {
        msg_type: DHCP_RELEASE,
        xid,
        mac,
        ciaddr: ip,
        requested_ip: None,
        server_id: Some(server),
        broadcast_flag: false,
    }
}

/// Parameter request list: mask, router, DNS, NTP, lease, server id, T1, T2.
const PARAM_REQUEST_LIST: [u8; 8] = [1, 3, 6, 42, 51, 54, 58, 59];

pub fn encode_payload(m: &Message, out: &mut [u8; DHCP_PAYLOAD_LEN]) {
    out.fill(0);
    out[0] = 1; // BOOTREQUEST
    out[1] = 1; // htype Ethernet
    out[2] = 6; // hlen
    out[4..8].copy_from_slice(&m.xid.to_be_bytes());
    if m.broadcast_flag {
        out[10..12].copy_from_slice(&0x8000u16.to_be_bytes());
    }
    out[12..16].copy_from_slice(&m.ciaddr);
    out[28..34].copy_from_slice(&m.mac);
    out[236..240].copy_from_slice(&DHCP_COOKIE);
    let mut i = 240usize;
    out[i..i + 3].copy_from_slice(&[53, 1, m.msg_type]);
    i += 3;
    out[i] = 61; // client identifier: htype + MAC
    out[i + 1] = 7;
    out[i + 2] = 1;
    out[i + 3..i + 9].copy_from_slice(&m.mac);
    i += 9;
    if let Some(ip) = m.requested_ip {
        out[i] = 50;
        out[i + 1] = 4;
        out[i + 2..i + 6].copy_from_slice(&ip);
        i += 6;
    }
    if let Some(s) = m.server_id {
        out[i] = 54;
        out[i + 1] = 4;
        out[i + 2..i + 6].copy_from_slice(&s);
        i += 6;
    }
    if m.msg_type == DHCP_DISCOVER || m.msg_type == DHCP_REQUEST {
        out[i] = 55;
        out[i + 1] = PARAM_REQUEST_LIST.len() as u8;
        out[i + 2..i + 2 + PARAM_REQUEST_LIST.len()].copy_from_slice(&PARAM_REQUEST_LIST);
        i += 2 + PARAM_REQUEST_LIST.len();
    }
    out[i] = 255;
}

/// Value of option `code` in an encoded client payload (tests + diagnostics).
pub fn find_option(payload: &[u8], code: u8) -> Option<&[u8]> {
    let mut i = 240usize;
    while i < payload.len() {
        let c = payload[i];
        if c == 255 {
            return None;
        }
        if c == 0 {
            i += 1;
            continue;
        }
        let len = *payload.get(i + 1)? as usize;
        let v = payload.get(i + 2..i + 2 + len)?;
        if c == code {
            return Some(v);
        }
        i += 2 + len;
    }
    None
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct FrameAddrs {
    pub src_mac: [u8; 6],
    pub dst_mac: [u8; 6],
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
}

fn ip_checksum(hdr: &[u8; IP_HDR]) -> u16 {
    let mut sum: u32 = 0;
    for i in (0..IP_HDR).step_by(2) {
        sum += u32::from(u16::from_be_bytes([hdr[i], hdr[i + 1]]));
    }
    while sum >> 16 != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Ethernet/IPv4/UDP(68→67) framing; UDP checksum 0 (optional for IPv4).
pub fn encode_frame(a: &FrameAddrs, payload: &[u8; DHCP_PAYLOAD_LEN], out: &mut [u8]) -> Option<usize> {
    let udp_len = UDP_HDR + payload.len();
    let ip_len = IP_HDR + udp_len;
    let frame_len = ETH_HDR + ip_len;
    if frame_len > out.len() {
        return None;
    }
    out[..6].copy_from_slice(&a.dst_mac);
    out[6..12].copy_from_slice(&a.src_mac);
    out[12..14].copy_from_slice(&ET_IPV4.to_be_bytes());
    let mut ip = [0u8; IP_HDR];
    ip[0] = 0x45;
    ip[2..4].copy_from_slice(&(ip_len as u16).to_be_bytes());
    ip[8] = 64;
    ip[9] = IPPROTO_UDP;
    ip[12..16].copy_from_slice(&a.src_ip);
    ip[16..20].copy_from_slice(&a.dst_ip);
    let ck = ip_checksum(&ip);
    ip[10..12].copy_from_slice(&ck.to_be_bytes());
    out[ETH_HDR..ETH_HDR + IP_HDR].copy_from_slice(&ip);
    let u = ETH_HDR + IP_HDR;
    out[u..u + 2].copy_from_slice(&DHCP_CLIENT_PORT.to_be_bytes());
    out[u + 2..u + 4].copy_from_slice(&DHCP_SERVER_PORT.to_be_bytes());
    out[u + 4..u + 6].copy_from_slice(&(udp_len as u16).to_be_bytes());
    out[u + 6..u + 8].copy_from_slice(&[0, 0]);
    out[u + UDP_HDR..u + UDP_HDR + payload.len()].copy_from_slice(payload);
    Some(frame_len)
}

/// Seconds after binding at which RENEWING, REBINDING and expiry begin.
/// `u64::MAX` = never (infinite lease).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct LeaseTimes {
    pub t1: u64,
    pub t2: u64,
    pub expiry: u64,
}

pub fn lease_times(lease_secs: u32, t1_secs: u32, t2_secs: u32) -> LeaseTimes {
    if lease_secs == INFINITE_LEASE {
        return LeaseTimes { t1: u64::MAX, t2: u64::MAX, expiry: u64::MAX };
    }
    let raw = if lease_secs == 0 { DEFAULT_LEASE_SECS } else { lease_secs };
    let lease = u64::from(raw.max(MIN_LEASE_SECS));
    let (def_t1, def_t2) = (lease / 2, lease * 7 / 8);
    let t1 = if t1_secs == 0 { def_t1 } else { u64::from(t1_secs) };
    let t2 = if t2_secs == 0 { def_t2 } else { u64::from(t2_secs) };
    // RFC 2131 §4.4.5 requires T1 < T2 < lease; a server that violates it
    // gets the defaults instead of a renewal schedule it made up.
    if t1 < t2 && t2 < lease {
        LeaseTimes { t1, t2, expiry: lease }
    } else {
        LeaseTimes { t1: def_t1, t2: def_t2, expiry: lease }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum LeasePhase {
    Bound,
    Renewing,
    Rebinding,
    Expired,
}

impl LeasePhase {
    pub fn as_str(self) -> &'static str {
        match self {
            LeasePhase::Bound => "bound",
            LeasePhase::Renewing => "renewing",
            LeasePhase::Rebinding => "rebinding",
            LeasePhase::Expired => "expired",
        }
    }
}

pub fn lease_phase(elapsed_secs: u64, t: &LeaseTimes) -> LeasePhase {
    if elapsed_secs >= t.expiry {
        LeasePhase::Expired
    } else if elapsed_secs >= t.t2 {
        LeasePhase::Rebinding
    } else if elapsed_secs >= t.t1 {
        LeasePhase::Renewing
    } else {
        LeasePhase::Bound
    }
}

/// Delay before background DISCOVER attempt `attempt` (0 = immediately):
/// 30 s doubling to a 5-minute cap, so a board with no DHCP server does not
/// broadcast-storm a clinical VLAN.
pub fn selecting_backoff_secs(attempt: u32) -> u64 {
    if attempt == 0 {
        return 0;
    }
    (30u64 << (attempt - 1).min(4)).min(300)
}
```

In `src/kernel/mod.rs`, add `pub mod dhcp_wire;` right after `pub mod dhcp;` (line 39).

- [ ] **Step 4: Run the tests and confirm they pass.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin dhcp_wire_tests`
Expected: `test result: ok. 17 passed; 0 failed`.

- [ ] **Step 5: Commit.**

```bash
git add src/kernel/dhcp_wire.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(dhcp): pure RFC 2131/2132 wire format with option 1/3/6/42/58/59

Host-tested parser (truncation-safe, drops unusable router/DNS values),
Table-5-correct REQUEST forms per client state, DECLINE/RELEASE, lease
T1/T2 sanitising incl. infinite and 1-second leases, selecting backoff.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 4: Route by the installed IPv4 config: DHCP lease install, next-hop ARP, no 10.0.2.2

This is the core deliverable. When it lands, a DHCP lease on any subnet produces working outbound TCP, ping and gateway ARP.

**Files:**
- Modify: `src/kernel/net.rs` (header 1-12; imports after line 32; `NetState` 392-396; 438-530 from `send_gratuitous_arp` through `gw_mac`; 730-806 ARP; 1593-1623 `ClientPool`; delete 1631-1702; `tcp_connect` 1728-1793; `poll_clients` 1944-1956; `ping_send` 2012-2079)
- Modify: `src/kernel/dhcp.rs` (rewrite lines 1-419 up to the `// ── Lease renewal (T1/T2/expiry)` marker; three surgical edits below the marker)
- Create: `src/kernel/netcfg.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod netcfg;` after `pub mod net_route;`)
- Modify: `src/main.rs` (3711-3763 bring-up; 3788-3790 ARP-prime comment; 552-554 service loop)
- Modify: `src/kernel/cli.rs` (`handle_ping_command`, anchor `if !kernel::net::ping_send(ip, id, seq) {`)
- Test: `tests/kernel_unit_tests.rs` (append the module `net_source_guards`)

**Interfaces:**
- Consumes: `net_route::{Ipv4Config, ConfigSource, NextHop, ArpCache, ArpLookup, ArpUpdate, validate, next_hop, arp_action_for_change, ArpAction, build_arp_frame, ARP_OP_REQUEST, ARP_OP_REPLY, format_ipv4, format_mac, describe}` (Tasks 1-2); `dhcp_wire::*` (Task 3).
- Produces (C-NET): `net::{ipv4_config, ipv4_config_source, set_ipv4_config, next_hop, resolve_mac, resolve_dst_mac_blocking, cached_mac, gw_mac, refresh_gateway_arp, PingError}`; `dhcp::{bind, lease_config, DhcpLease}` (re-export); `netcfg::{boot_bring_up, poll}`. Removed: `net::set_our_ip`, `net::arp_unlock_for_dhcp_renew`.

- [ ] **Step 1: Write the failing source guards** (append to `tests/kernel_unit_tests.rs`).

```rust
mod net_source_guards {
    //! Source-level guards for kernel files that cannot be host-mounted
    //! (MMIO / kernel globals).  Same precedent as
    //! `identity_map_excludes_the_bl31_secure_carveout`.
    const NET_RS: &str = include_str!("../src/kernel/net.rs");
    const DHCP_RS: &str = include_str!("../src/kernel/dhcp.rs");
    const MAIN_RS: &str = include_str!("../src/main.rs");

    #[test]
    fn net_rs_has_no_qemu_gateway_literal() {
        assert!(
            !NET_RS.contains("10, 0, 2, 2"),
            "net.rs must route by Ipv4Config, not QEMU SLiRP's 10.0.2.2 (gap review networking-01)"
        );
        assert!(!NET_RS.contains("GW_MAC"), "single-entry GW_MAC cache replaced by net_route::ArpCache");
        assert!(
            !NET_RS.contains("use broadcast as placeholder"),
            "an unresolved next hop must never be replaced by ff:ff:ff:ff:ff:ff"
        );
    }

    #[test]
    fn dhcp_parsing_lives_in_dhcp_wire() {
        assert!(!DHCP_RS.contains("fn parse_reply("));
        assert!(DHCP_RS.contains("wire::parse_reply("));
        assert!(DHCP_RS.contains("net::set_ipv4_config("));
    }

    #[test]
    fn main_rs_installs_config_through_netcfg() {
        assert!(MAIN_RS.contains("kernel::netcfg::boot_bring_up()"));
        assert!(MAIN_RS.contains("kernel::netcfg::poll();"));
        assert!(!MAIN_RS.contains("set_our_ip"));
        assert!(!MAIN_RS.contains("using static 10.0.2.15"));
    }
}
```

- [ ] **Step 2: Run the guards and confirm they fail.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_source_guards`
Expected: 3 failed, with panic messages naming 10.0.2.2, `fn parse_reply(` and `netcfg::boot_bring_up`.

- [ ] **Step 3: net.rs: header, imports, state.**

Replace the first comment paragraph (lines 1-7, `// Minimal ARP + IPv4 + TCP stack for NexusAI OS` through `//   • TCP server     (SYN → SYN-ACK → ESTABLISHED, data rx/tx, FIN teardown)`) with:

```rust
// Minimal ARP + IPv4 + TCP stack for NexusAI OS
//
// No external dependencies.  Designed for bare-metal, single-threaded use on
// QEMU virt (virtio-net) and the Orange Pi 5B (GMAC1).  Provides:
//   • ARP responder + solicited-only neighbour cache (net_route::ArpCache)
//   • IPv4 framing with an on-link/off-link next-hop decision taken from the
//     installed Ipv4Config (DHCP options 1/3/6 or persisted static config).
//     Until 2026-09 every outbound frame went to QEMU SLiRP's literal
//     10.0.2.2, so device-originated traffic died on any real LAN while
//     inbound SSH still worked (gap review networking-01/03).
//   • TCP server + client (SYN → SYN-ACK → ESTABLISHED, data rx/tx, FIN teardown)
```

After `use crate::kernel::{firewall, logging};` (line 32) insert:

```rust
use crate::kernel::net_route::{self, ArpLookup, ArpUpdate, NextHop};

/// C-NET: the IPv4 configuration model lives in the pure, host-tested
/// `net_route`; re-exported so consumers write `net::Ipv4Config`.
pub use crate::kernel::net_route::{ConfigSource, Ipv4Config};
```

Replace `pub(crate) struct NetState { device: NicDevice, our_mac: [u8; 6], our_ip: [u8; 4], }` (lines 392-396) with:

```rust
pub(crate) struct NetState {
    device: NicDevice,
    our_mac: [u8; 6],
    /// Mirrors `cfg.addr`; kept as its own field because the TCP/ICMP hot
    /// paths read it on every frame.
    our_ip: [u8; 4],
    /// Installed IPv4 configuration (C-NET).  Written only by
    /// `set_ipv4_config`.
    cfg: Ipv4Config,
    cfg_src: ConfigSource,
    /// Neighbour cache: the pinned default gateway plus on-link peers.
    arp: net_route::ArpCache,
}
```

- [ ] **Step 4: net.rs: replace the region from `pub fn send_gratuitous_arp() {` through the end of `pub fn gw_mac()`** (lines 438-530). The replacement covers `send_gratuitous_arp`, `init`, `is_up`, `our_ip`, the removed `set_our_ip`, `our_mac` and `gw_mac`:

```rust
fn net_state() -> Option<&'static mut NetState> {
    unsafe {
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        if ptr.is_null() {
            None
        } else {
            Some(&mut *ptr)
        }
    }
}

/// Milliseconds on the arch counter (monotonic, not wall-clock).  ARP
/// ageing and link polling need relative time only.
fn now_ms() -> u64 {
    let freq = crate::arch::aarch64::counter_frequency_hz().max(1);
    let t = crate::arch::aarch64::counter_value();
    (t / freq).saturating_mul(1000) + (t % freq).saturating_mul(1000) / freq
}

/// Historical name kept for its call sites (main.rs boot, dns.rs): sends an
/// ARP *request* for the configured default gateway so its MAC is cached
/// before the first outbound flow.  It is not an RFC 5227 announcement.
/// Until 2026-09 it ARPed QEMU SLiRP's 10.0.2.2 unconditionally.
pub fn send_gratuitous_arp() {
    if let Some(g) = ipv4_config().gateway {
        let _ = resolve_mac(g);
    }
}

pub fn init(our_ip: [u8; 4]) -> bool {
    let device = match nic::probe() {
        Some(d) => d,
        None => return false,
    };
    let our_mac = device.mac;
    let cfg = Ipv4Config {
        addr: our_ip,
        ..Ipv4Config::UNSET
    };
    unsafe {
        let boxed = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(NetState {
            device,
            our_mac,
            our_ip,
            cfg,
            cfg_src: ConfigSource::None,
            arp: net_route::ArpCache::new(),
        }));
        core::ptr::write_volatile(core::ptr::addr_of_mut!(NET), boxed);
    }
    true
}

pub fn is_up() -> bool {
    unsafe {
        // Use read_volatile to bypass any compiler caching
        let ptr = core::ptr::read_volatile(core::ptr::addr_of!(NET));
        !ptr.is_null()
    }
}

pub fn our_ip() -> [u8; 4] {
    net_state().map_or([0; 4], |n| n.our_ip)
}

pub fn our_mac() -> [u8; 6] {
    net_state().map_or([0; 6], |n| n.our_mac)
}

/// Installed IPv4 configuration (C-NET).
pub fn ipv4_config() -> Ipv4Config {
    net_state().map_or(Ipv4Config::UNSET, |n| n.cfg)
}

pub fn ipv4_config_source() -> ConfigSource {
    net_state().map_or(ConfigSource::None, |n| n.cfg_src)
}

/// Install a new IPv4 configuration (DHCP bind/renew, static config, lease
/// relinquish).  Anything `net_route::validate` refuses is rejected; the only
/// exception is the explicit unconfigure `(Ipv4Config::UNSET, ConfigSource::None)`.
/// The neighbour cache follows the change: an address/netmask change clears
/// it, a gateway change moves the pin.
pub fn set_ipv4_config(cfg: Ipv4Config, src: ConfigSource) -> bool {
    let Some(net) = net_state() else {
        return false;
    };
    let unconfigure = src == ConfigSource::None && cfg == Ipv4Config::UNSET;
    if !unconfigure && net_route::validate(&cfg).is_err() {
        return false;
    }
    let now = now_ms();
    match net_route::arp_action_for_change(&net.cfg, &cfg) {
        net_route::ArpAction::Keep => {}
        net_route::ArpAction::FlushAll => net.arp.clear(),
        net_route::ArpAction::Repin { old, .. } => {
            if let Some(o) = old {
                net.arp.invalidate(o);
            }
        }
    }
    net.cfg = cfg;
    net.cfg_src = src;
    net.our_ip = cfg.addr;
    if let Some(g) = cfg.gateway {
        net.arp.pin(g, now);
    }
    logging::log_network(
        crate::arch::aarch64::counter_value(),
        "net",
        "ipv4-config",
        &net_route::describe(&cfg, src),
        logging::LogOutcome::Info,
        src.as_str(),
    );
    true
}

/// On-link destination, or the default gateway for off-link ones.  `None`
/// for broadcasts (no ARP) and when there is no route.
pub fn next_hop(dst: [u8; 4]) -> Option<[u8; 4]> {
    match net_route::next_hop(&ipv4_config(), dst) {
        NextHop::Direct(ip) | NextHop::Gateway(ip) => Some(ip),
        NextHop::Broadcast | NextHop::NoRoute => None,
    }
}

/// MAC of a next-hop address: cache hit, or an ARP request goes out (rate
/// limited by the cache) and `None` is returned.
pub fn resolve_mac(next_hop_ip: [u8; 4]) -> Option<[u8; 6]> {
    let net = net_state()?;
    match net.arp.lookup(next_hop_ip, now_ms()) {
        ArpLookup::Hit(mac) => Some(mac),
        ArpLookup::SendRequest => {
            send_arp_request(net, next_hop_ip);
            None
        }
        ArpLookup::Pending | ArpLookup::Failed => None,
    }
}

/// Resolve the next-hop MAC for `dst`, pumping the stack until ARP answers,
/// the cache declares the hop failed, or `timeout_ms` passes.  Used by the
/// blocking UDP clients (DNS, NTP, DHCP renew, ping).
pub fn resolve_dst_mac_blocking(dst: [u8; 4], timeout_ms: u64) -> Option<[u8; 6]> {
    let hop = next_hop(dst)?;
    let start = now_ms();
    loop {
        if let Some(mac) = resolve_mac(hop) {
            return Some(mac);
        }
        let failed =
            net_state().map_or(true, |n| n.arp.state_of(hop) == net_route::ArpState::Failed);
        if failed || now_ms().saturating_sub(start) >= timeout_ms {
            return None;
        }
        poll();
        core::hint::spin_loop();
    }
}

/// Side-effect-free cache read.
pub fn cached_mac(ip: [u8; 4]) -> Option<[u8; 6]> {
    let net = net_state()?;
    net.arp.peek(ip, now_ms())
}

/// Compat wrapper (pre-2026-09 API): resolved MAC of the configured default
/// gateway.  Never triggers ARP.  New code: `resolve_dst_mac_blocking`.
pub fn gw_mac() -> Option<[u8; 6]> {
    cached_mac(ipv4_config().gateway?)
}

/// Re-resolve the pinned gateway (DHCP renew, link up): a solicited reply
/// may install a NEW router MAC (router replaced mid-lease — networking-03);
/// unsolicited changes stay rejected.
pub fn refresh_gateway_arp() {
    let Some(net) = net_state() else {
        return;
    };
    let Some(g) = net.cfg.gateway else {
        return;
    };
    if net.arp.begin_refresh(g, now_ms()) {
        send_arp_request(net, g);
    } else {
        let _ = resolve_mac(g);
    }
}
```

- [ ] **Step 5: net.rs: ARP handling.** Replace `fn handle_arp`, `fn send_arp_request` and `fn send_arp_reply` (lines 730-806) with:

```rust
fn handle_arp(net: &mut NetState, frame: &[u8], _src_mac: [u8; 6]) {
    if frame.len() < ETH_HDR + ARP_BODY {
        return;
    }
    let arp = &frame[ETH_HDR..];
    // Only Ethernet/IPv4 ARP
    if arp[0..2] != [0, 1] || arp[2..4] != [8, 0] {
        return;
    }
    let op = u16::from_be_bytes([arp[6], arp[7]]);
    let sender_mac = [arp[8], arp[9], arp[10], arp[11], arp[12], arp[13]];
    let sender_ip = [arp[14], arp[15], arp[16], arp[17]];
    let target_ip = [arp[24], arp[25], arp[26], arp[27]];

    // Neighbour-cache update (RFC 826 merge rule, restricted to addresses we
    // asked about — see net_route::ArpCache::on_arp).  Requests carry a
    // sender binding too, so they refresh/learn exactly like replies.
    if op == net_route::ARP_OP_REQUEST || op == net_route::ARP_OP_REPLY {
        match net.arp.on_arp(sender_ip, sender_mac, now_ms()) {
            ArpUpdate::RejectedMacChange => logging::log_network(
                crate::arch::aarch64::counter_value(),
                "arp",
                "mac-update-rejected",
                &alloc::format!(
                    "ip={} incoming={}",
                    net_route::format_ipv4(sender_ip),
                    net_route::format_mac(sender_mac)
                ),
                logging::LogOutcome::Denied,
                "arp-entry-locked",
            ),
            ArpUpdate::Replaced => logging::log_network(
                crate::arch::aarch64::counter_value(),
                "arp",
                "mac-replaced",
                &net_route::format_ipv4(sender_ip),
                logging::LogOutcome::Info,
                "solicited-refresh",
            ),
            _ => {}
        }
    }
    // Answer requests for our address — never while unconfigured (a DAD
    // probe for 0.0.0.0 must not get an answer from us).
    if op == net_route::ARP_OP_REQUEST && net.our_ip != [0; 4] && target_ip == net.our_ip {
        crate::kernel::logging::log_network(
            crate::arch::aarch64::counter_value(),
            "arp",
            "request",
            "reply-sent",
            crate::kernel::logging::LogOutcome::Info,
            "ok",
        );
        send_arp_reply(net, sender_mac, sender_ip);
    }
}

fn send_arp_request(net: &mut NetState, target_ip: [u8; 4]) {
    let pkt = net_route::build_arp_frame(
        net_route::ARP_OP_REQUEST,
        [0xff; 6],
        net.our_mac,
        net.our_ip,
        [0; 6],
        target_ip,
    );
    net.device.send_frame(&pkt);
}

fn send_arp_reply(net: &mut NetState, dst_mac: [u8; 6], dst_ip: [u8; 4]) {
    let pkt = net_route::build_arp_frame(
        net_route::ARP_OP_REPLY,
        dst_mac,
        net.our_mac,
        net.our_ip,
        dst_mac,
        dst_ip,
    );
    net.device.send_frame(&pkt);
}
```

- [ ] **Step 6: net.rs: client pool, removal of the GW_MAC cache, `tcp_connect`, `poll_clients`.**

In `struct ClientPool` add the field below `dst_macs`, and add the matching initialiser in `const fn new()`:

```rust
    /// Per-slot next hop (destination if on-link, else the gateway); the SYN
    /// waits in SynSent with dst_macs[slot] == [0; 6] until it resolves.
    next_hops: [[u8; 4]; MAX_TCP_CLIENT_CONNS],
```

```rust
            next_hops: [[0; 4]; MAX_TCP_CLIENT_CONNS],
```

Delete everything from `/// ARP cache for the default gateway (QEMU: 10.0.2.2).` down to the closing brace of `fn cache_arp_reply` (lines 1631-1702). That covers `GW_MAC`, `GW_MAC_OK`, `GW_MAC_LOCKED`, `arp_unlock_for_dhcp_renew` and `cache_arp_reply`. The lock semantics now live in `ArpCache::on_arp`.

Replace the whole `pub fn tcp_connect` body (keep its doc comment) with:

```rust
pub fn tcp_connect(dst_ip: [u8; 4], dst_port: u16) -> Option<usize> {
    // NET-001 backstop: deny early so no SYN is constructed or sent.
    if !crate::kernel::net_policy::NET_POLICY.is_ip_allowed(dst_ip) {
        crate::kernel::net_policy::audit_net_deny_ip(dst_ip);
        let _ = dst_port; // dst_port not part of the audit signature
        return None;
    }
    // On-link destinations are ARPed directly, off-link ones via the default
    // gateway (networking-01/03).  No route → no SYN at all.
    let Some(hop) = next_hop(dst_ip) else {
        logging::log_network(
            crate::arch::aarch64::counter_value(),
            "tcp",
            "connect-no-route",
            &net_route::format_ipv4(dst_ip),
            logging::LogOutcome::Failure,
            "no-route",
        );
        return None;
    };
    let net = net_state()?;
    let pool = client_pool();
    // Find a free slot
    let slot = pool
        .conns
        .iter()
        .position(|c| matches!(c.state, TcpState::Closed | TcpState::Done))?;

    // Next-hop MAC.  Unresolved → the SYN waits in SynSent and
    // poll_clients() sends it once ARP answers.  (Pre-2026-09 the SYN went
    // to ff:ff:ff:ff:ff:ff as a stand-in, broadcasting the 4-tuple.)
    let dst_mac = match net.arp.lookup(hop, now_ms()) {
        ArpLookup::Hit(mac) => Some(mac),
        ArpLookup::SendRequest => {
            send_arp_request(net, hop);
            None
        }
        ArpLookup::Pending => None,
        ArpLookup::Failed => {
            logging::log_network(
                crate::arch::aarch64::counter_value(),
                "tcp",
                "connect-arp-failed",
                &net_route::format_ipv4(hop),
                logging::LogOutcome::Failure,
                "next-hop-unresolved",
            );
            return None;
        }
    };

    let local_port = pool.alloc_port();

    // ── Critical 2: cryptographically strong client ISN ─────────────────────
    // Previously a deterministic mix of (dst_ip, local_port) — fully
    // predictable across boots, enabling off-path RST/blind injection.
    // RFC 6528 recommends a CSPRNG-derived ISN; FEAT_RNG fed the kernel CSPRNG.
    let mut isn_bytes = [0u8; 4];
    crate::kernel::rng::getrandom(&mut isn_bytes);
    let iss: u32 = u32::from_be_bytes(isn_bytes);

    let conn = &mut pool.conns[slot];
    *conn = TcpConn::empty();
    conn.state = TcpState::SynSent;
    conn.remote_ip = dst_ip;
    conn.remote_port = dst_port;
    conn.local_port = local_port;
    conn.remote_mac = dst_mac.unwrap_or([0; 6]);
    conn.snd_iss = iss;
    conn.snd_next = iss.wrapping_add(1); // SYN consumes 1 seq
    conn.snd_una = conn.snd_next; // SYN is best-effort; only data is tracked
    conn.rcv_next = 0;
    pool.dst_macs[slot] = conn.remote_mac;
    pool.next_hops[slot] = hop;

    if dst_mac.is_some() {
        send_tcp_segment(net, conn, iss, 0, F_SYN, &[]);
    }
    Some(slot)
}
```

In `pub fn poll_clients`, replace the block from `// Re-send SYN if gateway MAC was resolved after initial SYN` through its closing braces (lines 1945-1956) with:

```rust
        // SYN deferred by tcp_connect until the next hop's MAC is known.
        if conn.state == TcpState::SynSent && pool.dst_macs[slot] == [0; 6] {
            let hop = pool.next_hops[slot];
            match net.arp.lookup(hop, now_ms()) {
                ArpLookup::Hit(mac) => {
                    conn.remote_mac = mac;
                    pool.dst_macs[slot] = mac;
                    let iss = conn.snd_iss;
                    send_tcp_segment(net, conn, iss, 0, F_SYN, &[]);
                }
                ArpLookup::SendRequest => send_arp_request(net, hop),
                ArpLookup::Pending => {}
                ArpLookup::Failed => {
                    logging::log_network(
                        crate::arch::aarch64::counter_value(),
                        "tcp",
                        "client-arp-failed",
                        &alloc::format!("slot={} hop={}", slot, net_route::format_ipv4(hop)),
                        logging::LogOutcome::Failure,
                        "next-hop-unresolved",
                    );
                    conn.state = TcpState::Done;
                }
            }
        }
```

- [ ] **Step 7: net.rs: `ping_send`.** Replace the doc comment and the function (lines 2012-2079) with:

```rust
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum PingError {
    NetDown,
    NoRoute,
    NextHopUnresolved,
    TxFailed,
}

/// ARP wait for the next hop before `ping` reports it unresolved.
const PING_ARP_TIMEOUT_MS: u64 = 1_500;

/// Build and send one ICMP echo request via the destination's next hop
/// (on-link: the host itself; off-link: the default gateway).  Before
/// 2026-09 this only knew QEMU SLiRP's gateway and failed on every real LAN.
pub fn ping_send(dst_ip: [u8; 4], id: u16, seq: u16) -> Result<(), PingError> {
    if !is_up() {
        return Err(PingError::NetDown);
    }
    if next_hop(dst_ip).is_none() {
        return Err(PingError::NoRoute);
    }
    let dst_mac =
        resolve_dst_mac_blocking(dst_ip, PING_ARP_TIMEOUT_MS).ok_or(PingError::NextHopUnresolved)?;
    let net = net_state().ok_or(PingError::NetDown)?;

    let icmp_len = ICMP_HDR + PING_PAYLOAD;
    let ip_total = IP_HDR + icmp_len;
    let tot = ETH_HDR + ip_total;
    let mut frame = [0u8; TX_FRAME_MAX];
    if tot > frame.len() {
        return Err(PingError::TxFailed);
    }

    frame[..6].copy_from_slice(&dst_mac);
    frame[6..12].copy_from_slice(&net.our_mac);
    frame[12..14].copy_from_slice(&ET_IPV4.to_be_bytes());

    let mut iphdr = [0u8; IP_HDR];
    iphdr[0] = 0x45;
    iphdr[2..4].copy_from_slice(&(ip_total as u16).to_be_bytes());
    iphdr[8] = 64;
    iphdr[9] = IPPROTO_ICMP;
    iphdr[12..16].copy_from_slice(&net.our_ip);
    iphdr[16..20].copy_from_slice(&dst_ip);
    let ck = ip_checksum(&mut iphdr);
    iphdr[10..12].copy_from_slice(&ck.to_be_bytes());
    frame[ETH_HDR..ETH_HDR + IP_HDR].copy_from_slice(&iphdr);

    let icmp_off = ETH_HDR + IP_HDR;
    frame[icmp_off] = ICMP_ECHO_REQUEST;
    frame[icmp_off + 1] = 0; // code; checksum placeholder zeroed by init
    frame[icmp_off + 4..icmp_off + 6].copy_from_slice(&id.to_be_bytes());
    frame[icmp_off + 6..icmp_off + 8].copy_from_slice(&seq.to_be_bytes());
    for (i, b) in frame[icmp_off + ICMP_HDR..icmp_off + icmp_len]
        .iter_mut()
        .enumerate()
    {
        *b = 0x61 + (i % 23) as u8; // 'a'..'w' pattern, like iputils
    }
    let ck = icmp_checksum(&frame[icmp_off..icmp_off + icmp_len]);
    frame[icmp_off + 2..icmp_off + 4].copy_from_slice(&ck.to_be_bytes());

    if !net.device.send_frame(&frame[..tot]) {
        return Err(PingError::TxFailed);
    }
    unsafe {
        PING.id = id;
        PING.seq = seq;
        PING.sent_tick = crate::arch::aarch64::counter_value();
        PING.awaiting = true;
        PING.reply_seen = false;
    }
    Ok(())
}
```

In `src/kernel/cli.rs` `handle_ping_command`, replace:

```rust
        if !kernel::net::ping_send(ip, id, seq) {
            uart.write_line("ping: send failed (gateway MAC not resolved yet)");
            return;
        }
```

with:

```rust
        if let Err(e) = kernel::net::ping_send(ip, id, seq) {
            uart.write_line(match e {
                kernel::net::PingError::NetDown => "ping: network is down",
                kernel::net::PingError::NoRoute => {
                    "ping: no route to host (off-link and no default gateway configured)"
                }
                kernel::net::PingError::NextHopUnresolved => {
                    "ping: next hop did not answer ARP (check cable, gateway, 'net arp')"
                }
                kernel::net::PingError::TxFailed => "ping: send failed (NIC TX ring full)",
            });
            return;
        }
```

- [ ] **Step 8: dhcp.rs: port onto `dhcp_wire` and install the full lease.** Replace everything from line 1 down to (not including) the line `// ── Lease renewal (T1/T2/expiry) ────────────────────────────────────────────` with the code below. Keep the two long comment blocks inside `wait_for_message` ("Drain the RX ring through the DHCP parser FIRST…" and "No frame pending — service the rest of the stack cooperatively…") and the body of `acquire_ipv4_lease` exactly as they are today.

```rust
//! Minimal DHCPv4 client for NIC bring-up (virtio-net on QEMU, GMAC1 on the
//! Orange Pi 5B).
//!
//! Wire format lives in `dhcp_wire` (pure, host-tested).  This file owns the
//! exchanges (raw RX-ring drain, retransmission) and installs a bound lease
//! into `net` as a full `Ipv4Config` — address, netmask, router, resolvers.
//! Before 2026-09 the router and netmask were logged and discarded and every
//! board routed to QEMU SLiRP's 10.0.2.2 (gap review networking-01/13).

use crate::kernel::dhcp_wire::{self as wire, ParsedReply, RequestKind};
use crate::kernel::net;
use crate::kernel::net_route::{self, ConfigSource, Ipv4Config};

pub use crate::kernel::dhcp_wire::DhcpLease;

static mut DHCP_RX_BUF: [u8; 1600] = [0u8; 1600];

fn new_xid() -> u32 {
    let mut b = [0u8; 4];
    crate::kernel::rng::getrandom(&mut b);
    u32::from_be_bytes(b)
}

fn broadcast_addrs(mac: [u8; 6]) -> wire::FrameAddrs {
    wire::FrameAddrs {
        src_mac: mac,
        dst_mac: [0xff; 6],
        src_ip: [0; 4],
        dst_ip: [255; 4],
    }
}

/// Encode `msg` and hand it to the NIC.  False when the frame could not be
/// built or the TX ring refused it.
fn send_message(msg: &wire::Message, addrs: &wire::FrameAddrs) -> bool {
    let mut payload = [0u8; wire::DHCP_PAYLOAD_LEN];
    wire::encode_payload(msg, &mut payload);
    let mut frame = [0u8; wire::DHCP_FRAME_LEN];
    match wire::encode_frame(addrs, &payload, &mut frame) {
        Some(len) => net::send_raw_ethernet_frame(&frame[..len]),
        None => false,
    }
}

/// Wait for a reply to `xid` whose message type is in `accept`.
fn wait_for_message(
    accept: &[u8],
    xid: u32,
    mac: [u8; 6],
    timeout_loops: u32,
) -> Option<ParsedReply> {
    const COOP_POLL_INTERVAL: u32 = 128;

    for i in 0..timeout_loops {
        // (keep the existing "Drain the RX ring through the DHCP parser
        // FIRST …" comment block here verbatim)
        if let Some(frame_len) = unsafe { net::recv_raw_ethernet_frame(&mut DHCP_RX_BUF) } {
            let frame = unsafe { &DHCP_RX_BUF[..frame_len] };
            if let Some(parsed) = wire::parse_reply(frame, xid, mac) {
                if accept.contains(&parsed.msg_type) {
                    return Some(parsed);
                }
            } else {
                // Not our reply (ARP, etc.) — feed the normal stack so other
                // services keep ticking during the DHCP wait.
                net::process_frame_pub(frame);
            }
            continue;
        }

        // (keep the existing "No frame pending — service the rest of the
        // stack cooperatively …" comment block here verbatim)
        if i % COOP_POLL_INTERVAL == 0 {
            crate::kernel::cli::poll();
            crate::drivers::virtio_input::poll();
        }
    }
    None
}

// `pub fn acquire_ipv4_lease(timeout_loops: u32) -> Option<DhcpLease>` —
// keep the existing function (doc comment, DHCP_ATTEMPTS loop, "dhcp no
// reply, retrying…" line) byte-for-byte.

/// One DISCOVER→OFFER→REQUEST→ACK round.  Returns `None` if either reply does
/// not arrive within the loop budget; `acquire_ipv4_lease` then retransmits.
fn try_acquire_once(mac: [u8; 6], timeout_loops: u32) -> Option<DhcpLease> {
    let xid = new_xid();
    if !send_message(&wire::discover(xid, mac), &broadcast_addrs(mac)) {
        return None;
    }
    let offer = wait_for_message(&[wire::DHCP_OFFER], xid, mac, timeout_loops / 2)?;
    let kind = RequestKind::Selecting {
        offered: offer.yiaddr,
        server: offer.server_id,
    };
    if !send_message(&wire::request(kind, xid, mac), &broadcast_addrs(mac)) {
        return None;
    }
    let ack = wait_for_message(&[wire::DHCP_ACK], xid, mac, timeout_loops)?;
    wire::lease_from(Some(&offer), &ack)
}

pub fn lease_config(l: &DhcpLease) -> Ipv4Config {
    Ipv4Config {
        addr: l.ip,
        netmask: l.netmask,
        gateway: l.router,
        dns: l.dns,
    }
}

fn lease_detail_line(l: &DhcpLease) -> alloc::string::String {
    let gw = match l.router {
        Some(g) => net_route::format_ipv4(g),
        None => alloc::string::String::from("none"),
    };
    let mut dns = alloc::string::String::new();
    for d in l.dns.iter().flatten() {
        if !dns.is_empty() {
            dns.push(',');
        }
        dns.push_str(&net_route::format_ipv4(*d));
    }
    if dns.is_empty() {
        dns.push_str("none");
    }
    alloc::format!(
        "nexusai: dhcp ip={} mask={} gw={} dns={}",
        net_route::format_ipv4(l.ip),
        net_route::format_ipv4(l.netmask),
        gw,
        dns
    )
}

/// Install a bound lease into the stack and arm the renewal timers.  False
/// when the server's addressing fails `net_route::validate` (e.g. a gateway
/// outside the offered subnet): the lease is then NOT used.
pub fn bind(lease: DhcpLease) -> bool {
    if !net::set_ipv4_config(lease_config(&lease), ConfigSource::Dhcp) {
        crate::kernel::cli::emit_background_line(
            "nexusai: dhcp lease rejected (server offered unusable addressing)",
        );
        crate::kernel::logging::log_network(
            crate::arch::aarch64::counter_value(),
            "dhcp",
            "lease-rejected",
            &lease_detail_line(&lease),
            crate::kernel::logging::LogOutcome::Failure,
            "validate-failed",
        );
        return false;
    }
    if let Some(d) = lease.dns[0] {
        crate::kernel::dns::set_nameserver(d);
    }
    track_lease(lease);
    // Exact text: tools/medical_test_env/run_e2e.sh waits for this line.
    crate::kernel::cli::emit_background_line("nexusai: dhcp lease acquired");
    crate::kernel::cli::emit_background_line(&lease_detail_line(&lease));
    true
}
```

Then make three surgical edits below the `// ── Lease renewal` marker:

1. In the `static mut LEASE_TRACK` initialiser, replace `lease: DhcpLease { ip: [0; 4], router: [0; 4], dns: [0; 4], server_id: [0; 4], lease_secs: 0, },` with `lease: DhcpLease::EMPTY,`.
2. Replace the body of `fn renew_once` with the code below. It keeps today's on-wire shapes exactly: renew is the SELECTING form and rebind is the INIT-REBOOT form. Task 5 switches both to RFC 2131 Table 5.

```rust
fn renew_once(lease: &DhcpLease, rebind: bool) -> Option<u32> {
    let mac = net::our_mac();
    let xid = new_xid();
    let kind = if rebind {
        RequestKind::InitReboot { ip: lease.ip }
    } else {
        RequestKind::Selecting {
            offered: lease.ip,
            server: lease.server_id,
        }
    };
    if !send_message(&wire::request(kind, xid, mac), &broadcast_addrs(mac)) {
        return None;
    }
    let ack = wait_for_message(&[wire::DHCP_ACK], xid, mac, RENEW_TIMEOUT_LOOPS)?;
    Some(ack.lease_secs)
}
```

3. In `pub fn poll`, inside `Some(new_lease_secs) => {`, add `net::refresh_gateway_arp();` after the `unsafe { … }` block. In the expiry branch, replace

```rust
            if let Some(new_lease) = acquire_ipv4_lease(RENEW_TIMEOUT_LOOPS * 5) {
                let _ = net::set_our_ip(new_lease.ip);
                if new_lease.dns != [0, 0, 0, 0] {
                    crate::kernel::dns::set_nameserver(new_lease.dns);
                }
                track_lease(new_lease);
                crate::kernel::cli::emit_background_line("nexusai: dhcp lease re-acquired");
            } else {
```

with

```rust
            if let Some(new_lease) = acquire_ipv4_lease(RENEW_TIMEOUT_LOOPS * 5) {
                let _ = bind(new_lease);
            } else {
```

- [ ] **Step 9: Create `src/kernel/netcfg.rs`** (first version; Task 7 replaces it with the full policy):

```rust
//! IPv4 bring-up policy (gap review 2026-09-29 NET).  `net` owns the data
//! path, `dhcp` the protocol; this module decides which configuration the
//! interface gets and keeps it current from the service loop.

use crate::kernel::dhcp;

/// Boot DHCP budget (unchanged from the pre-2026-09 main.rs value).
const BOOT_DHCP_TIMEOUT_LOOPS: u32 = 2_000_000;

/// Configure IPv4 at boot.  Returns the address in use (0.0.0.0 = none).
pub fn boot_bring_up() -> [u8; 4] {
    if let Some(lease) = dhcp::acquire_ipv4_lease(BOOT_DHCP_TIMEOUT_LOOPS) {
        if dhcp::bind(lease) {
            return lease.ip;
        }
    }
    no_lease_fallback()
}

fn no_lease_fallback() -> [u8; 4] {
    // QEMU virt only: SLiRP's fixed plan
    // (https://wiki.qemu.org/Documentation/Networking#User_Networking_(SLIRP)).
    // Pre-2026-09 every build — including the Orange Pi 5B — silently
    // adopted 10.0.2.15 here (gap review networking-13).
    #[cfg(not(feature = "soc-rk3588"))]
    {
        use crate::kernel::net_route::{ConfigSource, Ipv4Config};
        let slirp = Ipv4Config {
            addr: [10, 0, 2, 15],
            netmask: [255, 255, 255, 0],
            gateway: Some([10, 0, 2, 2]),
            dns: [Some([10, 0, 2, 3]), None],
        };
        if crate::kernel::net::set_ipv4_config(slirp, ConfigSource::QemuFallback) {
            crate::kernel::cli::emit_background_line(
                "nexusai: dhcp unavailable, using QEMU SLiRP fallback 10.0.2.15/24 gw 10.0.2.2",
            );
            return slirp.addr;
        }
    }
    crate::kernel::cli::emit_background_line(
        "nexusai: dhcp unavailable - no IPv4 address configured",
    );
    [0, 0, 0, 0]
}

/// Periodic upkeep from the 100 Hz service task.
pub fn poll() {
    dhcp::poll();
}
```

Add `pub mod netcfg;` to `src/kernel/mod.rs` right after `pub mod net_route;`.

- [ ] **Step 10: main.rs.** Replace the comment and declaration

```rust
    // Bring up the network stack and SSH daemon if a NIC is present. Try
    // automated DHCP first; fall back to the classic QEMU SLiRP static
    // address when no lease is obtained.
    let mut net_ip = [10, 0, 2, 15];
```

with

```rust
    // Bring up the network stack and SSH daemon if a NIC is present.  The
    // IPv4 policy (DHCP, persisted static config, QEMU-only SLiRP fallback)
    // lives in kernel::netcfg; until 2026-09 this block adopted 10.0.2.15 on
    // every board whose DHCP was slow (gap review networking-13).
```

Replace the whole `if let Some(lease) = kernel::dhcp::acquire_ipv4_lease(2_000_000) { … } else { … }` block inside `if net_up {` (from that line through the closing brace of the `else` that prints `"nexusai: dhcp unavailable, using static 10.0.2.15"`) with:

```rust
        let net_ip = kernel::netcfg::boot_bring_up();
```

Replace the comment above `kernel::net::send_gratuitous_arp();` ("Prime gateway ARP before SSHD starts so SLiRP learns our MAC without a gratuitous device announcement.") with:

```rust
        // Prime the default gateway's ARP entry (whatever DHCP/static
        // installed) before SSHD starts, so the first outbound flow does not
        // wait on ARP.
```

In `task_service_io`, replace

```rust
    // DHCP renewal timeline (T1/T2/expiry) — after net::poll, never nested:
    // the renewal exchange drains the RX ring itself.
    kernel::dhcp::poll();
```

with

```rust
    // IPv4 configuration upkeep (DHCP T1/T2/expiry; link monitor from the
    // NET link task) — after net::poll, never nested: DHCP exchanges drain
    // the RX ring themselves.  SVC: pump this from service_pump.
    kernel::netcfg::poll();
```

- [ ] **Step 11: Run the guards and host suites.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_`
Expected: `test result: ok`, 0 failed. The `net_` filter also matches the existing `net_gmac_rk3588_tests` and `net_policy` tests. The 34 tests added so far are `net_route_tests` (16), `net_arp_tests` (15) and `net_source_guards` (3).

- [ ] **Step 12: Compile every NIC configuration.**

Run: `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo check --target aarch64-unknown-none`, then `cargo check --target aarch64-unknown-none --features board-orangepi-5b`.
Expected: `Finished` for all three, with no new errors. `dns.rs` still compiles because `gw_mac`, `send_gratuitous_arp` and `set_nameserver` keep their signatures.

- [ ] **Step 13: QEMU regression and new boot line.**

Run: `make test-ota-delivery`
Expected: `test-ota-delivery: PASS`. `ota fetch 10.0.2.2` now takes the on-link `Direct` path: ARP for 10.0.2.2, then SYN only after the reply.
Run: `grep -E "nexusai: dhcp ip=10\.0\.2\.15 mask=255\.255\.255\.0 gw=10\.0\.2\.2 dns=10\.0\.2\.3" .state/serial.log`
Expected: one matching line. If `ota fetch` hangs at the connect, check `.state/serial.log` for `tcp connect-arp-failed`. That line means the ARP request never went out.

- [ ] **Step 14: Commit.**

```bash
git add src/kernel/net.rs src/kernel/dhcp.rs src/kernel/netcfg.rs src/kernel/mod.rs src/main.rs src/kernel/cli.rs tests/kernel_unit_tests.rs
git commit -m "fix(net): route by the DHCP lease instead of QEMU's 10.0.2.2

Install netmask/router/DNS from DHCP options 1/3/6 as an Ipv4Config,
ARP the on-link destination or the default gateway, defer SYNs until the
next hop resolves (no more broadcast-MAC SYNs), gate the SLiRP fallback
to QEMU builds, and give ping a real next hop. Unblocks NTP, OTA fetch,
remote LLM and cloud on the Orange Pi 5B (gap review networking-01/03/13).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 5: DHCP client state machine: RFC 2131 renew/rebind forms, NAK, relinquish at expiry, background discovery

**Files:**
- Modify: `src/kernel/dhcp.rs` (replace everything from the line `// ── Lease renewal (T1/T2/expiry)` to end of file)
- Modify: `src/kernel/netcfg.rs` (`no_lease_fallback`)
- Test: `tests/kernel_unit_tests.rs` (add to `net_source_guards`)

**Interfaces:**
- Consumes: `wire::{RequestKind, lease_times, lease_phase, LeasePhase, merge_renewal, selecting_backoff_secs, DHCP_ACK, DHCP_NAK}`, `net::{resolve_dst_mac_blocking, set_ipv4_config, refresh_gateway_arp}`, `bind` (Task 4).
- Produces: `dhcp::{track_lease, start_selecting, start_selecting_now, stop, poll, force_renew, RenewResult, status_line, ntp_servers}`.

- [ ] **Step 1: Write the failing guard** (add inside `mod net_source_guards`):

```rust
    #[test]
    fn dhcp_state_machine_source_guard() {
        assert!(
            !DHCP_RS.contains("keeping last address"),
            "expired leases must be relinquished (RFC 2131 4.4.5, reliability-resilience-v05)"
        );
        assert!(DHCP_RS.contains("RequestKind::Renewing"));
        assert!(DHCP_RS.contains("RequestKind::Rebinding"));
        assert!(DHCP_RS.contains("wire::DHCP_NAK"));
        assert!(DHCP_RS.contains("pub fn ntp_servers("));
    }
```

- [ ] **Step 2: Run the guard and confirm it fails.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin dhcp_state_machine_source_guard`
Expected: FAIL. The panic message names "keeping last address".

- [ ] **Step 3: Replace the renewal section of `src/kernel/dhcp.rs`.** Everything from `// ── Lease renewal (T1/T2/expiry)` to EOF becomes:

```rust
// ── Client state machine (RFC 2131 §4.4) ────────────────────────────────────
//
// The client was one-shot at boot until 2026-08-05, when T1/T2/expiry were
// added (a long-running medical device had kept a stale address until
// reboot).  2026-09 (gap review networking-13, reliability-resilience-v05):
//   * RENEWING/REBINDING use the RFC 2131 Table 5 forms (ciaddr set, no
//     option 50/54); the renew is unicast to the leasing server;
//   * DHCPNAK is honoured: the address is relinquished and discovery
//     restarts immediately;
//   * at expiry without a new lease the address is RELINQUISHED.  §4.4.5:
//     the client "MUST immediately stop any other network processing and
//     requests network initialization parameters as if the client were
//     uninitialized".  Keeping it (the old behaviour) risks a duplicate IP on
//     a clinical LAN once the server re-issues the address, which breaks
//     MLLP/DICOM for BOTH hosts and is hard to diagnose remotely;
//   * with no lease the client keeps discovering in the background
//     (dhcp_wire::selecting_backoff_secs: 30 s doubling to 5 min).
// Driven by netcfg::poll() on the 100 Hz service task, after net::poll —
// never nested, because every exchange drains the RX ring itself.

/// Minimum spacing between renewal attempts after a failure.
const RENEW_RETRY_SECS: u64 = 30;
/// Reply wait for one renewal exchange — short vs. the boot budget; a missed
/// ACK is retried later instead of stalling the service loop (the blocking
/// wait itself is SVC's networking-17).
const RENEW_TIMEOUT_LOOPS: u32 = 200_000;
/// Background re-discovery budget per attempt.
const SELECTING_TIMEOUT_LOOPS: u32 = RENEW_TIMEOUT_LOOPS * 5;
/// ARP wait for the leasing server before a unicast renew falls back to
/// broadcast.
const RENEW_ARP_TIMEOUT_MS: u64 = 500;

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum ClientState {
    /// Static configuration (or none requested): the client is idle.
    Stopped,
    /// No lease: background DISCOVER with backoff.
    Selecting,
    Bound,
}

struct LeaseTrack {
    state: ClientState,
    lease: DhcpLease,
    bound_tick: u64,
    last_attempt_tick: u64,
    selecting_attempts: u32,
    /// Link came back: send an INIT-REBOOT REQUEST at the next poll.
    reverify_now: bool,
}

static mut LEASE_TRACK: LeaseTrack = LeaseTrack {
    state: ClientState::Stopped,
    lease: DhcpLease::EMPTY,
    bound_tick: 0,
    last_attempt_tick: 0,
    selecting_attempts: 0,
    reverify_now: false,
};

/// Single-threaded cooperative kernel: only the service task and console
/// commands touch LEASE_TRACK, never concurrently.
fn track() -> &'static mut LeaseTrack {
    unsafe { &mut *core::ptr::addr_of_mut!(LEASE_TRACK) }
}

fn ticks() -> (u64, u64) {
    (
        crate::arch::aarch64::counter_value(),
        crate::arch::aarch64::counter_frequency_hz().max(1),
    )
}

/// Arm renewal tracking for a freshly bound or renewed lease.
pub fn track_lease(lease: DhcpLease) {
    let t = track();
    t.state = ClientState::Bound;
    t.lease = lease;
    t.bound_tick = crate::arch::aarch64::counter_value();
    t.last_attempt_tick = 0;
    t.selecting_attempts = 0;
    t.reverify_now = false;
}

/// No lease (boot DHCP failed, or relinquished after expiry): rediscover in
/// the background, first attempt one backoff step from now.
pub fn start_selecting() {
    let t = track();
    t.state = ClientState::Selecting;
    t.selecting_attempts = 1;
    t.last_attempt_tick = crate::arch::aarch64::counter_value();
    t.reverify_now = false;
}

/// Discover at the next poll (NAK, `net config dhcp`, link came up).
pub fn start_selecting_now() {
    let t = track();
    t.state = ClientState::Selecting;
    t.selecting_attempts = 0;
    t.last_attempt_tick = 0;
    t.reverify_now = false;
}

/// Static configuration in force: the client stays idle.
pub fn stop() {
    track().state = ClientState::Stopped;
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum Exchange {
    Ack(ParsedReply),
    Nak,
    NoReply,
}

/// One REQUEST/reply round from the client state `kind`.
fn request_exchange(kind: RequestKind, lease: &DhcpLease) -> Exchange {
    let mac = net::our_mac();
    let xid = new_xid();
    let addrs = match kind {
        // RENEWING is unicast to the leasing server (via the gateway if the
        // server is off-link, e.g. behind a relay agent); broadcast only if
        // its MAC cannot be resolved.
        RequestKind::Renewing { ip } => {
            match net::resolve_dst_mac_blocking(lease.server_id, RENEW_ARP_TIMEOUT_MS) {
                Some(server_mac) if lease.server_id != [0; 4] => wire::FrameAddrs {
                    src_mac: mac,
                    dst_mac: server_mac,
                    src_ip: ip,
                    dst_ip: lease.server_id,
                },
                _ => wire::FrameAddrs {
                    src_mac: mac,
                    dst_mac: [0xff; 6],
                    src_ip: ip,
                    dst_ip: [255; 4],
                },
            }
        }
        RequestKind::Rebinding { ip } => wire::FrameAddrs {
            src_mac: mac,
            dst_mac: [0xff; 6],
            src_ip: ip,
            dst_ip: [255; 4],
        },
        RequestKind::Selecting { .. } | RequestKind::InitReboot { .. } => broadcast_addrs(mac),
    };
    if !send_message(&wire::request(kind, xid, mac), &addrs) {
        return Exchange::NoReply;
    }
    match wait_for_message(&[wire::DHCP_ACK, wire::DHCP_NAK], xid, mac, RENEW_TIMEOUT_LOOPS) {
        Some(r) if r.msg_type == wire::DHCP_ACK => Exchange::Ack(r),
        Some(_) => Exchange::Nak,
        None => Exchange::NoReply,
    }
}

/// Stop using the leased address (NAK or expiry) and rediscover.
fn relinquish(reason: &'static str, rediscover_now: bool) {
    let old = track().lease.ip;
    let _ = net::set_ipv4_config(Ipv4Config::UNSET, ConfigSource::None);
    if rediscover_now {
        start_selecting_now();
    } else {
        start_selecting();
    }
    let line = alloc::format!(
        "nexusai: dhcp address {} relinquished ({}); rediscovering",
        net_route::format_ipv4(old),
        reason
    );
    crate::kernel::cli::emit_background_line(&line);
    crate::kernel::logging::log_network(
        crate::arch::aarch64::counter_value(),
        "dhcp",
        "address-relinquished",
        &net_route::format_ipv4(old),
        crate::kernel::logging::LogOutcome::Failure,
        reason,
    );
}

/// Apply a RENEWING/REBINDING/INIT-REBOOT ACK.  A changed router or netmask
/// reaches the stack here (mid-lease network change); the gateway MAC is
/// re-resolved on every renewal so a replaced router is picked up.
fn apply_renewal(ack: &ParsedReply, line: &'static str) {
    let current = track().lease;
    let merged = wire::merge_renewal(&current, ack);
    if merged.ip != current.ip {
        let _ = bind(merged);
        return;
    }
    if !net::set_ipv4_config(lease_config(&merged), ConfigSource::Dhcp) {
        relinquish("renewal carried unusable addressing", true);
        return;
    }
    net::refresh_gateway_arp();
    track_lease(merged);
    crate::kernel::cli::emit_background_line(line);
}

/// Drive the client.  Cheap no-op while Bound before T1; safe at 100 Hz.
pub fn poll() {
    match track().state {
        ClientState::Stopped => {}
        ClientState::Selecting => poll_selecting(),
        ClientState::Bound => poll_bound(),
    }
}

fn poll_selecting() {
    let (now, freq) = ticks();
    let t = track();
    let wait = wire::selecting_backoff_secs(t.selecting_attempts);
    if t.last_attempt_tick != 0 && now.saturating_sub(t.last_attempt_tick) / freq < wait {
        return;
    }
    t.last_attempt_tick = now;
    t.selecting_attempts = t.selecting_attempts.saturating_add(1);
    if let Some(lease) = acquire_ipv4_lease(SELECTING_TIMEOUT_LOOPS) {
        let _ = bind(lease);
    }
}

fn poll_bound() {
    let (now, freq) = ticks();
    let (lease, bound_tick, last_attempt, reverify) = {
        let t = track();
        (t.lease, t.bound_tick, t.last_attempt_tick, t.reverify_now)
    };
    if reverify {
        track().reverify_now = false;
        match request_exchange(RequestKind::InitReboot { ip: lease.ip }, &lease) {
            Exchange::Ack(ack) => apply_renewal(&ack, "nexusai: dhcp lease reverified after link up"),
            Exchange::Nak => relinquish("server NAKed the address after link up", true),
            Exchange::NoReply => crate::kernel::cli::emit_background_line(
                "nexusai: dhcp reverify got no reply; keeping lease until T1",
            ),
        }
        return;
    }
    let times = wire::lease_times(lease.lease_secs, lease.t1_secs, lease.t2_secs);
    let phase = wire::lease_phase(now.saturating_sub(bound_tick) / freq, &times);
    if phase == wire::LeasePhase::Bound {
        return;
    }
    // Retry spacing: after any attempt wait RENEW_RETRY_SECS so a dead
    // server cannot turn renewal into a broadcast storm.
    if last_attempt != 0 && now.saturating_sub(last_attempt) / freq < RENEW_RETRY_SECS {
        return;
    }
    track().last_attempt_tick = now;
    match phase {
        wire::LeasePhase::Bound => {}
        wire::LeasePhase::Renewing | wire::LeasePhase::Rebinding => {
            let rebinding = phase == wire::LeasePhase::Rebinding;
            let kind = if rebinding {
                RequestKind::Rebinding { ip: lease.ip }
            } else {
                RequestKind::Renewing { ip: lease.ip }
            };
            match request_exchange(kind, &lease) {
                Exchange::Ack(ack) => apply_renewal(
                    &ack,
                    if rebinding {
                        "nexusai: dhcp lease rebound"
                    } else {
                        "nexusai: dhcp lease renewed"
                    },
                ),
                Exchange::Nak => relinquish("server NAKed the renewal", true),
                Exchange::NoReply => crate::kernel::cli::emit_background_line(if rebinding {
                    "nexusai: dhcp rebind no reply, retrying"
                } else {
                    "nexusai: dhcp renew no reply, retrying"
                }),
            }
        }
        wire::LeasePhase::Expired => {
            crate::kernel::cli::emit_background_line("nexusai: dhcp lease expired, re-acquiring");
            match acquire_ipv4_lease(SELECTING_TIMEOUT_LOOPS) {
                Some(new_lease) => {
                    let _ = bind(new_lease);
                }
                None => relinquish("lease expired with no DHCP server reachable", false),
            }
        }
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum RenewResult {
    NotBound,
    Renewed,
    Nak,
    NoReply,
}

/// `net dhcp renew`: run a RENEWING exchange now (operator diagnostic; also
/// the only way to exercise renewal on a board without waiting for T1).
pub fn force_renew() -> RenewResult {
    if track().state != ClientState::Bound {
        return RenewResult::NotBound;
    }
    let lease = track().lease;
    track().last_attempt_tick = crate::arch::aarch64::counter_value();
    match request_exchange(RequestKind::Renewing { ip: lease.ip }, &lease) {
        Exchange::Ack(ack) => {
            apply_renewal(&ack, "nexusai: dhcp lease renewed (operator)");
            RenewResult::Renewed
        }
        Exchange::Nak => {
            relinquish("server NAKed the operator renewal", true);
            RenewResult::Nak
        }
        Exchange::NoReply => RenewResult::NoReply,
    }
}

/// `net dhcp` / `net status` line.
pub fn status_line() -> alloc::string::String {
    let t = track();
    match t.state {
        ClientState::Stopped => alloc::string::String::from("stopped (static or unconfigured)"),
        ClientState::Selecting => alloc::format!("selecting attempts={}", t.selecting_attempts),
        ClientState::Bound => {
            let (now, freq) = ticks();
            let elapsed = now.saturating_sub(t.bound_tick) / freq;
            let times = wire::lease_times(t.lease.lease_secs, t.lease.t1_secs, t.lease.t2_secs);
            let lease = if times.expiry == u64::MAX {
                alloc::string::String::from("infinite")
            } else {
                alloc::format!("{}s", times.expiry)
            };
            alloc::format!(
                "bound server={} lease={} elapsed={}s phase={}",
                net_route::format_ipv4(t.lease.server_id),
                lease,
                elapsed,
                wire::lease_phase(elapsed, &times).as_str()
            )
        }
    }
}

/// DHCP option 42 servers of the bound lease (contract for TIME: prefer a
/// LAN NTP server over the public pool on egress-restricted clinical LANs).
pub fn ntp_servers() -> [Option<[u8; 4]>; 2] {
    let t = track();
    if t.state == ClientState::Bound {
        t.lease.ntp
    } else {
        [None, None]
    }
}
```

- [ ] **Step 4: netcfg.rs: keep discovering when boot DHCP fails.** In `no_lease_fallback`, insert `dhcp::start_selecting();` as the first statement, and change both emitted lines:

```rust
            crate::kernel::cli::emit_background_line(
                "nexusai: dhcp unavailable, using QEMU SLiRP fallback 10.0.2.15/24 gw 10.0.2.2 (DHCP retries in background)",
            );
```

```rust
    crate::kernel::cli::emit_background_line(
        "nexusai: dhcp unavailable - no IPv4 address; DHCP retries in background (or: net config static <a.b.c.d>/<prefix> gw <a.b.c.d> dns <a.b.c.d>)",
    );
```

- [ ] **Step 5: Run the tests and compile.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_source_guards`
Expected: 4 passed.
Run: `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo check --target aarch64-unknown-none --features board-orangepi-5b`.
Expected: `Finished` for both.

- [ ] **Step 6: QEMU regression.** Run `make test-ota-delivery`. Expected: `test-ota-delivery: PASS`. Renewal against SLiRP is exercised by `net dhcp renew` in Task 9's `test-net-routing`.

- [ ] **Step 7: Commit.**

```bash
git add src/kernel/dhcp.rs src/kernel/netcfg.rs tests/kernel_unit_tests.rs
git commit -m "fix(dhcp): RFC 2131 renew/rebind forms, NAK handling, relinquish at expiry

RENEWING/REBINDING now send ciaddr without options 50/54 (renew unicast
to the server), DHCPNAK drops the address and rediscovers, an expired
lease is relinquished instead of kept (duplicate-IP hazard on clinical
LANs), and a board without a lease keeps discovering with 30s-5min
backoff. Adds force_renew/status_line/ntp_servers.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 6: RFC 5227 address conflict detection, DHCPDECLINE, RELEASE, announcements

**Files:**
- Modify: `src/kernel/net.rs` (DAD state and functions after `refresh_gateway_arp`; `handle_arp` hooks)
- Modify: `src/kernel/dhcp.rs` (`acquire_and_bind`, `decline`, `release`; `bind` announces; `poll_selecting` and the expiry branch use `acquire_and_bind`)
- Modify: `src/kernel/netcfg.rs` (boot uses `acquire_and_bind`)
- Test: `tests/kernel_unit_tests.rs` (`net_source_guards`). The pure predicate and frame were already tested in Task 2.

**Interfaces:**
- Consumes: `net_route::{arp_claims_address, build_arp_frame}`.
- Produces: `net::{probe_address_conflict, send_arp_announcement, address_conflicts}`, `dhcp::{acquire_and_bind, release}`.

- [ ] **Step 1: Write the failing guard** (in `net_source_guards`):

```rust
    #[test]
    fn duplicate_address_detection_is_wired() {
        assert!(NET_RS.contains("net_route::arp_claims_address("));
        assert!(NET_RS.contains("pub fn probe_address_conflict("));
        assert!(DHCP_RS.contains("wire::decline("));
        assert!(DHCP_RS.contains("wire::release("));
        assert!(DHCP_RS.contains("pub fn acquire_and_bind("));
    }
```

- [ ] **Step 2: Run the guard and confirm it fails.** Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin duplicate_address_detection_is_wired`. Expected: FAIL.

- [ ] **Step 3: net.rs: add the DAD machinery** after `pub fn refresh_gateway_arp()`:

```rust
// ── RFC 5227 address conflict detection ─────────────────────────────────────
//
// Probe before using an address (DHCP bind, static apply) and watch for
// another host claiming it afterwards.  Timings are shortened from RFC 5227
// §1.1 (PROBE_NUM 3, PROBE_MIN/MAX 1-2 s, ANNOUNCE_WAIT 2 s ≈ 7 s) to two
// probes 250 ms apart plus a 500 ms listen (≈1 s): boot and `net config`
// are operator-visible stalls, and a managed clinical LAN answers ARP in
// microseconds.  Deviation documented in HANDBOOK §7.6.
// https://www.rfc-editor.org/rfc/rfc5227
const DAD_PROBES: u32 = 2;
const DAD_PROBE_INTERVAL_MS: u64 = 250;
const DAD_LISTEN_MS: u64 = 500;
/// RFC 5227 §2.4(b): defend our address at most once per interval.
const DEFEND_INTERVAL_MS: u64 = 10_000;

static mut DAD_WATCH: [u8; 4] = [0; 4];
static DAD_CONFLICT: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);
static ADDR_CONFLICTS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static mut LAST_DEFEND_MS: u64 = 0;

/// Probe `ip` (ARP requests with sender IP 0.0.0.0).  True when another
/// host answered or is probing for the same address.
pub fn probe_address_conflict(ip: [u8; 4]) -> bool {
    use core::sync::atomic::Ordering;
    if net_state().is_none() || ip == [0; 4] {
        return false;
    }
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(DAD_WATCH), ip) };
    DAD_CONFLICT.store(false, Ordering::Release);
    for i in 0..DAD_PROBES {
        if let Some(net) = net_state() {
            let probe = net_route::build_arp_frame(
                net_route::ARP_OP_REQUEST,
                [0xff; 6],
                net.our_mac,
                [0; 4],
                [0; 6],
                ip,
            );
            net.device.send_frame(&probe);
        }
        let wait = if i + 1 == DAD_PROBES { DAD_LISTEN_MS } else { DAD_PROBE_INTERVAL_MS };
        let start = now_ms();
        while now_ms().saturating_sub(start) < wait && !DAD_CONFLICT.load(Ordering::Acquire) {
            poll();
            core::hint::spin_loop();
        }
        if DAD_CONFLICT.load(Ordering::Acquire) {
            break;
        }
    }
    unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(DAD_WATCH), [0; 4]) };
    let conflict = DAD_CONFLICT.load(Ordering::Acquire);
    let line = alloc::format!(
        "nexusai: arp probe {}: {}",
        net_route::format_ipv4(ip),
        if conflict { "in use by another host (RFC 5227)" } else { "no conflict" }
    );
    crate::kernel::cli::emit_background_line(&line);
    if conflict {
        logging::log_network(
            crate::arch::aarch64::counter_value(),
            "arp",
            "address-conflict",
            &net_route::format_ipv4(ip),
            logging::LogOutcome::Denied,
            "probe-answered",
        );
    }
    conflict
}

fn send_announcement_frame(net: &mut NetState) {
    if net.our_ip == [0; 4] {
        return;
    }
    let pkt = net_route::build_arp_frame(
        net_route::ARP_OP_REQUEST,
        [0xff; 6],
        net.our_mac,
        net.our_ip,
        [0; 6],
        net.our_ip,
    );
    net.device.send_frame(&pkt);
}

/// RFC 5227 §2.3 announcement (sender IP = target IP = ours): refreshes
/// every neighbour's cache after bind / static apply / link up.
pub fn send_arp_announcement() {
    if let Some(net) = net_state() {
        send_announcement_frame(net);
    }
}

/// Times another host was seen claiming our configured address (`net status`).
pub fn address_conflicts() -> u32 {
    ADDR_CONFLICTS.load(core::sync::atomic::Ordering::Relaxed)
}
```

In `handle_arp`, insert before the `// Neighbour-cache update` block:

```rust
    // RFC 5227: a probe of ours is running and someone claims the address.
    let watch = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(DAD_WATCH)) };
    if net_route::arp_claims_address(watch, net.our_mac, op, sender_ip, sender_mac, target_ip) {
        DAD_CONFLICT.store(true, core::sync::atomic::Ordering::Release);
    }
    // RFC 5227 §2.4: another host is using OUR configured address — log,
    // count, and defend (one announcement per DEFEND_INTERVAL_MS).
    if net.our_ip != [0; 4] && sender_ip == net.our_ip && sender_mac != net.our_mac {
        ADDR_CONFLICTS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
        logging::log_network(
            crate::arch::aarch64::counter_value(),
            "arp",
            "address-conflict",
            &net_route::format_mac(sender_mac),
            logging::LogOutcome::Denied,
            "another-host-claims-our-ip",
        );
        let now = now_ms();
        let last = unsafe { core::ptr::read_volatile(core::ptr::addr_of!(LAST_DEFEND_MS)) };
        if last == 0 || now.saturating_sub(last) >= DEFEND_INTERVAL_MS {
            unsafe { core::ptr::write_volatile(core::ptr::addr_of_mut!(LAST_DEFEND_MS), now) };
            send_announcement_frame(net);
        }
    }
```

- [ ] **Step 4: dhcp.rs.** Add after `pub fn bind`:

```rust
/// Acquire, RFC 5227-probe, then bind.  A conflicting offer is DECLINEd
/// (RFC 2131 §4.4.1) and `None` is returned: the caller's backoff — not a
/// tight loop — retries, because §3.1.5 asks for ≥ 10 s before restarting.
pub fn acquire_and_bind(timeout_loops: u32) -> Option<DhcpLease> {
    let lease = acquire_ipv4_lease(timeout_loops)?;
    if net::probe_address_conflict(lease.ip) {
        decline(&lease);
        return None;
    }
    if bind(lease) {
        Some(lease)
    } else {
        None
    }
}

fn decline(lease: &DhcpLease) {
    let mac = net::our_mac();
    let _ = send_message(
        &wire::decline(new_xid(), mac, lease.ip, lease.server_id),
        &broadcast_addrs(mac),
    );
    let line = alloc::format!(
        "nexusai: dhcp declined {} (address already in use on the LAN)",
        net_route::format_ipv4(lease.ip)
    );
    crate::kernel::cli::emit_background_line(&line);
    crate::kernel::logging::log_network(
        crate::arch::aarch64::counter_value(),
        "dhcp",
        "decline",
        &net_route::format_ipv4(lease.ip),
        crate::kernel::logging::LogOutcome::Denied,
        "rfc5227-conflict",
    );
}

/// Give the lease back (RFC 2131 §4.4.6) before switching to static config,
/// so the server can reuse it.  Unicast to the server; skipped silently if
/// the server's MAC cannot be resolved.  Leaves the client Stopped.
pub fn release() {
    let t = track();
    let was_bound = t.state == ClientState::Bound;
    let lease = t.lease;
    t.state = ClientState::Stopped;
    if !was_bound || lease.server_id == [0; 4] {
        return;
    }
    let mac = net::our_mac();
    if let Some(server_mac) = net::resolve_dst_mac_blocking(lease.server_id, RENEW_ARP_TIMEOUT_MS) {
        let addrs = wire::FrameAddrs {
            src_mac: mac,
            dst_mac: server_mac,
            src_ip: lease.ip,
            dst_ip: lease.server_id,
        };
        let _ = send_message(&wire::release(new_xid(), mac, lease.ip, lease.server_id), &addrs);
        crate::kernel::cli::emit_background_line("nexusai: dhcp lease released");
    }
}
```

In `pub fn bind`, add `net::send_arp_announcement();` right after `track_lease(lease);`. In `poll_selecting`, replace

```rust
    if let Some(lease) = acquire_ipv4_lease(SELECTING_TIMEOUT_LOOPS) {
        let _ = bind(lease);
    }
```

with `let _ = acquire_and_bind(SELECTING_TIMEOUT_LOOPS);`. In the `wire::LeasePhase::Expired` arm, replace the `match acquire_ipv4_lease(SELECTING_TIMEOUT_LOOPS) { … }` with:

```rust
            if acquire_and_bind(SELECTING_TIMEOUT_LOOPS).is_none() {
                relinquish("lease expired with no usable DHCP lease", false);
            }
```

- [ ] **Step 5: netcfg.rs.** In `boot_bring_up`, replace

```rust
    if let Some(lease) = dhcp::acquire_ipv4_lease(BOOT_DHCP_TIMEOUT_LOOPS) {
        if dhcp::bind(lease) {
            return lease.ip;
        }
    }
```

with

```rust
    if let Some(lease) = dhcp::acquire_and_bind(BOOT_DHCP_TIMEOUT_LOOPS) {
        return lease.ip;
    }
```

- [ ] **Step 6: Run the tests and compile.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_`
Expected: all pass, including `duplicate_address_detection_is_wired`.
Run: `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo check --target aarch64-unknown-none --features board-orangepi-5b`.
Expected: `Finished` for both.

- [ ] **Step 7: QEMU regression and the probe line.**

Run: `make test-ota-delivery`
Expected: `test-ota-delivery: PASS`.
Run: `grep -E "nexusai: arp probe 10\.0\.2\.15: no conflict" .state/serial.log`
Expected: a match. SLiRP answers ARP only for its own host, DNS and guestfwd addresses (libslirp `arp_input`), so the probe for the guest address gets no reply.

- [ ] **Step 8: Commit.**

```bash
git add src/kernel/net.rs src/kernel/dhcp.rs src/kernel/netcfg.rs tests/kernel_unit_tests.rs
git commit -m "feat(net): RFC 5227 conflict detection, DHCPDECLINE/RELEASE, ARP announce

Probe an address before using it, decline a DHCP offer that another
host answers for, announce after bind, count and defend later
conflicts, and release the lease before switching to static config
(gap review networking-13).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 7: Persisted static IPv4 configuration (`net_conf.rs` + full `netcfg.rs` policy)

**Files:**
- Create: `src/kernel/net_conf.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod net_conf;` after `pub mod net;`, before `pub mod net_policy;`)
- Rewrite: `src/kernel/netcfg.rs`
- Test: `tests/kernel_unit_tests.rs` (mount `net_conf` next to `net_route`; append the module `net_conf_tests`)

**Interfaces:**
- Consumes: `net_route::{Ipv4Config, ConfigError, validate, mask_from_prefix, format_ipv4, describe_addressing}`, `dhcp::{acquire_and_bind, release, stop, start_selecting, start_selecting_now}`, `net::{probe_address_conflict, set_ipv4_config, send_arp_announcement, send_gratuitous_arp, ipv4_config, ipv4_config_source, is_up}`, `fs::{read_file_path, upsert_file_path, create_dir_path}`, `audit::audit_log`, `crypto::crc32`.
- Produces: `net_conf::{NetConf, NetMode, NetConfError, NET_CONF_PATH, NET_CONF_MAX_BYTES, parse_ipv4, encode, decode, parse_static_args, describe}`, `netcfg::{load_conf, boot_bring_up, configure_static, configure_dhcp, poll}`.

- [ ] **Step 1: Write the failing tests.** Add the mount right after `mod net_route;`:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/net_conf.rs"]
mod net_conf;
```

Append:

```rust
mod net_conf_tests {
    use super::net_conf::*;
    use super::net_route::{mask_from_prefix, ConfigError, Ipv4Config};

    fn lan() -> Ipv4Config {
        Ipv4Config {
            addr: [192, 168, 1, 50],
            netmask: mask_from_prefix(24).unwrap(),
            gateway: Some([192, 168, 1, 1]),
            dns: [Some([192, 168, 1, 1]), Some([9, 9, 9, 9])],
        }
    }

    #[test]
    fn static_round_trip() {
        let c = NetConf { mode: NetMode::Static, static_cfg: lan() };
        let text = encode(&c);
        assert!(text.contains("mode=static\n"));
        assert!(text.contains("prefix=24\n"));
        assert_eq!(decode(text.as_bytes()), Ok(c));
    }

    #[test]
    fn dhcp_round_trip() {
        assert_eq!(decode(encode(&NetConf::DEFAULT).as_bytes()), Ok(NetConf::DEFAULT));
    }

    #[test]
    fn comments_blank_lines_and_crlf_are_tolerated() {
        let text = "# hand note\r\n\r\nversion=1\r\nmode=static\r\naddr=10.20.0.9\r\nprefix=16\r\ngateway=10.20.0.1\r\n";
        let c = decode(text.as_bytes()).unwrap();
        assert_eq!(c.static_cfg.addr, [10, 20, 0, 9]);
        assert_eq!(c.static_cfg.netmask, [255, 255, 0, 0]);
        assert_eq!(c.static_cfg.dns, [None, None]);
    }

    #[test]
    fn corrupted_files_are_rejected_whole() {
        let ok = "version=1\nmode=static\naddr=192.168.1.50\nprefix=24\n";
        assert!(decode(ok.as_bytes()).is_ok());
        assert_eq!(decode(b"version=1\nmode=static\naddr=192.168.1.50\nprefix=24\ncolor=red\n"), Err(NetConfError::UnknownKey));
        assert_eq!(decode(b"version=1\nmode=dhcp\nmode=dhcp\n"), Err(NetConfError::DuplicateKey));
        assert_eq!(decode(b"version=2\nmode=dhcp\n"), Err(NetConfError::BadVersion));
        assert_eq!(decode(b"version=1\n"), Err(NetConfError::MissingMode));
        assert_eq!(decode(b"version=1\nmode=dhcp\naddr=192.168.1.50\n"), Err(NetConfError::BadValue));
        assert_eq!(decode(b"version=1\nmode=static\nprefix=24\n"), Err(NetConfError::MissingAddress));
        assert_eq!(decode(b"version=1\nmode=static\naddr=192.168.1.0\nprefix=24\n"), Err(NetConfError::Invalid(ConfigError::NetworkOrBroadcastAddress)));
        assert_eq!(decode(b"version=1\nmode=static\naddr=192.168.1.50\nprefix=33\n"), Err(NetConfError::BadValue));
        assert_eq!(decode(b"version=1\nmode=turbo\n"), Err(NetConfError::BadValue));
        assert_eq!(decode(b"version=1\nnot a key value line\n"), Err(NetConfError::BadLine));
        assert_eq!(decode(&[0xff, 0xfe]), Err(NetConfError::NotUtf8));
        assert_eq!(decode(&[b'#'; NET_CONF_MAX_BYTES + 1]), Err(NetConfError::TooLarge));
    }

    #[test]
    fn parse_ipv4_is_strict() {
        assert_eq!(parse_ipv4("192.168.1.50"), Some([192, 168, 1, 50]));
        for bad in ["256.1.1.1", "1.2.3", "1.2.3.4.5", "1..3.4", "+1.2.3.4", "1.2.3.4 ", "a.b.c.d", "1234.1.1.1"] {
            assert_eq!(parse_ipv4(bad), None, "{bad}");
        }
    }

    #[test]
    fn cli_static_arguments() {
        let c = parse_static_args("192.168.1.50/24 gw 192.168.1.1 dns 192.168.1.1 9.9.9.9").unwrap();
        assert_eq!(c, lan());
        let no_gw = parse_static_args("192.168.1.50/24").unwrap();
        assert_eq!(no_gw.gateway, None);
        assert_eq!(parse_static_args("192.168.1.50"), Err(NetConfError::BadValue));
        assert_eq!(parse_static_args(""), Err(NetConfError::MissingAddress));
        assert_eq!(parse_static_args("192.168.1.50/24 gw 192.168.2.1"), Err(NetConfError::Invalid(ConfigError::GatewayOffLink)));
        assert_eq!(parse_static_args("192.168.1.50/24 speed 100"), Err(NetConfError::UnknownKey));
        assert_eq!(parse_static_args("192.168.1.50/24 gw 192.168.1.1 gw 192.168.1.2"), Err(NetConfError::DuplicateKey));
        assert_eq!(parse_static_args("192.168.1.50/24 dns"), Err(NetConfError::BadValue));
    }

    #[test]
    fn describe_lines() {
        assert_eq!(describe(&NetConf::DEFAULT), "mode=dhcp");
        let c = NetConf { mode: NetMode::Static, static_cfg: lan() };
        assert_eq!(describe(&c), "mode=static addr=192.168.1.50/24 gw=192.168.1.1 dns=192.168.1.1,9.9.9.9");
    }
}
```

- [ ] **Step 2: Run the tests and confirm they fail.** Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_conf_tests`. Expected: `file not found for module 'net_conf'`.

- [ ] **Step 3: Implement `src/kernel/net_conf.rs`.**

```rust
//! Persisted IPv4 interface configuration (`/etc/net.conf`): pure encode /
//! decode and `net config static` argument parsing.  Host-mounted by
//! tests/kernel_unit_tests.rs as `net_conf`, next to `net_route`, because it
//! reaches the config model as `super::net_route`.
//!
//! Why a file (gap review 2026-09-29 networking-13): fixed clinical devices
//! often sit on VLANs without DHCP, and the only fallback was QEMU's
//! 10.0.2.15.  The format is line-oriented `key=value`, machine-written by
//! `net config`.  Decode is strict — an unknown key, a duplicate key or an
//! invalid address rejects the WHOLE file — so a corrupted file falls back
//! to DHCP instead of half-configuring the interface.  The file is not
//! signed: see the NET plan's owner decision on C-SIGNEDCONF; every write
//! is audited by netcfg.

use super::net_route::{describe_addressing, format_ipv4, mask_from_prefix, validate, ConfigError, Ipv4Config};

pub const NET_CONF_PATH: &str = "/etc/net.conf";
pub const NET_CONF_MAX_BYTES: usize = 512;
const FORMAT_VERSION: &str = "1";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NetMode {
    Dhcp,
    Static,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct NetConf {
    pub mode: NetMode,
    /// Meaningful only for `NetMode::Static`; `Ipv4Config::UNSET` otherwise.
    pub static_cfg: Ipv4Config,
}

impl NetConf {
    pub const DEFAULT: NetConf = NetConf {
        mode: NetMode::Dhcp,
        static_cfg: Ipv4Config::UNSET,
    };
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum NetConfError {
    TooLarge,
    NotUtf8,
    BadLine,
    UnknownKey,
    DuplicateKey,
    BadVersion,
    BadValue,
    MissingMode,
    MissingAddress,
    Invalid(ConfigError),
}

/// Strict dotted quad: exactly four 1-3 digit decimal parts ≤ 255.
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let mut out = [0u8; 4];
    let mut n = 0usize;
    for part in s.split('.') {
        if n == 4 || part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let v: u16 = part.parse().ok()?;
        if v > 255 {
            return None;
        }
        out[n] = v as u8;
        n += 1;
    }
    if n == 4 {
        Some(out)
    } else {
        None
    }
}

pub fn encode(conf: &NetConf) -> alloc::string::String {
    let mut s = alloc::string::String::from(
        "# NexusAI OS IPv4 configuration - written by `net config`; do not hand-edit\n",
    );
    s.push_str("version=1\n");
    match conf.mode {
        NetMode::Dhcp => s.push_str("mode=dhcp\n"),
        NetMode::Static => {
            let c = &conf.static_cfg;
            s.push_str("mode=static\n");
            s.push_str(&alloc::format!("addr={}\n", format_ipv4(c.addr)));
            s.push_str(&alloc::format!("prefix={}\n", c.prefix_len().unwrap_or(0)));
            if let Some(g) = c.gateway {
                s.push_str(&alloc::format!("gateway={}\n", format_ipv4(g)));
            }
            if let Some(d) = c.dns[0] {
                s.push_str(&alloc::format!("dns1={}\n", format_ipv4(d)));
            }
            if let Some(d) = c.dns[1] {
                s.push_str(&alloc::format!("dns2={}\n", format_ipv4(d)));
            }
        }
    }
    s
}

fn put<'a>(slot: &mut Option<&'a str>, v: &'a str) -> Result<(), NetConfError> {
    if slot.is_some() {
        return Err(NetConfError::DuplicateKey);
    }
    *slot = Some(v);
    Ok(())
}

fn opt_ip(v: Option<&str>) -> Result<Option<[u8; 4]>, NetConfError> {
    match v {
        Some(s) => parse_ipv4(s).map(Some).ok_or(NetConfError::BadValue),
        None => Ok(None),
    }
}

pub fn decode(bytes: &[u8]) -> Result<NetConf, NetConfError> {
    if bytes.len() > NET_CONF_MAX_BYTES {
        return Err(NetConfError::TooLarge);
    }
    let text = core::str::from_utf8(bytes).map_err(|_| NetConfError::NotUtf8)?;
    let (mut version, mut mode, mut addr, mut prefix) = (None, None, None, None);
    let (mut gateway, mut dns1, mut dns2) = (None, None, None);
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (key, value) = line.split_once('=').ok_or(NetConfError::BadLine)?;
        let (key, value) = (key.trim(), value.trim());
        match key {
            "version" => put(&mut version, value)?,
            "mode" => put(&mut mode, value)?,
            "addr" => put(&mut addr, value)?,
            "prefix" => put(&mut prefix, value)?,
            "gateway" => put(&mut gateway, value)?,
            "dns1" => put(&mut dns1, value)?,
            "dns2" => put(&mut dns2, value)?,
            _ => return Err(NetConfError::UnknownKey),
        }
    }
    if version != Some(FORMAT_VERSION) {
        return Err(NetConfError::BadVersion);
    }
    match mode {
        Some("dhcp") => {
            if addr.is_some() || prefix.is_some() || gateway.is_some() || dns1.is_some() || dns2.is_some() {
                return Err(NetConfError::BadValue);
            }
            Ok(NetConf::DEFAULT)
        }
        Some("static") => {
            let addr = parse_ipv4(addr.ok_or(NetConfError::MissingAddress)?).ok_or(NetConfError::BadValue)?;
            let prefix: u8 = prefix
                .ok_or(NetConfError::BadValue)?
                .parse()
                .map_err(|_| NetConfError::BadValue)?;
            let netmask = mask_from_prefix(prefix).ok_or(NetConfError::BadValue)?;
            let cfg = Ipv4Config {
                addr,
                netmask,
                gateway: opt_ip(gateway)?,
                dns: [opt_ip(dns1)?, opt_ip(dns2)?],
            };
            validate(&cfg).map_err(NetConfError::Invalid)?;
            Ok(NetConf {
                mode: NetMode::Static,
                static_cfg: cfg,
            })
        }
        Some(_) => Err(NetConfError::BadValue),
        None => Err(NetConfError::MissingMode),
    }
}

/// `net config static A.B.C.D/P [gw A.B.C.D] [dns A.B.C.D [A.B.C.D]]`.
pub fn parse_static_args(text: &str) -> Result<Ipv4Config, NetConfError> {
    let mut it = text.split_ascii_whitespace();
    let cidr = it.next().ok_or(NetConfError::MissingAddress)?;
    let (a, p) = cidr.split_once('/').ok_or(NetConfError::BadValue)?;
    let addr = parse_ipv4(a).ok_or(NetConfError::BadValue)?;
    let prefix: u8 = p.parse().map_err(|_| NetConfError::BadValue)?;
    let netmask = mask_from_prefix(prefix).ok_or(NetConfError::BadValue)?;
    let mut gateway = None;
    let mut dns = [None, None];
    let mut dns_seen = 0usize;
    let mut in_dns_list = false;
    while let Some(tok) = it.next() {
        match tok {
            "gw" | "gateway" => {
                if gateway.is_some() {
                    return Err(NetConfError::DuplicateKey);
                }
                let v = it.next().ok_or(NetConfError::BadValue)?;
                gateway = Some(parse_ipv4(v).ok_or(NetConfError::BadValue)?);
                in_dns_list = false;
            }
            "dns" => {
                if dns_seen != 0 {
                    return Err(NetConfError::DuplicateKey);
                }
                let v = it.next().ok_or(NetConfError::BadValue)?;
                dns[0] = Some(parse_ipv4(v).ok_or(NetConfError::BadValue)?);
                dns_seen = 1;
                in_dns_list = true;
            }
            other if in_dns_list && dns_seen == 1 => {
                dns[1] = Some(parse_ipv4(other).ok_or(NetConfError::BadValue)?);
                dns_seen = 2;
                in_dns_list = false;
            }
            _ => return Err(NetConfError::UnknownKey),
        }
    }
    let cfg = Ipv4Config {
        addr,
        netmask,
        gateway,
        dns,
    };
    validate(&cfg).map_err(NetConfError::Invalid)?;
    Ok(cfg)
}

/// `net config` line.
pub fn describe(conf: &NetConf) -> alloc::string::String {
    match conf.mode {
        NetMode::Dhcp => alloc::string::String::from("mode=dhcp"),
        NetMode::Static => alloc::format!("mode=static {}", describe_addressing(&conf.static_cfg)),
    }
}
```

- [ ] **Step 4: Rewrite `src/kernel/netcfg.rs`** with the full policy. This replaces the Task 4-6 version and keeps its behaviour:

```rust
//! IPv4 bring-up and runtime reconfiguration (gap review 2026-09-29 NET).
//!
//! Policy: persisted static config (`/etc/net.conf`) → DHCP → QEMU-only
//! SLiRP fallback.  `net` owns the data path, `dhcp` the protocol,
//! `net_conf` the file format.  Operator changes are audited
//! (AuditAction::ConfigChange; SOC2 CC8.1, ISO 27001 A.8.9 configuration
//! management).

use crate::kernel::audit::{audit_log, AuditAction, AuditResult};
use crate::kernel::logging::{self, LogOutcome};
use crate::kernel::net_conf::{self, NetConf, NetMode};
use crate::kernel::net_route::{self, ConfigSource, Ipv4Config};
use crate::kernel::{dhcp, fs, net};

/// Boot DHCP budget (unchanged from the pre-2026-09 main.rs value).
const BOOT_DHCP_TIMEOUT_LOOPS: u32 = 2_000_000;

fn tick() -> u64 {
    crate::arch::aarch64::counter_value()
}

/// Persisted configuration; DHCP when the file is absent or rejected.
pub fn load_conf() -> NetConf {
    let mut buf = [0u8; net_conf::NET_CONF_MAX_BYTES + 1];
    let n = match fs::read_file_path(net_conf::NET_CONF_PATH, &mut buf) {
        Ok(n) => n,
        Err(_) => return NetConf::DEFAULT,
    };
    match net_conf::decode(&buf[..n]) {
        Ok(c) => c,
        Err(e) => {
            let line = alloc::format!(
                "nexusai: {} rejected ({:?}); using DHCP",
                net_conf::NET_CONF_PATH,
                e
            );
            crate::kernel::cli::emit_background_line(&line);
            logging::log_security(
                tick(),
                "net",
                "config-load",
                net_conf::NET_CONF_PATH,
                LogOutcome::Failure,
                "decode-rejected",
            );
            NetConf::DEFAULT
        }
    }
}

fn save_conf(conf: &NetConf) -> Result<(), &'static str> {
    let _ = fs::create_dir_path("/etc");
    let text = net_conf::encode(conf);
    fs::upsert_file_path(net_conf::NET_CONF_PATH, text.as_bytes())
        .map_err(|_| "applied but not saved: cannot write /etc/net.conf")?;
    audit_log(
        0,
        AuditAction::ConfigChange,
        "net_ipv4_config",
        AuditResult::Success,
        crate::kernel::crypto::crc32(text.as_bytes()),
    );
    Ok(())
}

/// Configure IPv4 at boot.  Returns the address in use (0.0.0.0 = none).
pub fn boot_bring_up() -> [u8; 4] {
    let conf = load_conf();
    if conf.mode == NetMode::Static {
        match apply_static(&conf.static_cfg) {
            Ok(()) => return conf.static_cfg.addr,
            Err(why) => {
                let line = alloc::format!(
                    "nexusai: static IPv4 config not applied ({}); falling back to DHCP",
                    why
                );
                crate::kernel::cli::emit_background_line(&line);
            }
        }
    }
    if let Some(lease) = dhcp::acquire_and_bind(BOOT_DHCP_TIMEOUT_LOOPS) {
        return lease.ip;
    }
    no_lease_fallback()
}

fn apply_static(cfg: &Ipv4Config) -> Result<(), &'static str> {
    net_route::validate(cfg).map_err(|_| "invalid addressing")?;
    if net::probe_address_conflict(cfg.addr) {
        return Err("address in use on the LAN");
    }
    if !net::set_ipv4_config(*cfg, ConfigSource::Static) {
        return Err("stack refused the configuration");
    }
    dhcp::stop();
    net::send_arp_announcement();
    net::send_gratuitous_arp();
    let line = alloc::format!("nexusai: static ipv4 {}", net_route::describe_addressing(cfg));
    crate::kernel::cli::emit_background_line(&line);
    Ok(())
}

/// `net config static …`: probe, release any DHCP lease, apply, persist, audit.
pub fn configure_static(cfg: Ipv4Config) -> Result<(), &'static str> {
    net_route::validate(&cfg).map_err(|_| "invalid addressing")?;
    if !net::is_up() {
        return Err("network interface is down");
    }
    if cfg.addr != net::ipv4_config().addr && net::probe_address_conflict(cfg.addr) {
        return Err("address in use on the LAN");
    }
    dhcp::release();
    if !net::set_ipv4_config(cfg, ConfigSource::Static) {
        dhcp::start_selecting_now();
        return Err("stack refused the configuration");
    }
    net::send_arp_announcement();
    net::send_gratuitous_arp();
    save_conf(&NetConf {
        mode: NetMode::Static,
        static_cfg: cfg,
    })?;
    logging::log_security(tick(), "net", "ipv4-config", "static", LogOutcome::Success, "operator");
    Ok(())
}

/// `net config dhcp`: persist DHCP mode and start discovery now.
pub fn configure_dhcp() -> Result<(), &'static str> {
    save_conf(&NetConf::DEFAULT)?;
    if net::ipv4_config_source() != ConfigSource::Dhcp {
        let _ = net::set_ipv4_config(Ipv4Config::UNSET, ConfigSource::None);
        dhcp::start_selecting_now();
    }
    logging::log_security(tick(), "net", "ipv4-config", "dhcp", LogOutcome::Success, "operator");
    Ok(())
}

fn no_lease_fallback() -> [u8; 4] {
    dhcp::start_selecting();
    // QEMU virt only: SLiRP's fixed plan
    // (https://wiki.qemu.org/Documentation/Networking#User_Networking_(SLIRP)).
    // Pre-2026-09 every build — including the Orange Pi 5B — silently
    // adopted 10.0.2.15 here (gap review networking-13).
    #[cfg(not(feature = "soc-rk3588"))]
    {
        let slirp = Ipv4Config {
            addr: [10, 0, 2, 15],
            netmask: [255, 255, 255, 0],
            gateway: Some([10, 0, 2, 2]),
            dns: [Some([10, 0, 2, 3]), None],
        };
        if net::set_ipv4_config(slirp, ConfigSource::QemuFallback) {
            crate::kernel::cli::emit_background_line(
                "nexusai: dhcp unavailable, using QEMU SLiRP fallback 10.0.2.15/24 gw 10.0.2.2 (DHCP retries in background)",
            );
            return slirp.addr;
        }
    }
    crate::kernel::cli::emit_background_line(
        "nexusai: dhcp unavailable - no IPv4 address; DHCP retries in background (or: net config static <a.b.c.d>/<prefix> gw <a.b.c.d> dns <a.b.c.d>)",
    );
    [0, 0, 0, 0]
}

/// Periodic upkeep from the 100 Hz service task.
pub fn poll() {
    dhcp::poll();
}
```

Add `pub mod net_conf;` to `src/kernel/mod.rs` between `pub mod net;` and `pub mod net_policy;`. Check the keep-order there with `grep -n "pub mod net" src/kernel/mod.rs`: the result should read net, net_conf, net_policy, net_route, netcfg.

- [ ] **Step 5: Run the tests and compile.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_conf_tests`
Expected: `test result: ok. 7 passed`.
Run: `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo check --target aarch64-unknown-none --features board-orangepi-5b`.
Expected: `Finished` for both.

- [ ] **Step 6: QEMU regression.** Run `make test-ota-delivery`. Expected: `test-ota-delivery: PASS`. The FS is RAM-backed on QEMU, so `/etc/net.conf` is absent at boot and the DHCP path runs.

- [ ] **Step 7: Commit.**

```bash
git add src/kernel/net_conf.rs src/kernel/netcfg.rs src/kernel/mod.rs tests/kernel_unit_tests.rs
git commit -m "feat(net): persisted static IPv4 config with strict /etc/net.conf format

Boot order is now static config -> DHCP -> QEMU-only SLiRP fallback.
Static apply probes for conflicts (RFC 5227), releases a live DHCP
lease, persists, and audits (ConfigChange). A corrupted file falls
back to DHCP instead of half-configuring (gap review networking-13).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 8: Link monitor: PHY polling, speed/duplex re-programming, ARP flush, DHCP on link-up

**Files:**
- Modify: `src/drivers/net_gmac_rk3588.rs` (pure `link_needs_reprogram` after `rtl8211f_decode_physr`, around line 370; `GmacNet::poll_link` after `link_status`, around line 818)
- Modify: `src/drivers/net_virtio.rs` (`VirtioNet::poll_link` after `recv_frame`, around line 724)
- Modify: `src/kernel/net.rs` (`NetState` link fields, `init`, `link_poll`, `link_is_up`)
- Modify: `src/kernel/dhcp.rs` (`on_link_up`)
- Modify: `src/kernel/netcfg.rs` (`poll`)
- Test: `tests/kernel_unit_tests.rs` (`net_gmac_rk3588_tests` and `net_source_guards`)

**Interfaces:**
- Consumes: `net_route::{LinkMonitor, LinkEvent}`; the existing `phy_link_info` and `apply_link_speed` (GMAC, TRM/mainline-cited; **board-verify**).
- Produces: `GmacNet::poll_link(&mut self) -> bool`, `VirtioNet::poll_link(&mut self) -> bool`, `net_gmac_rk3588::link_needs_reprogram`, `net::{link_poll, link_is_up}`, `dhcp::on_link_up`.

- [ ] **Step 1: Write the failing tests.** In `mod net_gmac_rk3588_tests` add:

```rust
    #[test]
    fn link_reprogram_only_on_real_mode_changes() {
        use gmac::{link_needs_reprogram, LinkInfo};
        let down = LinkInfo { up: false, speed_mbps: 0, full_duplex: false };
        let gig = LinkInfo { up: true, speed_mbps: 1000, full_duplex: true };
        let fast = LinkInfo { up: true, speed_mbps: 100, full_duplex: true };
        let bmsr_only = LinkInfo { up: true, speed_mbps: 0, full_duplex: false };
        assert!(link_needs_reprogram(down, gig), "cable plugged in");
        assert!(link_needs_reprogram(gig, fast), "re-plugged into a 100 Mb/s port");
        assert!(link_needs_reprogram(LinkInfo { full_duplex: false, ..gig }, gig), "duplex change");
        assert!(!link_needs_reprogram(gig, gig));
        assert!(!link_needs_reprogram(gig, down), "nothing to program while down");
        assert!(!link_needs_reprogram(down, bmsr_only), "BMSR fallback has no speed encoding");
    }
```

In `mod net_source_guards` add a constant and a test:

```rust
    const NETCFG_RS: &str = include_str!("../src/kernel/netcfg.rs");

    #[test]
    fn link_monitor_is_wired() {
        assert!(NET_RS.contains("net.device.poll_link()"));
        assert!(NET_RS.contains("pub fn link_poll("));
        assert!(NETCFG_RS.contains("dhcp::on_link_up()"));
        assert!(NETCFG_RS.contains("net::link_poll()"));
    }
```

- [ ] **Step 2: Run the tests and confirm they fail.** Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin link_`. Expected: a compile error, `cannot find function 'link_needs_reprogram'`.

- [ ] **Step 3: GMAC driver.** Insert after `rtl8211f_decode_physr` in the pure (host-compiled) section:

```rust
/// True when a fresh PHY sample requires MAC_Configuration + RGMII clock
/// re-programming: the link is up and it was down before, or the
/// negotiated speed/duplex changed.  A BMSR-fallback sample (speed 0) never
/// triggers — `mac_config_speed_bits(0)` has no encoding.  Until 2026-09
/// `apply_link_speed` ran only at probe, so a cable re-plugged into a
/// 100 Mb/s port left the MAC clocked for 1000 Mb/s (gap review
/// networking-04).
pub const fn link_needs_reprogram(prev: LinkInfo, now: LinkInfo) -> bool {
    now.up
        && now.speed_mbps != 0
        && (!prev.up || prev.speed_mbps != now.speed_mbps || prev.full_duplex != now.full_duplex)
}
```

Inside `impl GmacNet` (MMIO section), after `pub fn link_status`:

```rust
        /// 1 Hz link sample for `kernel::net::link_poll`.  Re-reads the PHY
        /// (PHYSR page 0xA43 reg 0x1A, BMSR fallback) and re-applies the
        /// MAC speed/duplex + GRF RGMII clock divider when the negotiated
        /// mode changed — the same `apply_link_speed` probe uses
        /// (dwmac4_core.c / dwmac-rk.c sequence; board-verify).
        pub fn poll_link(&mut self) -> bool {
            let now = phy_link_info(self.base);
            if link_needs_reprogram(self.link, now) {
                apply_link_speed(self.base, now);
            }
            self.link = now;
            now.up
        }
```

- [ ] **Step 4: virtio driver.** In `impl VirtioNet`, after `pub fn recv_frame`:

```rust
    /// Link sample for `kernel::net::link_poll`.  VIRTIO_NET_F_STATUS is not
    /// negotiated (only F_MAC + VERSION_1), so the device exposes no link
    /// bit; QEMU's virtual link is treated as always up.
    pub fn poll_link(&mut self) -> bool {
        true
    }
```

- [ ] **Step 5: net.rs.** Add to `NetState`:

```rust
    /// Debounced PHY link state (net_route::LinkMonitor, 1 Hz samples).
    link: net_route::LinkMonitor,
    link_last_poll_ms: u64,
```

In `init`, change `let device = match nic::probe() {` to `let mut device = match nic::probe() {`. Add `let initial_up = device.poll_link();` after `let our_mac = device.mac;`, and add these two fields to the `NetState { … }` literal:

```rust
            link: net_route::LinkMonitor::new(initial_up),
            link_last_poll_ms: 0,
```

Add after `pub fn address_conflicts()`:

```rust
const LINK_POLL_INTERVAL_MS: u64 = 1_000;

/// Sample the NIC link once per LINK_POLL_INTERVAL_MS and report debounced
/// transitions.  Down: neighbour cache flushed (pinned gateway re-resolves
/// on the next frame).  Called from netcfg::poll, which drives DHCP.
pub fn link_poll() -> Option<net_route::LinkEvent> {
    let net = net_state()?;
    let now = now_ms();
    if now.saturating_sub(net.link_last_poll_ms) < LINK_POLL_INTERVAL_MS {
        return None;
    }
    net.link_last_poll_ms = now;
    let up = net.device.poll_link();
    let ev = net.link.sample(up)?;
    match ev {
        net_route::LinkEvent::WentDown => {
            net.arp.flush();
            logging::log_network(
                crate::arch::aarch64::counter_value(),
                "net",
                "link-down",
                "eth",
                logging::LogOutcome::Failure,
                "phy-link-lost",
            );
        }
        net_route::LinkEvent::CameUp => logging::log_network(
            crate::arch::aarch64::counter_value(),
            "net",
            "link-up",
            "eth",
            logging::LogOutcome::Info,
            "phy-link-up",
        ),
    }
    Some(ev)
}

pub fn link_is_up() -> bool {
    net_state().map_or(false, |n| n.link.is_up())
}
```

- [ ] **Step 6: dhcp.rs.** Add after `pub fn stop()`:

```rust
/// Link came back: verify a still-valid lease with an INIT-REBOOT REQUEST
/// (RFC 2131 §3.2 — the cable may now be on a different network), or retry
/// discovery immediately when unbound.
pub fn on_link_up() {
    let t = track();
    match t.state {
        ClientState::Bound => t.reverify_now = true,
        ClientState::Selecting => {
            t.selecting_attempts = 0;
            t.last_attempt_tick = 0;
        }
        ClientState::Stopped => {}
    }
}
```

- [ ] **Step 7: netcfg.rs.** Add `LinkEvent` to the `net_route` import (`use crate::kernel::net_route::{self, ConfigSource, Ipv4Config, LinkEvent};`) and replace `pub fn poll()` with:

```rust
/// Periodic upkeep from the 100 Hz service task: link monitor, then DHCP.
pub fn poll() {
    if let Some(ev) = net::link_poll() {
        match ev {
            LinkEvent::WentDown => crate::kernel::cli::emit_background_line("nexusai: eth link down"),
            LinkEvent::CameUp => {
                crate::kernel::cli::emit_background_line("nexusai: eth link up");
                if net::ipv4_config_source() == ConfigSource::Static {
                    net::send_arp_announcement();
                    net::send_gratuitous_arp();
                } else {
                    dhcp::on_link_up();
                }
            }
        }
    }
    // No DHCP traffic into a dead link.  Lease timers keep running (elapsed
    // time is measured from bind), so an expiry during a long unplug is
    // handled at the next link-up.
    if net::link_is_up() {
        dhcp::poll();
    }
}
```

- [ ] **Step 8: Run the tests and compile.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_gmac_rk3588_tests`
Expected: all pass, including `link_reprogram_only_on_real_mode_changes`.
Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_source_guards`
Expected: all pass.
Run: `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo check --target aarch64-unknown-none --features board-orangepi-5b`.
Expected: `Finished` for both. The second check compiles `GmacNet::poll_link`.

- [ ] **Step 9: QEMU regression.** Run `make test-ota-delivery`. Expected: PASS, and `grep -c "nexusai: eth link" .state/serial.log` prints `0`, because virtio is always up and no spurious events fire.

- [ ] **Step 10: Commit.**

```bash
git add src/drivers/net_gmac_rk3588.rs src/drivers/net_virtio.rs src/kernel/net.rs src/kernel/dhcp.rs src/kernel/netcfg.rs tests/kernel_unit_tests.rs
git commit -m "feat(net): debounced link monitor with speed re-apply and DHCP on link-up

GMAC1 PHY is sampled at 1 Hz; two consecutive samples are needed for a
transition. Link down flushes ARP; link up re-programs MAC speed/duplex
when it changed and re-verifies the DHCP lease with INIT-REBOOT
(gap review networking-04).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 9: Operator CLI (`net status|arp|config|dhcp`) and the `test-net-routing` QEMU expect test

**Files:**
- Modify: `src/kernel/net.rs` (`arp_describe`, `arp_flush`)
- Modify: `src/kernel/cli.rs` (`handle_net_command`, anchor `fn handle_net_command(args: &[u8], uart: &mut drivers::uart::Uart) {`; new helpers after it; delegation tier, anchor `if name == b"net" || name == b"net_status" || name == b"network_status" {` inside the tier function around line 16415; `handle_net_reach_command`, anchor `Some(_slot) => {`)
- Modify: `Makefile` (new target after `test-ota-delivery`, whose recipe ends with `echo "test-ota-delivery: PASS"`)
- Test: `tests/kernel_unit_tests.rs` (`net_source_guards`)

**Interfaces:**
- Consumes: `net_route::{describe, describe_addressing, describe_arp, ArpState}`, `net_conf::{parse_static_args, describe}`, `netcfg::{load_conf, configure_static, configure_dhcp}`, `dhcp::{force_renew, RenewResult, status_line}`, `net::{ipv4_config, ipv4_config_source, link_is_up, address_conflicts, client_close}`.
- Produces: `net::{arp_describe, arp_flush}` and the operator verbs.

- [ ] **Step 1: Write the failing guard.**

```rust
    #[test]
    fn net_cli_verbs_exist() {
        const CLI_RS: &str = include_str!("../src/kernel/cli.rs");
        for f in ["fn handle_net_arp_command(", "fn handle_net_config_command(", "fn handle_net_dhcp_command("] {
            assert!(CLI_RS.contains(f), "missing {f}");
        }
        assert!(CLI_RS.contains("net ipv4: "));
        // The only `Some(_slot) => {` in cli.rs today is net-reach's leak.
        assert!(!CLI_RS.contains("Some(_slot) => {"), "net-reach must close its probe slot");
    }
```

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_cli_verbs_exist`. Expected: FAIL.

- [ ] **Step 2: net.rs helpers** (after `pub fn link_is_up()`):

```rust
/// `net arp` listing: one line per non-empty neighbour entry.
pub fn arp_describe() -> alloc::vec::Vec<alloc::string::String> {
    let Some(net) = net_state() else {
        return alloc::vec::Vec::new();
    };
    let now = now_ms();
    net.arp
        .entries()
        .iter()
        .filter(|e| e.state != net_route::ArpState::Empty)
        .map(|e| net_route::describe_arp(e, now))
        .collect()
}

/// `net arp flush`: forget neighbours; the pinned gateway re-resolves.
pub fn arp_flush() {
    if let Some(net) = net_state() {
        net.arp.flush();
    }
    logging::log_security(
        crate::arch::aarch64::counter_value(),
        "net",
        "arp-flush",
        "operator",
        logging::LogOutcome::Info,
        "cli",
    );
}
```

- [ ] **Step 3: cli.rs: `net` verbs.** Replace the opening of `handle_net_command`

```rust
fn handle_net_command(args: &[u8], uart: &mut drivers::uart::Uart) {
    let (subcmd, _) = split_once_space(trim_spaces(args));
    if !subcmd.is_empty() && subcmd != b"status" {
        uart.write_line("net: usage: net status");
        return;
    }
```

with

```rust
const NET_USAGE: &str = "net: usage: net [status] | net arp [flush] | net config [show | dhcp | static <a.b.c.d>/<prefix> [gw <a.b.c.d>] [dns <a.b.c.d> [<a.b.c.d>]]] | net dhcp [renew]";

fn handle_net_command(args: &[u8], uart: &mut drivers::uart::Uart) {
    let (subcmd, rest) = split_once_space(trim_spaces(args));
    let rest = trim_spaces(rest);
    if subcmd == b"arp" {
        handle_net_arp_command(rest, uart);
        return;
    }
    if subcmd == b"config" {
        handle_net_config_command(rest, uart);
        return;
    }
    if subcmd == b"dhcp" {
        handle_net_dhcp_command(rest, uart);
        return;
    }
    if !subcmd.is_empty() && subcmd != b"status" {
        uart.write_line(NET_USAGE);
        return;
    }
```

Directly before the line `    // Link / IP (WiFi is the primary interface on the target hardware).` insert:

```rust
    // IPv4 configuration actually in force (gap review 2026-09-29 NET):
    // address/prefix, gateway, resolvers and where they came from.
    if kernel::net::is_up() {
        let ipv4 = alloc::format!(
            "net ipv4: {}",
            kernel::net_route::describe(
                &kernel::net::ipv4_config(),
                kernel::net::ipv4_config_source()
            )
        );
        uart.write_line(&ipv4);
        uart.write_line(if kernel::net::link_is_up() {
            "net eth-link: up"
        } else {
            "net eth-link: down"
        });
        let dhcp = alloc::format!("net dhcp: {}", kernel::dhcp::status_line());
        uart.write_line(&dhcp);
        let conflicts = kernel::net::address_conflicts();
        if conflicts > 0 {
            let warn = alloc::format!(
                "net WARNING: {} ARP claim(s) of our address by another host (RFC 5227)",
                conflicts
            );
            uart.write_line(&warn);
        }
    }
```

Change the final detail line of the function to:

```rust
    uart.write_line(
        "net detail: 'net arp' | 'net config' | 'net dhcp' | 'servers' (inbound) | 'virtio' (counters) | 'wifi status' | 'fw status' | 'net-reach <host>'",
    );
```

Add after `handle_net_command`:

```rust
fn handle_net_arp_command(args: &[u8], uart: &mut drivers::uart::Uart) {
    if args == b"flush" {
        kernel::net::arp_flush();
        uart.write_line("net arp: flushed (pinned gateway re-resolves on next use)");
        return;
    }
    if !args.is_empty() {
        uart.write_line("net arp: usage net arp [flush]");
        return;
    }
    let lines = kernel::net::arp_describe();
    if lines.is_empty() {
        uart.write_line("net arp: empty");
        return;
    }
    for l in lines.iter() {
        let line = alloc::format!("net arp: {l}");
        uart.write_line(&line);
    }
}

fn handle_net_config_command(args: &[u8], uart: &mut drivers::uart::Uart) {
    let (verb, rest) = split_once_space(args);
    if verb.is_empty() || verb == b"show" {
        let line = alloc::format!(
            "net config: {}",
            kernel::net_conf::describe(&kernel::netcfg::load_conf())
        );
        uart.write_line(&line);
        return;
    }
    if verb == b"dhcp" {
        match kernel::netcfg::configure_dhcp() {
            Ok(()) => uart.write_line("net config: mode=dhcp saved; discovery starts on the next service tick"),
            Err(e) => uart.write_line(&alloc::format!("net config: failed ({e})")),
        }
        return;
    }
    if verb == b"static" {
        let Ok(text) = core::str::from_utf8(trim_spaces(rest)) else {
            uart.write_line(NET_USAGE);
            return;
        };
        let cfg = match kernel::net_conf::parse_static_args(text) {
            Ok(c) => c,
            Err(e) => {
                uart.write_line(&alloc::format!("net config: rejected ({e:?})"));
                return;
            }
        };
        match kernel::netcfg::configure_static(cfg) {
            Ok(()) => {
                let line = alloc::format!(
                    "net config: static {} saved and applied",
                    kernel::net_route::describe_addressing(&cfg)
                );
                uart.write_line(&line);
            }
            Err(e) => uart.write_line(&alloc::format!("net config: failed ({e})")),
        }
        return;
    }
    uart.write_line(NET_USAGE);
}

fn handle_net_dhcp_command(args: &[u8], uart: &mut drivers::uart::Uart) {
    if args == b"renew" {
        uart.write_line(match kernel::dhcp::force_renew() {
            kernel::dhcp::RenewResult::Renewed => "net dhcp: renewed",
            kernel::dhcp::RenewResult::Nak => {
                "net dhcp: server NAKed - address relinquished, rediscovering"
            }
            kernel::dhcp::RenewResult::NoReply => {
                "net dhcp: renew got no reply (lease kept until T2/expiry)"
            }
            kernel::dhcp::RenewResult::NotBound => {
                "net dhcp: no lease bound (static config or still discovering)"
            }
        });
        return;
    }
    if !args.is_empty() {
        uart.write_line("net dhcp: usage net dhcp [renew]");
        return;
    }
    let line = alloc::format!("net dhcp: {}", kernel::dhcp::status_line());
    uart.write_line(&line);
}
```

- [ ] **Step 4: cli.rs: delegation tier.** In the tier function, replace

```rust
    if name == b"net" || name == b"net_status" || name == b"network_status" {
        let (subcmd, _) = split_once_space(args);
        // `net status` is read-only (link/IP/firewall summary).  Advisory so a
        // natural-language "is the network up?" runs without elevated autonomy.
        if subcmd.is_empty() || subcmd == b"status" {
            return ConsoleDelegationTier::Advisory;
        }
        return ConsoleDelegationTier::Full;
    }
```

with

```rust
    if name == b"net" || name == b"net_status" || name == b"network_status" {
        let (subcmd, rest) = split_once_space(args);
        let rest = trim_spaces(rest);
        // Read-only views (`net status`, `net arp`, `net config [show]`,
        // `net dhcp`) are Advisory so "is the network up?" runs without
        // elevated autonomy.  `net arp flush`, `net config dhcp|static` and
        // `net dhcp renew` change live addressing/routing and stay Full.
        if subcmd.is_empty()
            || subcmd == b"status"
            || (subcmd == b"arp" && rest.is_empty())
            || (subcmd == b"config" && (rest.is_empty() || rest == b"show"))
            || (subcmd == b"dhcp" && rest.is_empty())
        {
            return ConsoleDelegationTier::Advisory;
        }
        return ConsoleDelegationTier::Full;
    }
```

- [ ] **Step 5: cli.rs: `net-reach` must not leak its probe slot.** In `handle_net_reach_command`, replace `Some(_slot) => {` with:

```rust
        Some(slot) => {
            // Probe only: release the client slot (MAX_TCP_CLIENT_CONNS = 4)
            // instead of leaving it Established until the peer closes.
            kernel::net::client_close(slot);
```

- [ ] **Step 6: Makefile: `test-net-routing`.** Insert after the `test-ota-delivery` recipe. Recipe lines start with a TAB.

```make
test-net-routing:
	# NET workstream (gap review 2026-09-29 networking-01/03/13): proves the
	# stack routes by the DHCP lease instead of QEMU SLiRP's 10.0.2.x
	# literals.  SLiRP is moved to 192.168.76.0/24 (host .2, DNS .3, first
	# lease .15), so any surviving 10.0.2.2 hard-code fails here.  Covers
	# DHCP option 1/3/6 install, RFC 5227 probe, gateway ARP pin, on-link
	# ping, unicast DHCP renew, on-link TCP (ota fetch to the SLiRP host),
	# static config without a gateway (no route) and with one, and the
	# switch back to DHCP.  Same boot prerequisites as test-ota-delivery.
	@$(PYTHON) -c "from pathlib import Path; import os; p = Path('$(STATE_DIR)/fs_key_seed.bin'); p.write_bytes(os.urandom(32)) if not p.exists() else None"
	@NEXUSAI_FS_KEY_SEED_PATH=$(STATE_DIR)/fs_key_seed.bin \
	NEXUSAI_FS_KEY_PERSISTENCE_STRATEGY=provisioned-hmac \
	NEXUSAI_OTA_TRUSTED_PUBKEY=$(shell xxd -p -c 64 tests/fixtures/ota/fixture_ed.pub) \
	$(MAKE) build DISPLAY_FEATURES=display-virtio-gpu >/dev/null
	@mkdir -p $(STATE_DIR)
	@dd if=/dev/zero of=$(STATE_DIR)/net-routing-test.img bs=1m count=64 2>/dev/null
	@rm -f /tmp/edgenet.in /tmp/edgenet.out $(STATE_DIR)/serial-net.log
	@mkfifo /tmp/edgenet.in /tmp/edgenet.out
	@HTTP_PORT=$$($(PYTHON) -c "import socket; s=socket.socket(); s.bind(('127.0.0.1',0)); print(s.getsockname()[1]); s.close()"); \
	$(PYTHON) -m http.server $$HTTP_PORT --bind 127.0.0.1 --directory tests/fixtures/ota >/dev/null 2>&1 & http_pid=$$!; \
	cat /tmp/edgenet.out > $(STATE_DIR)/serial-net.log & outpid=$$!; \
	qemu-system-aarch64 \
		-M virt \
		$(QEMU_CPU) \
		-smp 4 \
		-m 512M \
		-display none \
		-monitor none \
		-device virtio-gpu-pci \
		-drive if=none,file=$(STATE_DIR)/net-routing-test.img,format=raw,id=vdisk0 \
		-device virtio-blk-pci,drive=vdisk0 \
		-device virtio-net-pci,netdev=net0 \
		-netdev user,id=net0,net=192.168.76.0/24,host=192.168.76.2,dns=192.168.76.3,dhcpstart=192.168.76.15 \
		-serial pipe:/tmp/edgenet \
		-kernel $(KERNEL_ELF) & qpid=$$!; \
	{ sleep 14; \
	  printf 'net status\n'; sleep 3; \
	  printf 'net arp\n'; sleep 2; \
	  printf 'ping 192.168.76.2\n'; sleep 5; \
	  printf 'net dhcp renew\n'; sleep 5; \
	  printf 'ota fetch 192.168.76.2 %s /artifact_ed25519.nxota /fixture_image.bin\n' $$HTTP_PORT; sleep 20; \
	  printf 'net config static 192.168.76.50/24 dns 192.168.76.3\n'; sleep 4; \
	  printf 'ping 8.8.8.8\n'; sleep 3; \
	  printf 'net config static 192.168.76.50/24 gw 192.168.76.2 dns 192.168.76.3\n'; sleep 4; \
	  printf 'net status\n'; sleep 3; \
	  printf 'ping 192.168.76.2\n'; sleep 5; \
	  printf 'net config dhcp\n'; sleep 10; \
	  printf 'net status\n'; sleep 3; \
	} > /tmp/edgenet.in; \
	kill $$qpid >/dev/null 2>&1 || true; kill $$outpid >/dev/null 2>&1 || true; kill $$http_pid >/dev/null 2>&1 || true; \
	L=$(STATE_DIR)/serial-net.log; \
	grep -Eq "NexusAI OS: uart cli ready" $$L || { echo "test-net-routing: missing CLI banner"; exit 1; }; \
	grep -Eq "nexusai: arp probe 192\.168\.76\.15: no conflict" $$L || { echo "test-net-routing: RFC 5227 probe line missing"; exit 1; }; \
	grep -Eq "nexusai: dhcp ip=192\.168\.76\.15 mask=255\.255\.255\.0 gw=192\.168\.76\.2 dns=192\.168\.76\.3" $$L || { echo "test-net-routing: DHCP options 1/3/6 not installed"; exit 1; }; \
	grep -Eq "net ipv4: addr=192\.168\.76\.15/24 gw=192\.168\.76\.2 dns=192\.168\.76\.3 src=dhcp" $$L || { echo "test-net-routing: net status ipv4 line wrong"; exit 1; }; \
	grep -Eq "net arp: 192\.168\.76\.2 52:55:c0:a8:4c:02 reachable pinned" $$L || { echo "test-net-routing: gateway not pinned/resolved"; exit 1; }; \
	grep -Eq "net dhcp: renewed" $$L || { echo "test-net-routing: unicast DHCP renew failed"; exit 1; }; \
	grep -Eq "ota: candidate staged slot=B version=7" $$L || { echo "test-net-routing: on-link TCP (ota fetch) failed"; exit 1; }; \
	grep -Eq "ping: no route to host" $$L || { echo "test-net-routing: no-gateway static config still routed off-link"; exit 1; }; \
	grep -Eq "net ipv4: addr=192\.168\.76\.50/24 gw=192\.168\.76\.2 dns=192\.168\.76\.3 src=static" $$L || { echo "test-net-routing: static config not applied"; exit 1; }; \
	[ $$(grep -c "ping: reply seq=1" $$L) -ge 2 ] || { echo "test-net-routing: ping via dhcp and static config did not both reply"; exit 1; }; \
	[ $$(grep -c "nexusai: dhcp lease acquired" $$L) -ge 2 ] || { echo "test-net-routing: 'net config dhcp' did not re-acquire"; exit 1; }; \
	! grep -Eq "net config: (failed|rejected)" $$L || { echo "test-net-routing: net config error"; exit 1; }; \
	! grep -Eq "(gw|dns|addr|ip)=10\.0\.2\." $$L || { echo "test-net-routing: SLiRP 10.0.2.x leaked into the config"; exit 1; }; \
	echo "test-net-routing: PASS"
```

The expected ARP MAC is derived, not guessed. libslirp answers ARP for its virtual host with `52:55` followed by the four IPv4 bytes (`special_ethaddr` plus the target IP in `arp_input`), so 192.168.76.2 maps to `52:55:c0:a8:4c:02`.

- [ ] **Step 7: Run the host tests, compile and run QEMU.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_`
Expected: all pass.
Run: `make test-net-routing`
Expected: last line `test-net-routing: PASS`.

If a single grep fails, diagnose it from `.state/serial-net.log`:
- "gateway not pinned/resolved" with `net arp: 192.168.76.2 --:--:--:--:--:-- incomplete` means ARP requests leave the guest but replies are not learned. Check `handle_arp`'s `on_arp` call.
- "unicast DHCP renew failed" with `net dhcp: renew got no reply` means SLiRP did not answer the unicast REQUEST. The fallback broadcast path must still work, so check `request_exchange`'s addressing.
- "no-gateway static config still routed off-link" means `net_route::next_hop` is not consulted in `ping_send`.

Then run `make test-ota-delivery` and `make test-cli`. Expected: both PASS (regression).
Optional, when time allows: `make test-medical-e2e`. Expected: PASS, because its DHCP wait line is unchanged.

- [ ] **Step 8: Commit.**

```bash
git add src/kernel/net.rs src/kernel/cli.rs Makefile tests/kernel_unit_tests.rs
git commit -m "feat(net): net status/arp/config/dhcp verbs and test-net-routing QEMU test

Operators can see the installed IPv4 config, ARP table and DHCP state,
set a persisted static address, and force a renewal. The new expect
test runs SLiRP on 192.168.76.0/24 so any 10.0.2.x hard-code fails.
net-reach now closes its probe slot.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 10: DNS: resolvers from the interface config, next-hop resolution, strict reply matching, no public fallback; fix the NTP source-port drop

**Files:**
- Modify: `src/kernel/dns.rs` (`DnsState` 190-232; `init` 244-262; delete `set_nameserver` 314-320; `resolve` from `// 2. Issue query – try primary, then secondary.` through the end of the function, 365-428; `resolve6_internal_unused` 474-490; `query_a` and `query_aaaa` gateway guards 672-678 and 782-785; delete `ensure_gateway_mac_ready` 641-666 and `gateway_mac` 1290-1320; `send_udp_packet` MAC selection 1340-1343; `poll_udp_response` 1396-1500)
- Modify: `src/kernel/ntp.rs:261` (one call site)
- Modify: `src/kernel/dhcp.rs` (remove the `set_nameserver` call in `bind`)
- Modify: `SECURITY.md:90`, `README.md:911`, `src/kernel/https_client.rs:445-448`
- Test: `tests/kernel_unit_tests.rs` (`net_source_guards`)

**Interfaces:**
- Consumes: `net::{ipv4_config, resolve_dst_mac_blocking, next_hop, cached_mac}`.
- Produces: the signature change `dns::poll_udp_response(src_port: u16, expected_src_ip: [u8; 4], expected_src_port: u16, buf: &mut [u8], timeout_loops: u32) -> Option<usize>`. `dns::set_nameserver` is removed.

- [ ] **Step 1: Write the failing guards.**

```rust
    #[test]
    fn dns_uses_configured_resolvers_only() {
        const DNS_RS: &str = include_str!("../src/kernel/dns.rs");
        const NTP_RS: &str = include_str!("../src/kernel/ntp.rs");
        for banned in ["[8, 8, 8, 8]", "[8, 8, 4, 4]", "10, 0, 2", "guest_on_slirp", "pub fn set_nameserver", "fn gateway_mac(", "wifi_rk3588::get_network_config"] {
            assert!(!DNS_RS.contains(banned), "dns.rs still contains {banned:?} (gap review networking-14)");
        }
        assert!(DNS_RS.contains("net::ipv4_config().dns"));
        assert!(DNS_RS.contains("expected_src_port"));
        // Whitespace-normalised: rustfmt wraps this call over several lines.
        let ntp_flat: String = NTP_RS.split_whitespace().collect();
        assert!(
            ntp_flat.contains("poll_udp_response(src_port,ip_bytes,SNTP_PORT,"),
            "SNTP replies come from port 123, not 53"
        );
        assert!(!DHCP_RS.contains("set_nameserver"));
    }
```

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin dns_uses_configured_resolvers_only`. Expected: FAIL.

- [ ] **Step 2: dns.rs state and init.** Replace the `DnsState` struct and its `new()` with the version below. Keep `alloc_src_port` and the rest of the `impl` unchanged.

```rust
struct DnsState {
    /// A-record cache.
    cache_a: [CacheEntryA; CACHE_SIZE],
    /// AAAA-record cache.
    cache_aaaa: [CacheEntryAAAA; CACHE_SIZE],
    /// Currently outstanding (in-flight) query, used to validate the matching
    /// response.  Single-threaded resolver → single slot.
    outstanding: OutstandingQuery,
}

impl DnsState {
    const fn new() -> Self {
        Self {
            cache_a: [CacheEntryA::empty(); CACHE_SIZE],
            cache_aaaa: [CacheEntryAAAA::empty(); CACHE_SIZE],
            outstanding: OutstandingQuery::empty(),
        }
    }
```

In `init`, change the log detail `"8.8.8.8,8.8.4.4"` to `"resolvers-from-ipv4-config"`. Update the file-header bullet `//   • Configurable primary/secondary nameservers` to `//   • Resolvers taken from the interface's Ipv4Config (DHCP option 6 or `net config static … dns`) — no public fallback since 2026-09`. Delete `pub fn set_nameserver`, together with its doc comment. Before 2026-09 it was a silent no-op at boot, because `dns::init()` ran lazily on the first `resolve`, after main.rs had called it.

- [ ] **Step 3: `resolve` / `resolve6_internal_unused`.** Replace everything from `    // 2. Issue query – try primary, then secondary.` to the end of `resolve` with:

```rust
    // 2. Query the resolvers the interface configuration carries (DHCP
    //    option 6, or `net config static … dns`).  There is deliberately NO
    //    public fallback: until 2026-09 lookups fell back to Google
    //    (8.8.8.8/8.8.4.4), the Wi-Fi/cellular stubs' DNS and QEMU SLiRP
    //    addresses, leaking clinical hostnames off-network whenever the
    //    local resolver was slow (gap review networking-14).
    let resolvers = crate::kernel::net::ipv4_config().dns;
    if resolvers.iter().all(Option::is_none) {
        audit_dns_drop("dns_no_resolver");
        crate::drivers::uart::Uart::new()
            .write_line("dns: drop no-resolver-configured (DHCP gave none; set one with 'net config static ... dns <ip>')");
        return None;
    }
    for ns in resolvers.iter().flatten() {
        if let Some(addr) = query_a_with_retry(hostname, *ns, 2) {
            return Some(addr);
        }
    }
    let first = resolvers.iter().flatten().next().copied();
    let hop_resolved = first
        .and_then(crate::kernel::net::next_hop)
        .and_then(crate::kernel::net::cached_mac)
        .is_some();
    crate::drivers::uart::Uart::new().write_line(if hop_resolved {
        "dns: drop query-no-response (all configured resolvers failed)"
    } else {
        "dns: drop next-hop-unresolved (resolver or gateway did not answer ARP)"
    });
    None
}
```

In `resolve6_internal_unused`, replace the tail starting at `    let ns = {` with:

```rust
    for ns in crate::kernel::net::ipv4_config().dns.iter().flatten() {
        if let Some(addr) = query_aaaa(hostname, *ns) {
            return Some(addr);
        }
    }
    None
}
```

- [ ] **Step 4: Resolve the next hop, not a hard-wired gateway.** Delete `fn ensure_gateway_mac_ready` (with its doc comment) and `fn gateway_mac` (with its doc comment). Add near the top constants:

```rust
/// ARP wait for the resolver's next hop (the resolver itself when on-link,
/// else the default gateway).
const DNS_ARP_TIMEOUT_MS: u64 = 1_500;
```

In `query_a`, replace

```rust
    // Refuse to send if the gateway MAC has not been resolved — sending DNS
    // to the broadcast MAC lets every host on the segment race the legitimate
    // answer (CRITICAL fix #6).
    if !ensure_gateway_mac_ready() {
        audit_dns_drop("dns_no_gateway");
        return None;
    }
```

with

```rust
    // Refuse to send until the next hop's MAC is resolved — sending DNS to
    // the broadcast MAC lets every host on the segment race the legitimate
    // answer (CRITICAL fix #6).  The next hop is the resolver itself when
    // on-link, else the default gateway (net_route::next_hop).
    if crate::kernel::net::resolve_dst_mac_blocking(ns, DNS_ARP_TIMEOUT_MS).is_none() {
        audit_dns_drop("dns_no_next_hop");
        return None;
    }
```

Make the same replacement for the `if !ensure_gateway_mac_ready() { … }` block in `query_aaaa`. In `send_udp_packet`, replace

```rust
    let dst_mac = match gateway_mac() {
        Some(m) => m,
        None => return false,
    };
```

with

```rust
    let dst_mac = match crate::kernel::net::resolve_dst_mac_blocking(dst_ip, DNS_ARP_TIMEOUT_MS) {
        Some(m) => m,
        None => return false,
    };
```

Also update `send_udp_packet`'s doc line "Uses our own IP/MAC from net.rs, and routes via the gateway MAC." to "Uses our own IP/MAC from net.rs and the destination's next-hop MAC (on-link host or default gateway)."

- [ ] **Step 5: `poll_udp_response`: strict matching that does not swallow other traffic.** Change the signature to

```rust
pub fn poll_udp_response(
    src_port: u16,
    expected_src_ip: [u8; 4],
    expected_src_port: u16,
    buf: &mut [u8],
    timeout_loops: u32,
) -> Option<usize> {
```

Then replace the block from `        // IMPORTANT fix: verify source IP matches the nameserver we addressed.` down through the `if dst_port != src_port { … continue; }` block with:

```rust
        let udp_off = ETH_HDR + ihl;
        let udp = &frame[udp_off..];
        let src_udp_port = u16::from_be_bytes([udp[0], udp[1]]);
        let dst_port = u16::from_be_bytes([udp[2], udp[3]]);

        // Not addressed to our ephemeral port: someone else's datagram
        // (camstream, a DHCP reply, …) — re-inject it instead of dropping it.
        if dst_port != src_port {
            crate::kernel::net::process_frame_pub(frame);
            continue;
        }

        // IMPORTANT fix: the reply must come from the server we addressed and
        // its service port (53 for DNS, 123 for SNTP).  The SLiRP relaxation
        // (accept 10.0.2.2/.3 from any port) is gone: resolvers now come from
        // DHCP, so on QEMU we query 10.0.2.3 directly.  The old DNS-only port
        // check also silently dropped every SNTP reply (port 123) on real LANs.
        let src_ip = [ip[12], ip[13], ip[14], ip[15]];
        if src_ip != expected_src_ip {
            audit_dns_drop("dns_src_ip_mismatch");
            continue;
        }
        if src_udp_port != expected_src_port {
            audit_dns_drop("dns_src_port_invalid");
            continue;
        }
```

The replaced range already contained the old `udp_off`/`udp`/`src_udp_port`/`dst_port` bindings and the old port check, so none of them survive twice. Keep the `udp_len` validation and the payload copy that follow unchanged. Update the two DNS callers to pass `DNS_PORT`, i.e. `poll_udp_response(src_port, ns_ip, DNS_PORT, &mut rx_buf, 2_000_000)?`. In `src/kernel/ntp.rs:261`, change `dns::poll_udp_response(src_port, ip_bytes, &mut response, NTP_TIMEOUT_LOOPS)` to `dns::poll_udp_response(src_port, ip_bytes, SNTP_PORT, &mut response, NTP_TIMEOUT_LOOPS)`.

- [ ] **Step 6: dhcp.rs.** In `bind`, delete

```rust
    if let Some(d) = lease.dns[0] {
        crate::kernel::dns::set_nameserver(d);
    }
```

DNS now reads `net::ipv4_config().dns`, which the same `set_ipv4_config` call installed.

- [ ] **Step 7: Fix the three contradictory statements.**
  - `SECURITY.md:90`: replace the row `| No DNS support | TLS SNI is hostname-based; no DNS resolution | Configure endpoints by IP address |` with `| DNS is plain UDP (no DNSSEC, DoT or DoH) | An on-path attacker between the device and its resolver can spoof answers; mitigated by random TXID + source port, answer validation, rebinding guard and post-resolve NetPolicy IP check. Resolvers come only from DHCP option 6 or the operator's static config; there is no public fallback | Use a resolver on the managed clinical network; TLS endpoints still authenticate the server |`.
  - `README.md:911`: replace `The current client requires numeric IP targets because DNS resolution is not implemented yet.` with `Targets may be a hostname (resolved through the interface's DHCP/static DNS servers and gated by NetPolicy) or a numeric IPv4 address.`
  - `src/kernel/https_client.rs:446-447`: replace `/// DNS resolution is not implemented (bare-metal); callers must supply` / `/// the resolved IP or a configuration-time gateway IP for the provider.` with `/// Callers resolve the host with `dns::resolve` (resolvers from the` / `/// interface's Ipv4Config) and re-check it with `NET_POLICY.is_ip_allowed`.`

- [ ] **Step 8: Run the tests, compile, run QEMU.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_source_guards`
Expected: all pass.
Run: `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo check --target aarch64-unknown-none --features board-orangepi-5b`.
Expected: `Finished`, with no unresolved `set_nameserver` or `poll_udp_response` callers. Confirm with `grep -rn "set_nameserver\|poll_udp_response(" src`, which should show only the new-signature call sites.
Run: `make test-net-routing` and `make test-ota-delivery`. Expected: both PASS.
Optional, on a host with Internet: boot `make run`, then type `time sync`. Expected: `time: synced, current: …`. The query goes to 10.0.2.3 from DHCP, and the SNTP reply from port 123 is now accepted.

- [ ] **Step 9: Commit.**

```bash
git add src/kernel/dns.rs src/kernel/ntp.rs src/kernel/dhcp.rs SECURITY.md README.md src/kernel/https_client.rs tests/kernel_unit_tests.rs
git commit -m "fix(dns): resolvers from DHCP/static config, no public fallback, NTP replies accepted

Drop the Google 8.8.8.8/8.8.4.4 defaults and the Wi-Fi/cellular/SLiRP
fallbacks, resolve the resolver's next hop instead of a hard-wired
gateway, match replies by expected source IP and port (DNS 53, SNTP
123 — SNTP replies were silently dropped on real LANs), re-inject
foreign UDP, and correct SECURITY.md/README/https_client claims that
DNS does not exist (gap review networking-14).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 11: `cloud_storage::put_object` resolves the provider host

**Files:**
- Modify: `src/kernel/cloud_storage.rs:617`
- Test: `tests/kernel_unit_tests.rs` (`net_source_guards`)

**Interfaces:**
- Consumes: `dns::resolve`.
- Produces: nothing new.

- [ ] **Step 1: Write the failing guard.**

```rust
    #[test]
    fn cloud_upload_resolves_its_host() {
        const CLOUD_RS: &str = include_str!("../src/kernel/cloud_storage.rs");
        assert!(!CLOUD_RS.contains("[8, 8, 8, 8]"), "put_object must not target Google DNS (storage-fs-ota-19)");
        assert_eq!(
            CLOUD_RS.matches("crate::kernel::dns::resolve(&host_str)").count(),
            2,
            "fetch_object and put_object both resolve the provider host"
        );
    }
```

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin cloud_upload_resolves_its_host`. Expected: FAIL.

- [ ] **Step 2: Implement.** In `put_object`, replace `    let dst_ip: [u8; 4] = [8, 8, 8, 8];` with:

```rust
    // Resolve the provider endpoint exactly as fetch_object does.  Until
    // 2026-09 uploads were addressed to 8.8.8.8 (Google DNS), so
    // `cloud upload` could never reach GCS/S3/OneDrive (gap review
    // storage-fs-ota-19).  PHI egress gating on full TLS chain validation
    // is EGRESS's follow-up; https_request still enforces NET_POLICY.
    let dst_ip = crate::kernel::dns::resolve(&host_str).ok_or(CloudError::NotConnected)?;
```

- [ ] **Step 3: Run the tests and compile.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_source_guards`. Expected: all pass.
Run: `cargo check --target aarch64-unknown-none --no-default-features`. Expected: `Finished`.

- [ ] **Step 4: Commit.**

```bash
git add src/kernel/cloud_storage.rs tests/kernel_unit_tests.rs
git commit -m "fix(cloud): resolve the provider host in put_object instead of 8.8.8.8

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 12: No silent TCP send truncation: `client_send_all` and every caller

**Files:**
- Modify: `src/kernel/net.rs` (`client_send` doc/TODO at 1836-1866; add `SendError`, `CLIENT_SEND_TIMEOUT_MS`, `client_send_all`)
- Modify: `src/kernel/grpc_client.rs` (add `send_or_fail`; sites 251, 272, 300, 356, 497, 518, 546, 626)
- Modify: `src/kernel/miot.rs` (873, 905, 927, 960), `src/kernel/weather.rs` (544), `src/kernel/ota_doorbell.rs` (503), `src/kernel/syscall.rs` (1785-1799)
- Test: `tests/kernel_unit_tests.rs` (`net_source_guards`)

**Interfaces:**
- Consumes: `net::{client_send, client_is_established, poll, client_close}`.
- Produces: `net::SendError { BadSlot, NotEstablished, Timeout }`, `net::CLIENT_SEND_TIMEOUT_MS: u64 = 10_000`, `net::client_send_all(slot: usize, data: &[u8], timeout_ms: u64) -> Result<(), SendError>`. The syscall `SYS_NET_TCP_SEND` now returns the byte count actually accepted, `EAGAIN` when the TX buffer is full, or `EBADF` when the slot is not established.

- [ ] **Step 1: Write the failing guard.**

```rust
    #[test]
    fn no_caller_discards_client_send_result() {
        let files: [(&str, &str); 5] = [
            ("grpc_client.rs", include_str!("../src/kernel/grpc_client.rs")),
            ("miot.rs", include_str!("../src/kernel/miot.rs")),
            ("weather.rs", include_str!("../src/kernel/weather.rs")),
            ("ota_doorbell.rs", include_str!("../src/kernel/ota_doorbell.rs")),
            ("syscall.rs", include_str!("../src/kernel/syscall.rs")),
        ];
        for (name, src) in files {
            for (i, line) in src.lines().enumerate() {
                let t = line.trim_start();
                assert!(
                    !(t.starts_with("net::client_send(") || t.starts_with("crate::kernel::net::client_send(")),
                    "{name}:{} discards client_send's accepted-byte count (gap review networking-25)",
                    i + 1
                );
            }
        }
        assert!(NET_RS.contains("#[must_use]\npub fn client_send("));
    }
```

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin no_caller_discards_client_send_result`. Expected: FAIL at `grpc_client.rs:251`.

- [ ] **Step 2: net.rs.** Replace the doc comment of `client_send`, from the line `/// Callers that previously ignored the return value (which was `()`) will` through the last line of the `TODO(net.rs hardening Important 9)` paragraph, with:

```rust
/// Callers that need every byte delivered use `client_send_all`, which
/// pumps the stack until the residue is queued (gap review networking-25:
/// grpc_client/miot/weather/ota_doorbell used to drop the residue).
```

Put `#[must_use]` on its own line directly above `pub fn client_send(`. Then add after `client_send`:

```rust
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SendError {
    BadSlot,
    /// The connection closed (or never established) before all bytes were queued.
    NotEstablished,
    /// The peer did not drain the TX buffer within the timeout.
    Timeout,
}

/// Default budget for `client_send_all` (wall-clock, arch counter).
pub const CLIENT_SEND_TIMEOUT_MS: u64 = 10_000;

/// Queue ALL of `data` on a client connection, driving `poll()` whenever
/// the 4 KiB TX buffer is full.  Errors instead of truncating.
pub fn client_send_all(slot: usize, data: &[u8], timeout_ms: u64) -> Result<(), SendError> {
    if slot >= MAX_TCP_CLIENT_CONNS {
        return Err(SendError::BadSlot);
    }
    let start = now_ms();
    let mut rest = data;
    while !rest.is_empty() {
        if !client_is_established(slot) {
            return Err(SendError::NotEstablished);
        }
        let n = client_send(slot, rest);
        if n > 0 {
            rest = &rest[n..];
            continue;
        }
        if now_ms().saturating_sub(start) >= timeout_ms {
            return Err(SendError::Timeout);
        }
        poll();
        core::hint::spin_loop();
    }
    Ok(())
}
```

- [ ] **Step 3: grpc_client.rs.** Add after `fn audit_grpc_denied`:

```rust
/// Queue every byte or fail the call: a partial `client_send` used to
/// truncate TLS records on the wire without error (gap review networking-25).
fn send_or_fail(
    slot: usize,
    bytes: &[u8],
    op: &'static str,
    path: &str,
) -> Result<(), GrpcClientError> {
    if net::client_send_all(slot, bytes, net::CLIENT_SEND_TIMEOUT_MS).is_ok() {
        return Ok(());
    }
    net::client_close(slot);
    audit_grpc(op, path, AuditResult::Failure);
    Err(GrpcClientError::TcpConnect)
}
```

In `unary_unary`, replace each `net::client_send(slot, &hello);` or `net::client_send(slot, &out);` (lines 251, 272, 300, 356) with `send_or_fail(slot, &hello, "grpc_unary", path)?;` or `send_or_fail(slot, &out, "grpc_unary", path)?;`. In `server_streaming`, do the same at lines 497, 518, 546 and 626, using `"grpc_server_streaming"`.

- [ ] **Step 4: miot.rs, weather.rs, ota_doorbell.rs, syscall.rs.**

- `miot.rs:873`: `net::client_send(tcp_handle, &hello);` becomes `net::client_send_all(tcp_handle, &hello, net::CLIENT_SEND_TIMEOUT_MS).map_err(|_| MiotError::SendFailed)?;`. Apply the same rewrite at 905 (`&out`, `tcp_handle`), and at 927 and 960 (`conn.slot`, `&out`).
- `weather.rs:544`: replace `net::client_send(slot, req.as_bytes());` with

```rust
    if net::client_send_all(slot, req.as_bytes(), net::CLIENT_SEND_TIMEOUT_MS).is_err() {
        net::client_close(slot);
        return None;
    }
```

- `ota_doorbell.rs:503`: replace `net::client_send(slot, request.as_bytes());` with

```rust
    if net::client_send_all(slot, request.as_bytes(), net::CLIENT_SEND_TIMEOUT_MS).is_err() {
        net::client_close(slot);
        return None;
    }
```

- `syscall.rs` `sys_net_tcp_send`: replace the last two lines (`crate::kernel::net::client_send(slot, data);` and `buf_len as u64`) with the code below, and update its doc comment to `/// Returns the bytes accepted (may be < buf_len: retry the residue), -EAGAIN when the TX buffer is full, -EBADF when the slot is not an established connection.`

```rust
    if !crate::kernel::net::client_is_established(slot) {
        return EBADF;
    }
    // Report what was actually queued — returning buf_len regardless (pre-
    // 2026-09) told EL0 callers that truncated data had been sent.
    let n = crate::kernel::net::client_send(slot, data);
    if n == 0 {
        return EAGAIN;
    }
    n as u64
```

- [ ] **Step 5: Run the tests, compile, run QEMU.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_source_guards`. Expected: all pass.
Run: `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo check --target aarch64-unknown-none`. Expected: `Finished`, with no `unused_must_use` warnings from the edited files. Check with `cargo check --target aarch64-unknown-none 2>&1 | grep -n "unused .*must be used" | grep client_send`, which should print nothing.
Run: `make test-ota-delivery`. Expected: PASS (the doorbell GET now goes through `client_send_all`).

- [ ] **Step 6: Commit.**

```bash
git add src/kernel/net.rs src/kernel/grpc_client.rs src/kernel/miot.rs src/kernel/weather.rs src/kernel/ota_doorbell.rs src/kernel/syscall.rs tests/kernel_unit_tests.rs
git commit -m "fix(net): never truncate outbound TCP silently; add client_send_all

client_send is #[must_use]; gRPC, MIoT, weather and the OTA doorbell
queue every byte or fail the call, and SYS_NET_TCP_SEND reports the
bytes actually accepted instead of buf_len (gap review networking-25).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 13: Respect the peer's TCP receive window; zero-window probing instead of abort

**Files:**
- Create: `src/kernel/tcp_window.rs`
- Modify: `src/kernel/mod.rs` (add `pub mod tcp_window;` in alphabetical position, before `pub mod tls;`)
- Modify: `src/kernel/net.rs` (`TcpConn` fields 69-107 and `empty()` 109-135; `handle_tcp` 1088-1368; `flush_tx` 1391-1418; `process_ack` 1453-1494; `handle_client_tcp` 2200-2320)
- Test: `tests/kernel_unit_tests.rs` (mount `kernel_tcp_window`; append the module `tcp_window_tests`; add to `net_source_guards`)

**Interfaces:**
- Consumes: nothing new.
- Produces: `tcp_window::{seq_lt, should_update_window, send_budget}`. `TcpConn` gains the private fields `snd_wnd`, `snd_wl1`, `snd_wl2`. NETSTK's cwnd/window-scale work (networking-05) builds on them.

- [ ] **Step 1: Write the failing tests.** Add the mount next to the others:

```rust
#[allow(dead_code)]
#[path = "../src/kernel/tcp_window.rs"]
mod kernel_tcp_window;
```

Append:

```rust
mod tcp_window_tests {
    use super::kernel_tcp_window::*;

    #[test]
    fn seq_compare_handles_wrap() {
        assert!(seq_lt(1, 2));
        assert!(!seq_lt(2, 1));
        assert!(seq_lt(0xFFFF_FFF0, 0x10));
        assert!(!seq_lt(0x10, 0xFFFF_FFF0));
        assert!(!seq_lt(5, 5));
    }

    #[test]
    fn window_update_rule_rfc9293() {
        assert!(should_update_window(100, 50, 101, 50), "newer segment");
        assert!(should_update_window(100, 50, 100, 60), "same segment, newer ack");
        assert!(should_update_window(100, 50, 100, 50), "same segment, same ack");
        assert!(!should_update_window(100, 50, 100, 40), "same segment, older ack");
        assert!(!should_update_window(100, 50, 99, 70), "stale segment");
        assert!(should_update_window(0xFFFF_FFFF, 0, 0x0000_0001, 0), "across the wrap");
    }

    #[test]
    fn send_budget_respects_peer_window() {
        assert_eq!(send_budget(3000, 1400, 4000), 1600);
        assert_eq!(send_budget(65535, 0, 4096), 4096);
        assert_eq!(send_budget(100, 200, 500), 0, "window shrank below in-flight: nothing new");
        assert_eq!(send_budget(5000, 0, 0), 0);
    }

    #[test]
    fn zero_window_sends_one_byte_probe_only_when_idle() {
        assert_eq!(send_budget(0, 0, 4096), 1);
        assert_eq!(send_budget(0, 1, 4096), 0, "probe already in flight");
        assert_eq!(send_budget(0, 0, 0), 0);
    }
}
```

In `net_source_guards` add:

```rust
    #[test]
    fn tcp_sender_honours_peer_window() {
        assert!(NET_RS.contains("tcp_window::send_budget("));
        assert_eq!(NET_RS.matches("u16::from_be_bytes([tcp[14], tcp[15]])").count(), 2, "server and client paths parse the window");
    }
```

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tcp_window_tests`. Expected: `file not found for module 'kernel_tcp_window'`.

- [ ] **Step 2: Create `src/kernel/tcp_window.rs`.**

```rust
//! Pure TCP send-window arithmetic (host-mounted by tests/kernel_unit_tests.rs).
//!
//! Gap review 2026-09-29 networking-v01: the sender ignored the peer's
//! advertised window, so a PACS/HL7 engine applying back-pressure was
//! overrun and, after TCP_MAX_RETRIES timeouts, the session was aborted as
//! "peer-unresponsive".  RFC 9293 §3.8.6 (window management), §3.10.7.4
//! (SND.WL1/WL2 update rule) and RFC 1122 §4.2.2.17 (zero-window probing:
//! a peer that keeps ACKing a zero window MUST NOT be timed out).
//! https://www.rfc-editor.org/rfc/rfc9293  https://www.rfc-editor.org/rfc/rfc1122
//! No window scaling or congestion window yet — both are NETSTK's
//! networking-05 and compose as min(send_budget, cwnd).

/// `a` precedes `b` in 32-bit sequence space.
pub fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// RFC 9293 §3.10.7.4: take SEG.WND iff SND.WL1 < SEG.SEQ, or
/// SND.WL1 == SEG.SEQ and SND.WL2 =< SEG.ACK — so a reordered old segment
/// cannot shrink the window.
pub fn should_update_window(wl1: u32, wl2: u32, seg_seq: u32, seg_ack: u32) -> bool {
    seq_lt(wl1, seg_seq) || (wl1 == seg_seq && !seq_lt(seg_ack, wl2))
}

/// New bytes `flush_tx` may put on the wire now.  With a zero window and
/// nothing in flight it allows exactly one byte: the zero-window probe,
/// which the retransmission timer then repeats with backoff.
pub fn send_budget(peer_wnd: u32, in_flight: usize, unsent: usize) -> usize {
    if unsent == 0 {
        return 0;
    }
    if peer_wnd == 0 {
        return if in_flight == 0 { 1 } else { 0 };
    }
    (peer_wnd as usize).saturating_sub(in_flight).min(unsent)
}
```

- [ ] **Step 3: net.rs wiring.**

Add `use crate::kernel::tcp_window;` next to the `net_route` import.

In `pub struct TcpConn`, after `dup_acks: u8,`, add:

```rust
    // Peer's advertised receive window (bytes; no window scaling is
    // negotiated) and the segment that last updated it (RFC 9293 SND.WL1 /
    // SND.WL2).  Bounds flush_tx (gap review networking-v01).
    snd_wnd: u32,
    snd_wl1: u32,
    snd_wl2: u32,
```

In `TcpConn::empty()`, after `dup_acks: 0,`, add:

```rust
            // Until the handshake reports the real window, behave as before
            // (bounded by the 4 KiB TX buffer).
            snd_wnd: TCP_TX_CAP as u32,
            snd_wl1: 0,
            snd_wl2: 0,
```

Add after `fn arm_rto`:

```rust
/// Record the window carried by a handshake segment unconditionally
/// (RFC 9293: on SYN-ACK / the ACK completing SYN-RECEIVED, SND.WND <-
/// SEG.WND, SND.WL1 <- SEG.SEQ, SND.WL2 <- SEG.ACK).
fn init_peer_window(conn: &mut TcpConn, seg_seq: u32, seg_ack: u32, wnd: u16) {
    conn.snd_wnd = u32::from(wnd);
    conn.snd_wl1 = seg_seq;
    conn.snd_wl2 = seg_ack;
}

/// Window update on an established connection.  A zero window is
/// back-pressure from a live peer, so it also resets the retransmission
/// retry count (RFC 1122 §4.2.2.17: never abort while the peer answers
/// window probes).
fn note_peer_window(conn: &mut TcpConn, seg_seq: u32, seg_ack: u32, wnd: u16) {
    if tcp_window::should_update_window(conn.snd_wl1, conn.snd_wl2, seg_seq, seg_ack) {
        conn.snd_wnd = u32::from(wnd);
        conn.snd_wl1 = seg_seq;
        conn.snd_wl2 = seg_ack;
    }
    if conn.snd_wnd == 0 {
        conn.rto_retries = 0;
    }
}
```

In `handle_tcp`, after `let flags = tcp[13];` (line 1105), add `let wnd = u16::from_be_bytes([tcp[14], tcp[15]]);`. In the SYN branch, after `c.dup_acks = 0;`, add `init_peer_window(c, seq, 0, wnd);`. In `TcpState::SynRcvd => { if flags & F_ACK != 0 {`, add `init_peer_window(&mut server.conns[idx], seq, ack, wnd);` as the first statement. In `TcpState::Established | TcpState::CloseWait`, change

```rust
            if flags & F_ACK != 0 && process_ack(c, ack) {
                flush_tx(net, c);
            }
```

to

```rust
            if flags & F_ACK != 0 {
                note_peer_window(c, seq, ack, wnd);
                if process_ack(c, ack) {
                    flush_tx(net, c);
                }
            }
```

In `TcpState::FinSent`, after `let c = &mut server.conns[idx];`, add `note_peer_window(c, seq, ack, wnd);`.

In `handle_client_tcp`, after `let flags = tcp[13];`, add `let wnd = u16::from_be_bytes([tcp[14], tcp[15]]);`. In `TcpState::SynSent`, add `init_peer_window(conn, seq, ack, wnd);` inside the `if flags & F_SYN != 0 && flags & F_ACK != 0 {` block, before `conn.state = TcpState::Established;`. In `TcpState::Established`, change `if flags & F_ACK != 0 && process_ack(conn, ack) { flush_tx(net, conn); }` to the same `note_peer_window` form as the server. In `TcpState::FinSent`, add `note_peer_window(conn, seq, ack, wnd);` inside `if flags & F_ACK != 0 {` before `process_ack`.

In `process_ack`, at the top of the `if newly == 0 {` block, add:

```rust
        // RFC 5681 §2 (duplicate-ACK definition, condition e): an ACK that
        // advertises a zero window is back-pressure, not a loss signal —
        // counting it would fast-retransmit into a full receiver.
        if conn.snd_wnd == 0 {
            return false;
        }
```

Replace `flush_tx` with:

```rust
fn flush_tx(net: &mut NetState, conn: &mut TcpConn) {
    if conn.state != TcpState::Established {
        return;
    }
    // Never exceed the peer's advertised window (networking-v01).  With a
    // zero window and nothing in flight the budget is the 1-byte probe.
    let mut budget =
        tcp_window::send_budget(conn.snd_wnd, conn.tx_sent, conn.tx_len - conn.tx_sent);
    while budget > 0 && conn.tx_sent < conn.tx_len {
        let remaining = conn.tx_len - conn.tx_sent;
        let chunk = remaining.min(1400).min(budget);
        // Copy into local buffer to avoid aliasing issues
        let mut tmp = [0u8; 1400];
        tmp[..chunk].copy_from_slice(&conn.tx_buf[conn.tx_sent..conn.tx_sent + chunk]);
        let (snd, rcv) = (conn.snd_next, conn.rcv_next);
        if !send_tcp_segment(net, conn, snd, rcv, F_PSH | F_ACK, &tmp[..chunk]) {
            break; // TX ring full — retry remaining data on next poll
        }
        conn.snd_next = conn.snd_next.wrapping_add(chunk as u32);
        conn.tx_sent += chunk;
        budget -= chunk;
    }
    // The buffer is NOT discarded here: bytes stay until the peer ACKs them
    // (process_ack), so a lost segment — or an unanswered zero-window probe
    // — is retransmitted by the RTO timer, which backs off to 8 s.
    if conn.tx_sent > 0 {
        arm_rto(conn);
    }
}
```

- [ ] **Step 4: Run the tests and compile.**

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin tcp_window_tests`
Expected: `test result: ok. 4 passed`.
Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_source_guards`
Expected: all pass, including `tcp_sender_honours_peer_window`.
Run: `cargo check --target aarch64-unknown-none --no-default-features`, then `cargo check --target aarch64-unknown-none --features board-orangepi-5b`.
Expected: `Finished` for both.

- [ ] **Step 5: QEMU regression over both directions.** Run `make test-sshd`, then `make test-ota-delivery`, then `make test-net-routing`. Expected: `test-sshd: PASS`, `test-ota-delivery: PASS` and `test-net-routing: PASS`. SSH exercises the server-side send path, and the OTA fetch exercises the client-side receive and ACK path.

- [ ] **Step 6: Commit.**

```bash
git add src/kernel/tcp_window.rs src/kernel/mod.rs src/kernel/net.rs tests/kernel_unit_tests.rs
git commit -m "fix(tcp): honour the peer's receive window and probe a zero window

Parse the advertised window with the RFC 9293 WL1/WL2 rule, bound
flush_tx by it, send a 1-byte zero-window probe on the RTO backoff,
and stop counting zero-window ACKs as duplicate ACKs or towards the
abort threshold, so back-pressure from a PACS/HL7 peer no longer tears
the session down (gap review networking-v01).

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

### Task 14: Operator documentation for routing, static config and DHCP expiry

**Files:**
- Modify: `HANDBOOK.md` (§7.0 wired-Ethernet bullet at line 937; new §7.6 before `## 8. LLM integration` at line 1018; the "Networking commands" table at line 366)
- Modify: `README.md:91` (wired-Ethernet feature bullet)
- Test: `tests/kernel_unit_tests.rs` (`net_source_guards`)

**Interfaces:** none (documentation).

- [ ] **Step 1: Write the failing guard.**

```rust
    #[test]
    fn handbook_documents_ipv4_behaviour() {
        const HANDBOOK: &str = include_str!("../HANDBOOK.md");
        assert!(HANDBOOK.contains("### 7.6 IPv4 addressing, routing and ARP"));
        assert!(HANDBOOK.contains("relinquish the address"), "DHCP expiry behaviour must be documented (reliability-resilience-v05)");
        assert!(!HANDBOOK.contains("`ping <ip>` works as on QEMU"));
    }
```

Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin handbook_documents_ipv4_behaviour`. Expected: FAIL.

- [ ] **Step 2: HANDBOOK §7.0.** In the wired-Ethernet bullet, replace `` `ping <ip>` works as on QEMU. `` with `` `ping <ip>` reaches on-link hosts directly and off-link hosts through the DHCP/static default gateway (§7.6). ``

- [ ] **Step 3: HANDBOOK §7.6.** Insert immediately before `## 8. LLM integration`:

```markdown
### 7.6 IPv4 addressing, routing and ARP

**Where the address comes from**, in this order at every boot:

1. `/etc/net.conf` in static mode (written by `net config static …`),
   if present and valid.  The address is ARP-probed first (RFC 5227);
   if another host answers, the device falls back to DHCP.
2. DHCP.  Options 1 (netmask), 3 (router), 6 (DNS), 42 (NTP) and
   51/58/59 (lease, T1, T2) are installed.  The offered address is
   ARP-probed and DECLINEd if another host already uses it.
3. QEMU builds only: SLiRP's fixed 10.0.2.15/24 (gw 10.0.2.2, dns
   10.0.2.3), shown as `src=qemu-fallback`.  Orange Pi / RK3588 images
   never use it.  They stay unaddressed and keep discovering, starting
   after 30 s and backing off to every 5 min.

**Routing.**  Destinations inside the interface subnet are ARPed
directly.  Everything else goes to the default gateway.  With no
gateway, off-link traffic fails immediately (`ping: no route to host`).
There is one interface and one default route.

**ARP.**  The cache holds 16 entries.  It learns only addresses the
device asked about.  A cached MAC is never replaced by an unsolicited
reply or a gratuitous ARP; such attempts are logged as
`arp mac-update-rejected`.  The default gateway is pinned and is
re-resolved at every DHCP renewal and link-up, so a replaced router is
picked up without a reboot.  Other entries expire after 5 minutes.
When another host claims the device's address, `net status` shows a
WARNING and the device defends the address (RFC 5227 §2.4).

**DHCP lease lifetime.**  The device renews at T1 (unicast to the
server) and rebinds at T2.  At expiry it will **relinquish the address**
(RFC 2131 §4.4.5): the device then has no IPv4 address, and SSH plus
the medical listeners are unreachable until a DHCP server answers.  This
is deliberate.  Continuing on an expired address risks a duplicate IP
that breaks MLLP/DICOM for both hosts.  Use a static address on networks
without a reliable DHCP server.  A DHCPNAK relinquishes the address
immediately.

**Link.**  The GMAC1 link is sampled once per second, and two
consecutive samples make a transition.  Link down flushes ARP.  Link up
re-programs the MAC speed/duplex if it changed (e.g. a switch to a
100 Mb/s port) and re-verifies the lease (DHCP INIT-REBOOT).

**DNS.**  Only the resolvers from DHCP option 6 or the static config are
used.  There is no public fallback.  With no resolver, lookups fail with
`dns: drop no-resolver-configured`.

**RFC 5227 timing deviation.**  The device sends two probes 250 ms apart
plus a 500 ms listen.  RFC 5227 specifies three probes over 1-2 s plus a
2 s wait.  The shorter timing keeps boot and `net config` stalls short on
managed LANs.

| Command | Effect |
|---|---|
| `net status` | adds `net ipv4: addr=…/p gw=… dns=… src=dhcp\|static\|qemu-fallback`, `net eth-link: up\|down`, `net dhcp: bound … phase=…` |
| `net arp` / `net arp flush` | list / flush the neighbour cache (the pinned gateway re-resolves) |
| `net config` | show the persisted mode |
| `net config static A.B.C.D/P [gw A.B.C.D] [dns A.B.C.D [A.B.C.D]]` | probe, release any DHCP lease, apply, persist to `/etc/net.conf` (audited) |
| `net config dhcp` | persist DHCP mode and rediscover now |
| `net dhcp` / `net dhcp renew` | lease status / renew now (diagnostic) |
```

- [ ] **Step 4: HANDBOOK "Networking commands" table (line 366).** Add these rows after the header separator:

```markdown
| `net status` / `net arp` | IPv4 config in force, link, DHCP lease, ARP neighbours (§7.6) |
| `net config static <a.b.c.d>/<p> gw <a.b.c.d> dns <a.b.c.d>` / `net config dhcp` | Persisted static address or DHCP (§7.6) |
| `ping <a.b.c.d>` | ICMP echo via the on-link host or the default gateway |
```

- [ ] **Step 5: README.md:91.** Replace `DHCP at boot, \`net status\`, \`gmac\` diagnostics, \`ping\`, SSH/gRPC over the onboard RJ45.` with `DHCP at boot (netmask, router and DNS installed; lease renew/rebind/relinquish), persisted static IPv4 (\`net config static\`), \`net status\`, \`net arp\`, \`gmac\` diagnostics, \`ping\`, SSH/gRPC over the onboard RJ45.`

- [ ] **Step 6: Run the tests.** Run: `cargo test --test kernel_unit_tests --target aarch64-apple-darwin net_source_guards`. Expected: all pass.

- [ ] **Step 7: Commit.** HANDBOOK.md and README.md carry other people's staged hunks (Task 0). Commit from the Task 0 worktree, or only after the owner has committed their work.

```bash
git add HANDBOOK.md README.md tests/kernel_unit_tests.rs
git commit -m "docs(net): document IPv4 addressing, routing, ARP and DHCP expiry behaviour

HANDBOOK 7.6 covers static/DHCP/QEMU-fallback order, on-link vs
gateway routing, the solicited-only ARP cache, lease relinquish at
expiry (RFC 2131 4.4.5, reliability-resilience-v05), link monitor,
DNS resolver policy and the RFC 5227 timing deviation.

Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
```

---

## Board verification batch

**One flash covers every check.** Build the owner's usual image after Tasks 1-14 land: `make image-orangepi-5b-llm`, or `make image-orangepi-5b` when no model pack is staged. Flash with `make flash-orangepi-5b-llm FLASH_DISK=/dev/diskN` (confirm N with `diskutil list`). Console: `picocom -b 1500000 --flow n /dev/cu.usbserial-0001`. Run `lsof /dev/cu.usbserial-0001` first so a stale picocom does not hold the port. Save the full transcript to `.state/board-logs/net-routing-2026-XX-XX.log`; SOAK owns evidence archiving.

**Prerequisites.**
- The board's RJ45 is on a LAN with a DHCP server, router `R` and Internet access.
- The Mac is on the same LAN with IP `M`.
- You know one free address `F` in the subnet, and the subnet prefix `P`.
- On the Mac, run: `mkdir -p /tmp/netprobe && head -c 32768 /dev/urandom > /tmp/netprobe/a.bin && head -c 1048576 /dev/urandom > /tmp/netprobe/i.bin && python3 -m http.server 8000 --directory /tmp/netprobe`. These are random bytes, so `ota fetch` rejects them at parse and **nothing is staged**.

| # | Console action | Expected output | A failure means |
|---|---|---|---|
| B1 | (boot transcript) | `nexusai: arp probe <ip>: no conflict`, then `nexusai: dhcp lease acquired`, then `nexusai: dhcp ip=<ip> mask=<mask> gw=<R> dns=<D>` | No lease: GMAC RX or DHCP exchange problem (pre-existing path). `lease rejected`: the server's addressing failed `validate`; capture the detail line. |
| B2 | `net status` | `net ipv4: addr=<ip>/<P> gw=<R> dns=<D> src=dhcp`, `net eth-link: up`, `net dhcp: bound server=<S> lease=<N>s … phase=bound` | Wrong mask or gw: option 1/3 parsing on real servers. `eth-link: down`: the PHY poll disagrees with the probe (check `gmac`). |
| B3 | `net arp` | `net arp: <R> <router MAC> reachable pinned age=…s` | `incomplete`/`failed`: our ARP request is not answered. Check that the TX frame layout is correct (sender IP = ours). |
| B4 | `ping <R>` | `ping: reply seq=1..3` with rtt_ms | The on-link path is broken. |
| B5 | `ping 1.1.1.1` | three replies. If the LAN filters ICMP you get `timeout` lines, but never `no route` or `next hop did not answer ARP` | `no route`: gateway not installed. `next hop did not answer`: gateway ARP. |
| B6 | `time sync` | `time: synced, current: …` | `DNS resolution failed`: check the `net status` dns and the `dns: drop …` line. A timeout after DNS works means the SNTP port-123 fix did not land. |
| B7 | `net-reach api.openai.com 443` | `resolved -> …`, then `REACHABLE: TCP handshake to api.openai.com` | DNS or off-link TCP via the gateway. |
| B8 | `ota fetch <M> 8000 /a.bin /i.bin`, then `ota status` | `ota fetch: artifact 32768 bytes`, `ota fetch: image 1048576 bytes`, then `ota doorbell: artifact parse rejected …` and `ota fetch: failed (…)`. The last two are **expected**. `ota status` is unchanged from before B8. | `artifact download failed`: on-link TCP (direct ARP to `M`, SYN deferral) or the window logic under a 1 MiB transfer. |
| B9 | `net dhcp renew`, then `net arp` | `net dhcp: renewed`; the router entry is still `reachable pinned` | `no reply`: the unicast renew was not answered (compare with a router log); rebind at T2 still covers it. |
| B10 | `net config static <M>/<P> gw <R> dns <R>` | `nexusai: arp probe <M>: in use by another host (RFC 5227)` and `net config: failed (address in use on the LAN)`; `net status` still shows `src=dhcp` | DAD not detecting a live host. |
| B11 | `net config static <F>/<P> gw <R> dns <R>`, `ping <R>`, then **power-cycle** (not `reboot`, which faults on the 5B per the FAULT workstream), then `net status`, `time sync`, and finally `net config dhcp` | `net config: static addr=<F>/<P> … saved and applied`, replies. After power-on: `nexusai: static ipv4 addr=<F>/<P> gw=<R> dns=<R>` and `src=static`, time synced. After `net config dhcp`: `nexusai: dhcp lease acquired` | Not persisted: EFS2 write to `/etc/net.conf` (check `cat /etc/net.conf`). |
| B12 | Pull the RJ45 for ≥ 5 s, re-plug, then `ping <R>`. Then wiggle the plug for less than 1 s. | `nexusai: eth link down`, then `nexusai: eth link up`, then `nexusai: dhcp lease reverified after link up`, replies. The short wiggle prints nothing. | No events: `poll_link` not reached or PHY read failing. Events on the short wiggle: debounce broken. **Optional:** on a 100 Mb/s switch port, `gmac` shows 100 and ping works (the `apply_link_speed` re-programming is board-verify). |
| B13 | `net arp flush`, then `ping <R>` | `net arp: flushed …`, replies | Pinned re-resolution is broken. |
| B14 | From the Mac: `ssh -i <key> root@<ip>` (if SSH was started with `sshd start`) | Login banner | Regression in the inbound path, which uses the SYN's source MAC. |

## Handoffs and out of scope

- **TIME:** Consume C-NET. `ntp.rs` already sends through `dns::send_udp_packet`, which now uses the next hop. NET changed exactly one line of `ntp.rs` (the `poll_udp_response(…, SNTP_PORT, …)` call site, Task 10). Rebase on it, because without it SNTP replies are dropped on real LANs. Prefer `dhcp::ntp_servers()` (DHCP option 42) over the public pool on egress-restricted clinical LANs. When `wallclock::monotonic_ms()` exists, it can replace `net::now_ms()`.
- **SVC:** `netcfg::poll()` has replaced `dhcp::poll()` in `task_service_io` (`src/main.rs:554`) and must become one of `service_pump`'s calls. Blocking waits introduced or kept by NET are all bounded: DHCP renew 200 k loops, selecting 1 M loops, ARP 0.5-1.5 s, DAD about 1 s, `client_send_all` 10 s. Converting them into non-blocking state machines is networking-17.
- **NETSTK:** Congestion window, MSS and window-scale options (networking-05) must compose with `snd_wnd` as `min(tcp_window::send_budget, cwnd)`, and window scaling must shift `snd_wnd`. SYN retransmission (a lost SYN currently waits for the 10 s `tcp_connect_blocking` timeout) also belongs there. Other items: the multi-interface `NetInterface` abstraction and whether Wi-Fi or cellular ever carry IP (the remainder of networking-04), `wifi_rk3588.rs:109`'s fabricated 8.8.8.8 DNS and IP (networking-20), and multicast/mDNS (networking-26).
- **EGRESS:** DoT/DNSSEC/TCP fallback and negative caching (the remainder of networking-14). Note that `NET_POLICY.is_ip_allowed` still rejects RFC 1918 peers by default: an on-link HL7 engine or PACS needs an explicit CIDR allow even though routing now works. Also covers TLS-chain gating before cloud PHI upload and credential persistence (the remainder of storage-fs-ota-19), and the boot-time LLM host allow-list (networking-10).
- **BOARD:** `net_m2_pcie_gbe.rs` is a scaffold with a stub BAR (networking-04). Finish or delete it, and label it honestly in README.
- **COMPLY:** Add a `docs/compliance/risks.yaml` hazard: "device loses its IPv4 address when the DHCP server is unreachable past lease expiry (deliberate, RFC 2131 §4.4.5); mitigation: static config, HANDBOOK §7.6". Also log the RFC 5227 timing deviation.
- **CONSOLE / AGENT:** `net config static|dhcp`, `net arp flush` and `net dhcp renew` are Full-tier (privileged) commands. Include them in the privileged-command audit, and in agent HITL gating for autonomous use.
- **CI:** Add `make test-net-routing` to the QEMU CI job next to `test-ota-delivery`.
- **TRUTH:** NET edited `SECURITY.md:90` (the DNS row), `README.md:91,911` and `HANDBOOK.md` §7.0/§7.6. The AGENTS.md claim that ping works on the 5B becomes true once B4/B5 pass; no UCF control status changes.
- **Out of scope (deliberately):** IPv6 (networking-08), subnet-directed broadcast reception (the stack still accepts only the limited broadcast), a routing table beyond one default route, DHCP relay/option 82, and 802.1X/VLAN (networking-v04).

## Open decisions for the owner

1. **DHCP expiry behaviour.** Option A: relinquish per RFC 2131 (implemented in Task 5). Option B: keep the stale address. **Recommendation: A.** A duplicate IP on a clinical LAN silently breaks both hosts, while a relinquished address fails loudly. Networks without dependable DHCP should use the new static config.
2. **Should `/etc/net.conf` be signed (C-SIGNEDCONF)?** **Recommendation: no, for now.** It is written only from the authenticated console, every write is audited, and EFS2 metadata is HMAC-tagged. Requiring the provisioning key for every site readdressing would push field teams to bypass it. Revisit if CONSOLE's threat model adds remote config pushes.
3. **Keep the QEMU-only SLiRP fallback?** **Recommendation: keep it** (compiled out of RK3588 images, labelled `src=qemu-fallback`). It keeps HVF and QEMU developer runs usable when SLiRP's DHCP races the boot.
4. **Public DNS fallback.** **Recommendation: none** (implemented). If a site wants a public resolver, configure it explicitly through static DNS. DoT goes to EGRESS.
5. **RFC 5227 timing** (about 1 s instead of about 7 s). **Recommendation: keep the shortened timing** and record the deviation (HANDBOOK §7.6, COMPLY). Boot time is operator-visible, and managed LANs answer ARP in microseconds.
6. **Commit logistics for the six shared dirty files** (Task 0). **Recommendation:** the owner commits the in-flight staged work first. The fallback is the external worktree with a shared `CARGO_TARGET_DIR`, because the disk is 96% full.
