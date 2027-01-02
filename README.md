# cnsclockii

`cnsclockii`: the CNS Clock II's GPS receiver, a Synergy SSR-M8F+ (its `@@Cj`)
speaking Motorola M12+ binary at 9600 8N1, on the host it is plugged
into.  Messages per the M12+ User's Guide rev 6.X
(`third_party/motorola/m12plus-users-guide.pdf`), `@@Sm` per the CNS
Clock II manual (2024, p. 76, `third_party/cns/`).  The wire format,
framing, message IDs and each message's encoding and decoding, comes
from gps-wire's `motorola-oncore` and `gps-types` crates
(github.com/charlieh0tel/gps-wire).

Tested on one CNS Clock II only: Rev M (manual, p. 124), with an
SSR-M8F+ (`@@Cj`: FW V3.54, 15-Feb-22).  The manual (p. 3) lists other
receivers, none tested: Motorola Oncore M12+(T), i-Lotus M12M, Synergy
SSR-M8T, Synergy SSR-M8M.  `@@Sm` is an SSR-M8 extension (p. 73):
elsewhere `set --yes` cannot save.  So is `@@Sc` (p. 74): on any
other receiver `check` and `set` show `constellations` as "not on an
M12+".

Build with `cargo build --release`; run the binary on that host.
`make lint` and `make test` before each commit; `make hooks` once per
clone.  CI (`.github/workflows/ci.yml`): deb-workflows' `rust-ci.yml`
(fmt, clippy, tests), `make lint`, and `.githooks/commit-msg` over
every commit.  `audit.yml`: `cargo audit`, weekly and on a change to
`Cargo.toml` or `Cargo.lock`.

## Config

A private file outside every repository, default
`$XDG_CONFIG_HOME/cnsclockii/config.toml`, else `~/.config/cnsclockii/config.toml`
(`--config` for another).  `dump` writes its `[settings]` table and, as a
comment, what `@@Az` leaves for the antenna cable.

```toml
events = "/home/USER/.local/state/cnsclockii/events.log"

[[clock]]                       # one per clock
serial = 404426                 # the clock's, not @@Cj's: its internal delay
device = "/dev/serial/by-id/usb-CNS_Systems_CNS_Clock_II_XXXXXXXX-if00-port0"
# internal_delay_ns = 48        # optional; in place of the table's
antenna = "roof"                # optional; the [[antenna]] it is cabled to

[settings]
pulse_offset_ns = 999999000     # @@Ay
measurement_cable_delay_ns = 5  # @@Az, with the others; 0 if left out
time_mode = "utc"               # @@Aw: gps, utc
mask_angle_deg = 5              # @@Ag
atmospheric_correction = "both" # @@Aq: none, ionospheric, tropospheric, both
pulse_control = "continuous"    # @@Gc: off, continuous, tracking, traim
traim = "on"                    # @@Ge: off, on
traim_alarm_limit_ns = 500      # @@Gf, a multiple of 100, 300 to 1000000
constellations = ["gps"]        # @@Sc, SSR-M8 only (CNS manual, p. 74); optional, left out
                                # it is left alone: gps, glonass, galileo, beidou, qzss,
                                # other-1, other-2, sbas; not none, not all eight
```

The antennas are in a private file of their own, for other tools to read
too: `$XDG_CONFIG_HOME/gps/antennas.toml`, else
`~/.config/gps/antennas.toml`; none if there is no such file.

```toml
[[antenna]]                     # one per antenna
name = "roof"
latitude_deg = 0.0
longitude_deg = 0.0
ellipsoid_height_m = 0.0        # above the WGS 84 ellipsoid, not MSL
cable_delay_ns = 60             # @@Az; optional, left out it is not removed
```

For `check`, `set` and `dump`, a clock's antenna is `--antenna`'s, else
its `[[clock]]`'s `antenna`.  With none, its position is left alone and
no antenna cable is removed.  `antenna set` writes an `[[antenna]]`;
`set` then holds each clock cabled to it there.

`@@Az` is the sum of the clock's internal receiver delay (antenna input
to either 1PPS connector), the measurement cable delay from the 1PPS
connector and, if given, the antenna's cable delay (CNS, R. Hambly, by
email, 2026-11-30).  Left out, the 1PPS is timed at the antenna input,
as for instruments sharing one antenna cable through a splitter.  The
internal delay comes from `serial` through the manual's table (p. 124;
B to I estimated there; Rev H's end, printed 404138, taken as 404318;
Rev M's, open there, as 404999); a serial outside it is an error.
`check` and `set` show the sum's parts.  A setting outside the guide's
range is refused when the config is read.  `dump` splits `@@Az` as the
config does: what is left after the internal and measurement delays is
the antenna cable's.

