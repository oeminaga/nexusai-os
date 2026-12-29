# Wi-Fi on the Orange Pi 5 Plus

The 5 Plus has an RTL8852BE card. This guide covers joining a home or
office network with a password (WPA2, WPA3, or open). For a network that
asks for a user name or a certificate, see
[wifi-enterprise.md](wifi-enterprise.md).

State on 2026-12-20: one board joined a WPA2/WPA3 network with WPA3 on
5 GHz (channel 44, 80 MHz), got an address by DHCP and pinged its gateway
in 13 to 28 ms. That run had the signal trackers switched off by hand
(`wifi opt track off`); with them on, data stopped within seconds. They
are off by default now, and which one causes it is not known yet. The
Python module and the join at boot have not been checked on a board.

2026-12-21: later runs joined and got an address but the gateway did not
answer ARP. `wifi hw` showed 12 of 31 data frames unacknowledged at
HE-MCS 9 on two streams, and `wifi txtest` heard every one-stream rate
and no two-stream MCS 15 frame. The station now transmits on one spatial
stream by default (`wifi opt 1ss off` goes back to two); whether that
fixes the data path has not been checked on the board yet.

Same day: the driver now asks the firmware for its PHY capability report
at start-up, as Linux does, and follows it: how many streams the module
may transmit, which antenna path sends, and (for a module with one
transmitter and two antennas) switching to the stronger path every 2 s.
`wifi hw` prints the report on its first line. Until this date the port
never asked and always assumed two transmitters. Board-unverified.

Board run after that (2026-12-21): the report says two transmitters and
two antennas. On one stream the board pinged its gateway in 1 to 4 ms and
1.1.1.1 in 13 to 24 ms; on two streams (`wifi opt 1ss off`) the gateway
answered in 18 to 22 ms with no lost data frames. One stream stays the
default. In both runs the first ping after the join failed at once and
the next one answered; a ping or DNS lookup now probes again when an
earlier lookup of the same neighbour gave up.

2026-12-27: a board joined on 5 GHz (channel 44, 80 MHz) and got no
address by DHCP. `wifi trace` and `wifi hw` showed why: the access point
acknowledged every login frame, which the driver sends at a fixed rate, and
the card never sent a data frame, for which its firmware picks the rate. The
access point ended the link after 440 s without traffic. **The cause is not
known.** The driver now works round it: when a data frame gets no report for
500 ms it empties the queue and sends data at a fixed rate, 24 Mb/s with a
good signal and 6 Mb/s with a weak one, until the link ends. That is slow,
and has not been checked on a board. `wifi hw` prints `data stalls=` and,
after a stall, the registers the driver read at that moment; send both lines
with a report.

Same day: on 2.4 GHz (channel 6, 20 MHz) the same board sent data without
trouble, and on 21 December it had worked on channel 44 at 80 MHz. So the
fault comes and goes with the wide 5 GHz channel. The station now joins
5 GHz at 20 MHz, which is slower than 80 MHz. `wifi opt 5g-80mhz on` before a
join goes back.

Board run after that (reported 2026-12-28): the same board joined channel 44
at 20 MHz with WPA3 and got its address by DHCP. The gateway answered 3 of 3
pings in 17 to 23 ms. All 12 data frames were reported as sent, at the rate
the firmware picked, with `data stalls=0`. This was one join with little
traffic, and the fault came and went before, so it does not prove the fault
is gone. The fixed-rate way round was not needed and is still unchecked.

## Join from the console

```
wifi scan
wifi connect <network name> <password>
wifi status
```

- `wifi scan` lists the networks the board hears, with channel, signal and
  security.
- `wifi connect` starts the join, then waits and tells you how it went:
  one line per step, then the address, or one sentence saying why it did
  not work and what to try. Leave the password out for an open network.
  Add `--wpa3` before the name to refuse WPA2.
- Any key ends the wait. The join itself goes on. `--no-wait` before the
  name skips the wait.
- `wifi status` shows the details. `state=connected` means the link is up.
- `wifi disconnect` leaves the network until the next restart.
- `wifi forget` removes the saved network. The present connection stays.

A join that works looks like this:

```
wifi connect: any key stops waiting (the join goes on)
wifi connect: looking for the network ...
wifi connect: found it, checking the password ...
wifi connect: joining ...
wifi connect: exchanging keys ...
wifi connect: joined on channel 44 (5 GHz), signal excellent (-52 dBm), wpa3-sae; getting an address ...
wifi connect: online - <address, gateway and name servers>
```

A wrong password ends with `not connected - the access point did not
accept the password.` The board keeps trying until `wifi disconnect`.

