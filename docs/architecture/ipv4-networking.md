# IPv4 addressing, routing and ARP

Operator reference moved out of HANDBOOK §7.6 (the on-device handbook index has a fixed chunk budget; see `handbook_tests::corpus_fits_index_with_headroom`). Gap review 2026-09-29, NET workstream.

**Where the address comes from**, in this order at every boot:

1. `/etc/net.conf` (written by `net config static …` or `net config
   dhcp`), if present and valid.  A static address is ARP-probed first
   (RFC 5227); if another host answers, the device falls back to DHCP.
   A saved DHCP choice skips step 2.
2. The static address baked into the image, when no `/etc/net.conf`
   exists (2026-11-21).  Set it at build time:
   `make flash NET_STATIC="192.168.50.2/24"` (optionally `gw A.B.C.D
   dns A.B.C.D`; build env `NEXUSAI_NET_STATIC`, same grammar as `net
   config static`).  Shown as `src=build-default`.  This is what makes
   a board come up addressed with no typing: board images use a per-boot
   filesystem key by default, so `/etc/net.conf` does **not** survive a
   reboot there.  It is ARP-probed like step 1.
3. DHCP.  Options 1 (netmask), 3 (router), 6 (DNS), 42 (NTP) and
   51/58/59 (lease, T1, T2) are installed.  The offered address is
   ARP-probed and DECLINEd if another host already uses it.
4. No lease on an Orange Pi / RK3588 image: a self-assigned link-local
   address `169.254.x.y/16` (RFC 3927), derived from the MAC so it is
   normally the same at every boot, ARP-probed (up to 4 candidates),
   shown as `src=link-local` and printed at boot.  No gateway and no
   DNS.  DHCP keeps discovering in the background (starting after 30 s,
   backing off to every 5 min) and replaces it on the first lease.  A
   laptop cabled straight to the board reaches it when its own adapter
   is on DHCP / link-local too.
5. No lease on a QEMU build: SLiRP's fixed 10.0.2.15/24 (gw 10.0.2.2,
   dns 10.0.2.3), shown as `src=qemu-fallback`.

`net config static …` and `net config dhcp` override any of these at
runtime.  `make test-net-autoaddr` boots a QEMU kernel with a baked
address on a blank disk.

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

**Speed.**  Autonegotiation picks the best mode both ends offer.  On
top of that the driver checks once per second whether the link runs
below what the peer advertises (2026-11-21: the YT8531 lowers its own
advertisement after a few failed attempts and would otherwise stay at
10 Mb/s until a power cycle).  It then renegotiates with the full
advertisement after 30 s, again 120 s later and once more 600 s later,
and after that leaves the working slow link alone; reaching the best
speed, or a link down for 30 s (a real unplug), gives fresh tries.
`gmac speed 10h|10f|100h|100f|1000f` restricts the link to one mode and
switches the automatic selection off; `gmac speed auto` switches it back
on.  `gmac diag` shows `speed-select=auto|manual best_common=… retries_used=…`.

**DNS.**  Only the resolvers from DHCP option 6 or the static config are
used.  There is no public fallback.  With no resolver, lookups fail with
`dns: drop no-resolver-configured`.

**RFC 5227 timing deviation.**  The device sends two probes 250 ms apart
plus a 500 ms listen.  RFC 5227 specifies three probes over 1-2 s plus a
2 s wait.  The shorter timing keeps boot and `net config` stalls short on
managed LANs.

| Command | Effect |
|---|---|
| `net status` | adds `net ipv4: addr=…/p gw=… dns=… src=dhcp\|static\|build-default\|link-local\|qemu-fallback`, `net eth-link: up\|down`, `net dhcp: bound … phase=…` |
| `net arp` / `net arp flush` | list / flush the neighbour cache (the pinned gateway re-resolves) |
| `net config` | show the persisted mode |
| `net config static A.B.C.D/P [gw A.B.C.D] [dns A.B.C.D [A.B.C.D]]` | probe, release any DHCP lease, apply, persist to `/etc/net.conf` (audited) |
| `net config dhcp` | persist DHCP mode and rediscover now |
| `net dhcp` / `net dhcp renew` | lease status / renew now (diagnostic) |
| `net http3` / `net http3 off\|auto\|on` | HTTP/3 for outbound HTTPS: show mode and counters / set and persist to `/etc/http3.conf` (audited); see [http3-client.md](http3-client.md) |
| `net http3 probe <host[:port]> [path]` | one GET over HTTP/3 only, no TCP fallback (diagnostic) |

## Wired Ethernet bring-up toolkit (Orange Pi 5B, 2026-11-20)

The 5B's GMAC1 had never passed a frame on silicon. Two revisions of the
board exist: an RTL8211F PHY or a Motorcomm YT8531 (`phy_id=0x4f51e91b`),
and the driver now detects either. Everything below is runtime-only (a reboot
restores the probe defaults), so one image can be debugged without reflashing.

| Command | What it shows / does |
|---|---|
| `gmac diag` | ring counters; `phy=… link=… phy_speed=… mac_speed=…`; raw PHY regs (bmcr/bmsr/anar/anlpar/gbcr/gbsr/ssr); MAC/GRF words (rxq_ctrl0, MAC debug, CON0, CLK_CON1, SYS CON7/CON9); MMC counters (tx/rx frames, CRC, runt) and MTL queue debug; clock report (live CPLL/GPLL, CLK_GMAC_125M, parent) |
| `gmac selftest mac [10\|100\|1000]` | 8 frames through MAC internal loopback: proves DMA, descriptors, cache handling, RX queue, MAC clocks |
| `gmac selftest phy [10\|100\|1000]` | 8 frames through PHY loopback: also crosses the RGMII pins, TXC and delays |
| `gmac sweep` | delay scan at 1000 Mb/s in PHY loopback (16 PHY RX codes × 32 MAC TX values), prints a pass map, applies the centre of the widest window |
| `gmac delay <tx> [phy-rx]` | set the MAC TX delayline (0..0xff) and the YT8531 RX delay code (0..15) |
| `gmac speed auto\|10h\|10f\|100h\|100f\|1000f` | restrict the autonegotiation advertisement and restart it |
| `gmac mdio <reg> [val]`, `gmac ext <reg> [val]`, `gmac reg <off> [val]` | raw PHY / YT8531 extended / MAC register access (MAC window 0..0x1200) |

Read the self-tests in order: `mac` fails → fault inside the SoC (clocks,
DMA, queues); `mac` passes and `phy` fails → RGMII pins, TX clock or delays;
both pass but the cable does not → PHY line side or link partner.

Fixed alongside (all checked against Linux stmmac / dwmac-rk / motorcomm):
RX queue 0 was never enabled (`MAC_RXQ_CTRL0`, every received frame
dropped); the PHP_GRF `CLK_CON1` bit-6 clock gate was never cleared; the
RGMII delaylines were written to PHP_GRF instead of SYS_GRF; the AXI limits
went to a dwmac1000-only register; the GMAC reference clocks assumed a
1500 MHz CPLL (now planned from the live PLL rates, CPLL brought up only when
it is not running).