The clock used is the one whose `device` is there; with two there,
`--serial` (a `[[clock]]`'s `serial`) or `--device` picks one.  A
`/dev/serial/by-id/` path names one clock by its USB serial number.
`--device` alone, with no `[[clock]]` of that device, runs only
commands that need no settings; those also run without a config.

## Install

From the APT repository (github.com/charlieh0tel/apt-repo, "Adding the
repository to a host"):

```sh
sudo apt-get install cnsclockii
```

Or from this tree, with cargo-deb (`cargo install cargo-deb --version
3.8.0 --locked`):

```sh
sudo dpkg -i "$(make -s deb | tail -1)"
```

`make deb` prints the package's path, under `target/debian/`.

The package is `cnsclockii`: `/usr/bin/cnsclockii`, the README and
`/usr/lib/udev/rules.d/60-cnsclockii.rules`.  The kernel's
`ftdi_sio` lacks USB ID 0403:eda8, which some clocks carry: the rule
adds it, and without that such a clock gets no serial port.  For each CNS Clock II
(USB product "CNS Clock II") the rule keeps ModemManager from probing
its port, and links `/dev/tty_cnsclockii` and
`/dev/tty_cnsclockii_<USB serial>`.  With several clocks plugged in,
`/dev/tty_cnsclockii` is the last one to appear: name a clock by its
`_<USB serial>` or `/dev/serial/by-id/` link, or `--serial`.  The links
appear at the next plug-in or boot; installing triggers nothing.
Versions and releases: `RELEASING.md`.

## Commands

`--version` names the build: `x.y.z` from a clean tree on the tag
`vx.y.z`, else `x.y.z-0~git<commits>.g<commit>`, `+dirty` if the tree
had changes (`build.rs`).

| Command | Does |
| ------- | ---- |
| `check` | each setting against the config, `@@Ha`'s hold (says when no satellite is tracked), and `@@As` against the antenna's position if there is an antenna, with the distances between the three; exit 1 on a difference |
| `set [--reset] [--yes]` | the commands for each setting that differs, or reads a value the guide does not define, and, with an antenna, unless the receiver holds at its position, `@@Gd` 0, `@@As`, `@@Gd` 1 (sent even if `@@As` fails), then a 30 s wait for the hold (with no satellite tracked, `@@Ha` shows acquiring, held or not: it says so and exits 1); `--yes` sends them, checks each answer and, if any was sent or after `--reset`, saves (`@@Sm` 1); `--reset` first sends `@@Cf` and `@@Gb`, and on an SSR-M8 streams again what it streamed |
| `dump` | the receiver's settings as `[settings]`; needs the config to split `@@Az` |
| `status` | fix, satellites, antenna, Time RAIM, clock and time from one `@@Ha` and `@@Hn`; the receiver's time against the host's, both as UTC |
| `watch [--seconds N]` | a line a second; flags the hold lost or regained, a Time RAIM alarm, an antenna fault |
| `id` | `@@Cj` |
| `antenna set NAME --latitude D --longitude D --height M [--cable-delay-ns N]` | writes that `[[antenna]]` into the antennas file, a new one if none has the name; keeps the rest of the file and its comments; refuses a file it would make invalid; says how far the antenna moved; touches no receiver |

Exit status: 0 as wanted, 1 a difference or fault, 2 an error.

Nothing that changes the receiver is sent without `--yes`; each command
sent is appended to `events` with its UTC time and its answer, or why
none.  Each antenna's position is checked against `@@As`'s range when it
is read.  No position is printed or logged: only distances between two.
Height is above the WGS 84 ellipsoid (`@@As` type 0).

## The receiver

- After a power cycle `@@Gd` reads 0 while it holds; once set, it reads
  as set.  The hold and the auto-survey are read from `@@Ha`'s receiver
  status (mode 100; the auto-survey bit), never from `@@Gd`.
- Its settings survive a power cycle; position hold does only once
  saved with `@@Sm` 1.
- It holds up to about 1 m from its `@@As`, repeatably; `set` cannot fix it.
- `@@Ha`'s oscillator offset and temperature are outside the manual's
  ranges: not filled as the manual says; `status` marks them.
- `@@Gc`'s query is 40 40 47 63 FF DB 0D 0A; the manual's complete
  string leaves out the 0xFF.
- It streams `@@Ha`, `@@Hn`, `@@Wo` (CNS's own) and `@@Bb`; the tool
  steps over those it does not read, by gps-wire's lengths.

## Other receivers

`@@Cj`'s model line says which: one naming an SSR-M8 is taken as above;
any other, such as the M12+, as polled with no `@@Sm`:

- `@@Ha` and `@@Hn` are polled (rate 0, M12+ guide pp. 157, 167), a
  second apart; on an SSR-M8 they are only read, as rate 0 would stop
  its stream (p. 32).
- `set --yes` skips
  `@@Sm` and says so: the settings last while the receiver has power or
  backup power (p. 13).
- `set --reset` sends `@@Cf` (defaults; almanac, ephemeris, time and
  date cleared; every message polled, p. 124), then `@@Gb` with the
  host's UTC, taken only while no satellite is tracked (p. 140), then
  every setting that differs.  Position hold is then off.  On an SSR-M8,
  whose `@@Cf` also clears what `@@Sm` saved (CNS manual, p. 141), it
  first listens for the messages streamed, refuses if any is not `@@Ha`
  or `@@Hn` (`@@Bb`, `@@Hr` and `@@Wo`, not read, aside), and after
  `@@Gb` streams those once a second again; then saves.  Any other
  receiver stays polled.

Seen on one M12+ timing receiver in a Rev E clock (`@@Cj`: SFTW P/N
61-G10268A, APR 28 2004, MODEL P273T12T17):
nothing streamed; `@@Gf` read 29685, outside the guide's 3 to 10,000;
the `@@Ha` date was 1024 weeks early (a GPS week rollover); `@@As`
answered a set with its position, the height 1 cm off, and held it with
`@@Gd` 1; in hold, mode 100 with no position lock.  The guide's `@@As`
query, 13 bytes of 0xFF (p. 95), is -1 mas, -1 mas, -1 cm: it took that
as a position, held near 0, 0, 0 and lost every satellite.  So `@@As`
is queried as the M12 Oncore supplement has it (p. 25), each coordinate
0x7FFFFFFF, out of range; that answered the held position.  After the
wrong hold it tracked again only once `@@Ga` gave it its position.

`@@As` answered outside its ranges (p. 95) is an error naming the field
out of range.  A status code the guide does not define (`@@Ha`'s fix,
`@@Hn`'s codes) is shown as sent, "(not a defined value)".  `@@Sm`
answered with neither 0 (no change) nor 1 (saved) is an error.

## GPSTime's setup

The messages GPSTime (CNS Systems, Linux) sent the M12+ above when it
started, in order, from an `strace` of its serial writes; data shown
where it is one byte.  Its "Set location" (`MainWindow::SetParametersLocation`)
is the `@@Gd` 0 to `@@Gd` 1 run.

| Step | Messages |
| ---- | -------- |
| identify | `@@Cj` twice |
| every output polled | `@@Cg` 1; rate 0 for `@@Ba`, `@@Ea`, `@@Ha`, `@@Hb`, `@@Bb`, `@@Bk`, `@@Ek`, `@@Bl`, `@@Eq`, `@@Bh`, `@@Bg`, `@@Eg`, `@@Bi` |
| | `@@Gj`, `@@Bo` 1, `@@AQ` 1 |
| set location | `@@Gd` 0, `@@Ga`, `@@As`, `@@Au`, `@@Gd` 1 |
| settings | `@@Aw` 1, `@@Gb`, `@@AP` 0, `@@Gc` 1, `@@Ag` 5, `@@Gd` 1, `@@Aq` 3, `@@Bh` 0, `@@Am` |
| outputs | `@@Hb` 0, `@@Ha` 1, `@@Bn`, `@@En`, `@@Hn` 0 then 1 |
| settings | `@@Ay`, `@@Az`, `@@Gc` 1, `@@Ge` 1, `@@Gf` |
| outputs | `@@Bb` 1, `@@Gk` |
| every minute | `@@Gj`, `@@Bo` 1 |

It never queries `@@As`.  It leaves `@@Ha`, `@@Hn` and `@@Bb` streaming
once a second.

To the SSR-M8F+ (Rev M) it sent the same, but:

- `@@Bh` is not in the rate 0 list.
- After `@@Aq` 3: `@@Ar` 1, `@@Ah` 2, `@@Aj` 4, `@@AB` 4, `@@AE` 0
  (`vp-oncore-command-reference.pdf`: position fix algorithm, satellite
  select options, xDOP type, application type, output align).  The
  receiver answered all but `@@AE`.
- After `@@Ha` 1: `@@Sc` 0, a query, answered 0x13 (GPS, GLONASS and
  QZSS); then `@@Sc` 1, GPS only (CNS manual, p. 74).  cnsclockii
  sets it from `constellations`.
- After `@@Az`: `@@Hn` 1 again.