The line with the password is kept out of the command history.

### After a restart

Once a typed `wifi connect` (or `wifi configure`) has joined, the board
saves the network and joins it again by itself at every boot. It keeps
trying, so the access point may come up later than the board. Added on
2026-12-28 and not yet checked on a board.

- One network is saved: the last one that was typed and joined. A mistyped
  password never replaces a network that works.
- `wifi status` ends with `wifi saved=<name>` or `wifi saved=none`.
- The name, the password and `--wpa3` are kept in `/etc/agentic/wifi.conf`.
  Only the kernel reads that file. It is encrypted with the file system's
  key. By default that key is part of the image on the same card, so someone
  who has the card can still get at the password.
- `format fs CONFIRM` and `fs key reset CONFIRM` remove it too.
- An image whose file system key changes at every boot cannot keep a
  network. `wifi connect` says so. The images that `make flash` writes for
  this board keep theirs.
- Not saved: `wifi enterprise`, and a network joined by a Python script.

When the same network is on both bands, the board takes the 5 GHz access
point if its signal is -70 dBm or better.

## Join from a Python script

```python
import wlan

wifi = wlan.WLAN()
for ssid, bssid, channel, rssi, security in wifi.scan():
    print(ssid, channel, rssi)

try:
    wifi.connect('<network name>', '<password>')   # waits up to 30 s
    print(wifi.ipconfig())
except wlan.JoinError as e:
    print('not connected:', e)                     # the console's sentence
```

`wifi.info()` gives the state as a dictionary (phase, online, and while
joined the name, channel, signal and security). A script that acts for the
agent may scan and read, but not join or leave a network. Reference:
[docs/python_api/wlan.md](../python_api/wlan.md).

## Put the network into the image

A new card can join at its first boot, with nobody at the console. A network
saved on the board is used in place of this one.

1. Write the password as the first line of a file, for example
   `~/wifi-password.txt`. Keep the file readable by you only
   (`chmod 600 ~/wifi-password.txt`).
2. Flash with the network name and that file:

   ```
   make flash BOARD=orangepi-5-plus WIFI_SSID=<network name> WIFI_PASSWORD_FILE=~/wifi-password.txt
   ```

3. Boot the board. It starts the join by itself. Check with `wifi status`
   and `net status`.

Details:

- `WIFI_PASSWORD=<password>` on the command line works too, but it leaves
  the password in your shell history. Prefer the file.
- A network name with no password means an open network.
- The build prints one line that names the network. It never prints the
  password.
- `wifi disconnect` stops the join until the next boot.
- To change the network, flash again with the new values. To remove it,
  flash without `WIFI_SSID`.

The password is stored in clear in the image on the SD card. Anyone who
can read the card can read it. Do not hand such a card or image to
someone who should not know the password.

## When it does not connect

Run these and keep the output:

| Command | What it shows |
|---|---|
| `wifi status` | State, the last failure, and `last_join=` - the steps the last join completed (`scan,sae-commit,auth,assoc,m1,m2,m3,m4,up`) |
| `wifi scan` | Whether the network is heard, and how many frames arrived on each channel |
| `wifi survey` | The same with a long stay on each channel, for a network that is on the air and not in the list |
| `wifi hw` | Radio bring-up, transmit and receive counters, data stalls, the crystal trim |
| `wifi phy` | Receive gain, Bluetooth-sharing bits, tracking and calibration results |
| `wifi trace` | The last events of a join with their times |
| `wifi txtest <network name>` | Whether the access point acknowledges this board's frames, per rate |

Reading `last_join=`:

- ends before `auth`: the network was not found, or the access point did
  not answer.
- ends at `auth` or `sae-commit`: the access point refused the
  authentication. A wrong password shows here for WPA3.
- ends at `m1` or `m2`: the handshake failed. A wrong password shows here
  for WPA2.
- ends with `up`: the join worked.

`wifi opt` shows its test switches (`track`, `track-idle`, `1ss`,
`cal-reuse`, `eapol-fw-rate`, `2g-40mhz`, `5g-80mhz`, `5g`). They last until the next boot and are meant
for fault finding, not for normal use.

## Limits

- One network at a time. No access point mode.
- Hidden networks on channels 52 to 144 are not found.
- The agent may run `wifi status`, `wifi scan` and `wifi hw` only. Joining,
  leaving and every other verb is for the operator at the console.
- Never run against a certification test suite.

## Code

Station logic `src/drivers/wifi_sta.rs`, radio glue
`src/drivers/wifi_rtl8852be_radio.rs`, baked network
`src/drivers/wifi_net.rs` (`baked`) and `build.rs`.
