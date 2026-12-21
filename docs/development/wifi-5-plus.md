# Wi-Fi on the Orange Pi 5 Plus

The 5 Plus has an RTL8852BE card. This guide covers joining a home or
office network with a password (WPA2, WPA3, or open). For a network that
asks for a user name or a certificate, see
[wifi-enterprise.md](wifi-enterprise.md).

State on 2026-12-20: one board joined a WPA2/WPA3 network with WPA3 and
the full handshake. Data transfer over that link, the 5 GHz preference and
the join at boot have not been checked on a board yet.

## Join from the console

```
wifi scan
wifi connect <network name> <password>
wifi status
```

- `wifi scan` lists the networks the board hears, with channel, signal and
  security.
- `wifi connect` starts the join and returns at once. Leave the password
  out for an open network. Add `--wpa3` before the name to refuse WPA2.
- `wifi status` shows the progress. `state=connected` means the link is up.
- `wifi disconnect` leaves the network.

The line with the password is kept out of the command history. The
password is held in memory only, so a typed `wifi connect` is gone after a
reboot.

When the same network is on both bands, the board takes the 5 GHz access
point if its signal is -70 dBm or better.

## Join at every boot

The board images encrypt their file system with a new key at every boot,
so the board cannot save a network by itself. The network is put into the
image when you flash:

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
| `wifi hw` | Radio bring-up, transmit and receive counters, the crystal trim |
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

`wifi opt` shows four test switches (`track`, `cal-reuse`,
`eapol-fw-rate`, `2g-40mhz`). They last until the next boot and are meant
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
