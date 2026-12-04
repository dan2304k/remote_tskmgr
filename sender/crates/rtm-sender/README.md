# rtm-sender

The RTM sender: samples CPU / GPU / memory / disk (and optional extras) on a fixed interval and
sends one JSON packet per tick to RTM viewers on the LAN (UDP broadcast, UDP unicast, TCP
unicast). Wire format: `protocol/PROTOCOL.md`.

## Cargo features

| Feature | Default | What it adds |
|---|---|---|
| *(none)* | yes | Headless daemon. No system libraries needed. |
| `gui` | no | Tray icon (`tray-icon`), a settings window and a viewer window (`eframe`/`egui`, OpenGL via glow; the viewer is the `rtm-viewer` crate). |

```sh
cargo build --release -p rtm-sender                  # headless, ~1.8 MB on Linux x86_64
cargo build --release -p rtm-sender --features gui   # tray + settings, ~8.5 MB
```

The headless build needs Rust 1.89+ (`File::try_lock`); the `gui` feature needs 1.95+
(eframe 0.37 declares rust-version 1.95).

For Windows targets `build.rs` embeds a version resource (the crate version, shown in
Explorer → Properties → Details and by Inno Setup) and `assets/icon.ico` as the exe icon, using
the `winresource` crate (rc.exe from the Windows SDK with MSVC, windres with GNU). If no
resource compiler is found, e.g. a cross `cargo check --target x86_64-pc-windows-gnu` from
Linux, it prints a cargo warning and builds without them; `RTM_REQUIRE_WINRES=1` (set in CI)
makes that an error.

### Linux build dependencies for `gui`

```sh
sudo apt install libgtk-3-dev libayatana-appindicator3-dev libxdo-dev libxkbcommon-dev libwayland-dev
```

At run time it needs GTK 3, libayatana-appindicator3 (or libappindicator3) and an OpenGL
driver (Mesa is fine). The GTK libraries are linked into the `gui` binary, so they must be
installed even to run it with `--no-gui` or without a display; on a server use the headless
build (release asset `rtm-sender-linux-x86_64`) instead. GNOME needs the "AppIndicator and KStatusNotifierItem Support" extension
to show tray icons; KDE, XFCE, Cinnamon and most others show them natively.

Windows needs nothing extra. The `gui` build uses the Windows GUI subsystem, so no console
window opens when it starts at login.

## Running

```
rtm-sender                 # run (tray + settings when built with gui)
rtm-sender --once          # sample once, print the packet JSON, exit
rtm-sender --profile       # measure what each enabled metric costs to sample, exit
rtm-sender --print-config  # show the effective config (file + flags), secret masked
rtm-sender --print-config --show-secret   # ... with the shared secret itself
rtm-sender --no-gui        # gui build: behave exactly like the headless build
rtm-sender --help
```

Config: `~/.config/rtm/sender.toml` (Linux), `%APPDATA%\rtm\sender.toml` (Windows); created
with comments on first run and hot-reloaded when edited. Command-line flags (`--interval`,
`--udp-unicast`, `--tcp-unicast`, `--no-broadcast`) override the file for that run only, and
keep overriding it after edits from the GUI.

On Windows the `gui` build attaches to the parent console when started with `--once`,
`--profile`, `--print-config`, `--help` or `--version`, so their output still appears in the terminal. A
command-line error is printed to the parent console too, or shown in a message box when there
is none.

### Security and privacy (1.0.2)

* **File permissions (Unix).** `sender.toml` holds `shared_secret`, so it is written with mode
  0600 on every save (the save replaces the file, so a mode set by hand on the old file does
  not survive it; 0600 is what you get). The config directory is created with 0700 when the
  sender creates it; an existing directory is not changed. On load, a `sender.toml` that has a
  non-empty `shared_secret` and is readable by group or others is set to 0600, with one info
  line in the log. `sender.log` and `sender.toml.lock` are created with 0600. On Windows
  nothing changes: `%APPDATA%` is already private to the user.
* **Secret never printed.** `--print-config` shows `shared_secret = "********"` unless
  `--show-secret` is given too. The secret is not in the log, the tray status or the settings
  window's status panel: the config types mask it in their `Debug` output, and a TOML parse
  error that quotes the `shared_secret` line has the value masked.
* **Timestamps are strictly increasing.** Viewers with a shared secret reject a packet whose
  `ts` is not larger than the last one from the same sender id, or is more than 5 minutes off
  their clock. The sender sends `max(now, previous ts + 1)`, so a clock stepped backwards or
  two packets in the same millisecond still give a larger `ts`. After a large backward step
  the timestamps run ahead of the clock until it catches up; keep the clock synced (NTP).
* **`general.privacy = true`** (Settings → General → "Hide device names in packets"; default
  `false`) leaves device names out of packets: GPU adapter names become `GPU #N` (N = the
  detected adapter index), sensor names become `sensor0`, `sensor1`, …. Values are
  unchanged. The host name is not affected: set `general.host_name` for that.

### Single instance

One sender per config file: the sender holds an exclusive lock on `<config>.lock` (for
example `sender.toml.lock`, next to the config) while it runs. A second copy with the same
config exits with exit code 3 and "rtm-sender is already running with config …" on stderr
(and, in GUI mode, in the log and on Windows in a message box). `--once` and
`--print-config` do not take the lock. The OS releases it when the process ends, however it
ends; the file stays and is harmless.

### Log file

In GUI mode (the `gui` build, unless `--once` or `--print-config`) the log goes to stderr and
is also appended to `sender.log` in the config file's folder, `--no-gui` included. If that file
is over 1 MB at start-up it is emptied first; there is no other rotation. `RTM_LOG` and `-v`
apply to both. When the Windows `gui` build stops on an error (invalid `sender.toml`, already
running) and stderr goes nowhere, it shows a message box with the error and the log path; with
stderr redirected or a console attached it only prints.

## Tray and settings window (`gui`)

Threads: the daemon loop runs on its own thread, exactly as in the headless build. The tray
icon has its own thread (GTK main loop on Linux, Win32 message pump on Windows). The main
thread opens the settings window when asked. The GUI changes the daemon only through the
config file and the daemon's control channel (reload, pause, shutdown).

Tray menu:

* **status line**: host · interval · number of targets (plus "paused" or "send error"), or
  "daemon stopped unexpectedly" if the daemon thread panicked (unwinding dev builds only; the
  release profile aborts the process).
  On Windows the same text is the icon's tooltip. Linux AppIndicator has no tooltips.
* **Interval 10/s (100 ms) / 5/s (200 ms) / 1 s / 5 s / 15 s / 30 s**: writes
  `general.interval_ms` to the TOML and applies it immediately. The same choices are in
  Settings → General. Any value from 100 ms to 1 hour is accepted in the file or with
  `--interval` (for example `--interval 100ms`). CPU usage and disk/network rates are
  computed at most every 200 ms. At 10/s, every other packet repeats the previous reading
  instead of showing an empty CPU gauge or spiky rates. Each packet still has its own `seq`
  and timestamp.
* **Pause sending / Resume sending**: while paused the loop keeps sampling (so the first packet
  after resuming has correct rates) but builds and sends nothing; `seq` does not advance, so the
  first packet after resuming follows the last one sent. Pause is not saved: a restart always
  sends. The icon is greyed out while paused.
* **Settings…** opens the settings window. On Windows a left click on the icon does the same.
* **Viewer…** opens the viewer window (see [Viewer window](#viewer-window-gui)).
* **Open log file** opens `sender.log` in the default app (its folder if there is no log
  yet); **Open config folder** opens the folder with `sender.toml`. Uses `explorer` (Windows),
  `open` (macOS) or `xdg-open` (Linux).
* **Quit** stops the daemon cleanly and exits.

Settings window: General (host name, interval, hide device names in packets), Network (broadcast on/off and port, interfaces
All / Default route / Named list, skip prefixes, UDP and TCP unicast targets, shared secret
with Show), Metrics (enable and order every known metric, GPU backend, GPU adapter, other
GPUs, disk include list),
Startup (start minimized, show a splash on start, start at login), Viewer (show this PC, listen
for other PCs, port, TCP too, open the viewer at launch).

* **Unicast targets** accept `192.168.1.50`, `192.168.1.50:48001`, `[fe80::1]:48000`,
  `viewer.lan` or `viewer.lan:48001`. Without a port the UDP broadcast port (`udp_port`,
  48000 by default) is used. The address that packets will go to is shown under each row,
  e.g. "sends to 192.168.1.50:48000". Rows are stored as typed. Host names are looked up in the
  background, with IPv4 addresses preferred: UDP names every 60 s (the last good address is
  kept while lookups fail, nothing is sent before the first success), TCP names before every
  connect attempt. A viewer whose address changes is followed without a config reload. Errors are short, wrap under the row, and the full text is on the
  red "!" tooltip.
* **GPU backend** shows readable names. The values in the file stay the same:

  | Shown as | `gpu_backend` |
  |---|---|
  | Auto (recommended) | `auto` |
  | NVIDIA (NVML) | `nvml` |
  | AMD (Linux sysfs) | `amdgpu` |
  | Intel (Linux sysfs, no utilisation) | `intel` |
  | Windows performance counters (any GPU) | `pdh` |
  | Off | `none` |

* **Save** validates everything and shows any errors above the buttons. If valid, it writes
  the TOML (comments in the file are lost, as with any `Config::save`) and applies it with no
  restart. The status panel then shows the result.
* **Revert** drops unsaved edits and reloads the saved settings.
* **Close**, or the window's close button, hides the settings window; the sender keeps running
  in the tray.
* **Viewer** switches to the viewer window. With unsaved edits it asks you to Save or Revert
  first. One window is open at a time: Settings… / Viewer… in the tray switch between them.
* The bottom panel is read-only: where packets go, last packet size and sequence number,
  packets per second, last send error, and the sender version.

`gui.start_minimized = true` (the default) starts with only the tray icon. Set it to `false`
to open the settings window at launch.

## Viewer window (`gui`)

The sender can be a viewer too: tray menu → **Viewer…** (or Settings → Viewer). It shows one
card per host, like the phone app: every metric as a bar with its last 2 minutes drawn over it,
the value, live / stale / offline state, and **Details** for the `detail` tables. Cards wrap
into as many columns as the window is wide.

* **This PC** is always first. Its packets go to the viewer in-process, straight from the
  daemon loop, so it works with no network, with every target turned off, and with broadcast
  blocked. Paused sending makes it go stale like any other host. Untick Settings → Viewer →
  "Show this PC" to hide it.
* **Other PCs** appear once listening is on: "Listen for other PCs" in the window or in
  Settings, or `[viewer] enabled = true`. The viewer then binds port 48000 (`viewer.port`) on
  all interfaces, UDP and, unless `viewer.tcp = false`, TCP, the same as the phone. Senders
  broadcasting on the LAN appear within one interval; senders elsewhere can add this PC to
  their `udp_unicast` / `tcp_unicast`. Our own broadcast coming back is ignored. A firewall
  (Windows Defender Firewall asks the first time; ufw on Linux) may need to allow the port.
  Off by default, because it opens a listening port.
* **Shared secret**: `network.shared_secret` is also what the viewer requires. With a secret
  set, packets from other senders must be signed with it, within 5 minutes of this PC's
  clock, and not replayed (the same rules as the phone, PROTOCOL.md "Auth").
* Everything received is untrusted and checked against PROTOCOL.md "Viewer limits" (8 KiB
  packets, 32 metrics, 64 hosts, 32 TCP connections and 4 per IP, string lengths, nesting
  depth; control and bidi characters stripped). Rejected packets are counted under the
  header with the last reason.
* The listener and the host table run as long as the sender does, so closing the window loses
  nothing. Changes saved in Settings, or made in the file by hand, apply within a moment (the
  listener restarts only when the port or TCP setting changes).
* "TCP: port in use" in the header means another program already listens on that TCP port.
  The UDP port can be shared with other listeners that allow it (`tools/udp-listen.py` and
  this viewer both hear the broadcasts).
* `viewer.open_on_start = true` opens the viewer window at launch, instead of the tray only or
  the settings window: a PC used as a dashboard.

```toml
[viewer]
enabled = false        # listen for other senders (UDP, and TCP if `tcp`)
port = 48000
tcp = true
show_local = true      # this PC's own card
open_on_start = false
```

The headless build has no viewer; `[viewer]` is ignored there.

### Start-up splash

When the sender starts minimized, a small borderless note appears for about 3 seconds in the
bottom-right corner of the primary screen, next to the Windows notification area. It shows
the icon, "rtm-sender is running", where to find the tray icon, and a bar that runs down.
Click it to close it early. The daemon is already sending while it shows. Quit or Settings…
in the tray also work during that time, including one chosen just as it closes. Turn it off with `gui.show_splash = false`, or untick
Settings → Startup → "Show a splash on start". No splash appears when `start_minimized =
false`, because the settings window opens instead. On Linux the work area is not known, so
the note is placed 48 px above the bottom-right corner. Wayland compositors choose the
position themselves. If a borderless window cannot be created, a normal small window with a
title is used.

### Autostart

The "Start at login" checkbox shows whether the sender is registered right now (by this
checkbox, `install.bat` or the setup.exe), not the `gui.autostart` value in the file. Ticking
it and pressing Save registers the sender; unticking it and saving removes the registration,
including one an installer made. Nothing changes until you save. Changing the interval from
the tray leaves the registration as it is.

* Linux: writes `~/.config/autostart/rtm-sender.desktop` (or under `$XDG_CONFIG_HOME`), with
  `Exec=` set to the running executable and `X-GNOME-Autostart-enabled=true`.
* Windows: sets `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\rtm-sender` to the quoted
  executable path.
* If the sender was started with `--config <path>`, the registered command includes it.
* If you move the executable, toggle autostart off and on again to update the path.
* macOS: not implemented (Save reports an error if you enable it).

For a headless machine use the systemd user unit in `packaging/` instead.

### No display

The Linux `gui` binary is dynamically linked against GTK 3 and libayatana-appindicator3: if
those libraries are missing it does not start at all, `--no-gui` included (the loader fails
before `main`). Use the headless build on machines without them. With the libraries present,
when the `gui` build cannot start its GUI, it logs a warning and runs exactly like the headless
build; the GUI never takes the daemon down with it. This happens when:

* `--no-gui` is given;
* on Linux, neither `DISPLAY` nor `WAYLAND_DISPLAY` is set;
* GTK or the tray icon fails to initialise.

If only the settings window fails (for example, no OpenGL), the tray keeps working without it.

## GPU backend and adapter selection

### Which GPU is reported: `metrics.gpu_adapter`

```toml
[metrics]
gpu_adapter = "auto"     # or "#1", or part of the adapter name such as "R9700"
```

* `auto` (default) reports the adapter with the most dedicated VRAM. A discrete card beats
  an integrated GPU, even when the integrated GPU drives the display. VRAM ties go to the
  non-integrated adapter, then to the lowest index.
* `"#N"` is the index in the detected list. A name substring is matched case-insensitively,
  and the first match wins. A value that matches nothing is logged and treated as `auto`.
* Settings → Metrics → **GPU adapter** lists the detected adapters with their index and VRAM,
  marks the one being reported now, and also has a free-text field. Picking an adapter stores
  its name, or `#N` if another adapter has the same name.
* Detection on Windows uses DXGI (`EnumAdapters1`). It gives each adapter's name, the LUID
  that the performance-counter instances carry, and the dedicated VRAM. Compute-only cards
  with no display attached are included. If DXGI fails, the display-class registry
  `DriverDesc` names are used. Those have no LUID, so `auto` falls back to counter
  heuristics.
* Detection on Linux reads each `/sys/class/drm/cardN`. The name comes from
  `device/product_name` when present, otherwise from the PCI vendor and device ids. VRAM
  comes from `device/mem_info_vram_total`.

Packets carry only the reported adapter's `name` (and VRAM, temperature, clock). To see what
was detected and why an adapter was chosen, run `rtm-sender -v` (or `--once -v`): each GPU
logs a `gpu selection` line at debug level whenever the choice changes, with `adapter_index`,
`backend`, every detected adapter and its load (`adapters`), the per-engine loads
(`engines`, Windows) and, on Windows, `adapter` (the LUID) and `selected_by` (`gpu_adapter`,
`largest_vram`, or a fallback heuristic). These diagnostics are no longer sent in packets:
no viewer draws them, and with several GPUs they made the packet larger than one datagram.

### More than one GPU: `metrics.gpu_extra`

```toml
[metrics]
gpu_extra = "discrete"   # or "all" (integrated GPUs too), or "none"
```

`gpu` is the primary GPU chosen by `gpu_adapter`. The other GPUs are sent as their own
metrics, `gpu2`, `gpu3`, ... (labels `GPU2`, `GPU3`), in detected-list order, at most 7 of
them. The viewer shows each as its own gauge.

* `discrete` (default) adds every other discrete GPU, so a hybrid laptop still reports only its
  dGPU and a desktop with two cards reports both. `all` adds integrated GPUs too. `none`
  reports only the primary GPU, as earlier versions did.
* Each extra GPU is pinned to its adapter: a backend that cannot read exactly that adapter
  declines it, and a GPU nothing can read is logged and left out (the numbering stays
  without gaps). No GPU is ever reported twice.
* Extras need `gpu_backend = "auto"` or `"pdh"`. A forced vendor backend (`nvml`, `amdgpu`,
  `intel`) reports one GPU.
* The viewers can show a host's GPUs as one combined item (average utilization): the phone
  app's Settings → Display → **Combine GPUs**, or the checkbox in the viewer window.
* Settings → Metrics → **Other GPUs** sets it and shows which GPU each `GPUn` will be.
* With `general.privacy`, the extras' names become `GPU #N` like the primary's.

### What the percentage means

* **Windows performance counters (`pdh`):** instances are grouped per adapter. The value is
  the busiest engine type on that adapter: 3D, Compute_0/1, Copy, VideoDecode/Encode and so
  on. Each type is summed over processes and capped at 100. This is Task Manager's
  semantics, so a card running only AI/compute work shows its load.
  The per-type numbers are in the `gpu selection` debug log line (`engines`). An idle GPU
  reports 0.
  A tick whose counter data is invalid repeats the previous value, and only three failed
  queries in a row give an empty value.
* **AMD on Linux (`amdgpu`):** `gpu_busy_percent` of the chosen card, which includes compute.
  The `gpu selection` debug log line gives every card's `busy`, `vram_used_mb` and
  `vram_total_mb`.
* **Linux hybrid laptops (`amdgpu` and `nvml`):** a discrete GPU that powers down when idle
  is not read while its `power/runtime_status` in sysfs says `suspended`, because reading
  it would wake it. It reports 0 with `detail.state = "asleep"`. Once such a GPU has been
  read idle it is left alone for 10 s, so that polling does not keep it awake; load that
  starts in that window shows up to 10 s late. A GPU that never suspends (a desktop card,
  or one driving a display) is read every tick.
* **NVIDIA (`nvml`):** the device that matches the chosen adapter. On hybrid laptops the
  dGPU sleeps at idle and cannot be read. It then reports 0 with `detail.state = "asleep"`
  and keeps retrying, instead of being dropped for the integrated GPU. Asking a sleeping
  GPU makes the driver wake it, which is slow and costs CPU time, so a read that took 50 ms
  or more and found the GPU idle is repeated for 10 s before NVML is asked again.

### Backend choice

On Windows `auto` uses the Windows performance counters (what Task Manager reads) and falls
back to NVIDIA (NVML); the counters cost almost nothing and never wake a sleeping GPU. Choose
`nvml` explicitly if you want the GPU temperature and clock in the detail. On Linux `auto`
tries NVIDIA (NVML), then AMD and Intel sysfs. In `auto` mode, a backend skips itself if the target adapter is not its vendor's.
On an all-AMD Windows PC that means the counters are used, and they report the target
adapter. A backend is chosen if its first reading has a value. A backend that has never
produced a value may be replaced once by the next one, after 5 empty reads. A backend that
has worked is never replaced. Every backend except Intel sysfs repeats its last value for up
to 3 empty ticks. An explicitly chosen backend never switches, and it reports its own default
adapter if the target is not one of its own.

### Disk active time and network utilization

Besides throughput, `disk` and `net` carry a percentage the viewers can show instead (tap the
dial on the phone, click the row in the viewer window):

* **`disk.detail.active_pct`**: active time, as in Task Manager: the share of the interval a
  physical disk had at least one I/O in flight. With several disks it is the **busiest
  disk's** active time, not an average and not a sum: one disk pegged at 100 % shows 100 %
  however many idle disks the host has (an average would hide the bottleneck; the MB/s value
  is already the total over all disks). Linux reads `io_ticks` from `/proc/diskstats` for
  whole physical disks (`/sys/block/*` with a `device`; loop, zram, device-mapper and md are
  left out); Windows reads `\PhysicalDisk(*)\% Idle Time` (active = 100 − idle).
  `metrics.disk_include` limits it to the disks that hold the listed disks, partitions or
  volumes (`C:`, `sda1`, `vg-root`, ...).
* **`net.detail.util_pct`**: utilization, as in Task Manager: (received + sent bits/s) / link
  speed, capped at 100, for the busiest counted interface. Interfaces whose driver reports no
  link speed (most Wi-Fi on Linux) are left out; when none reports one, the key is absent and
  the viewer shows a dash in that view.

### Packet size

The sender keeps packets small (one per interval, one UDP datagram each):

* Per-core CPU figures, the per-disk table and the GPU selection diagnostics are not sent.
* Static values are sent once, when they change, and then every 30 s: `name`, `total_mb`,
  `swap_total_mb`, `vram_total_mb`, `max_freq_mhz`. Viewers keep the last value for 90 s, so
  their detail tables still show them.

## Tests

```sh
cargo test -p rtm-sender                  # headless
cargo test -p rtm-sender --features gui   # also runs the GUI model tests; needs no display
cargo test -p rtm-viewer                  # viewer intake, registry, UDP/TCP listener (loopback)
```

The tray icons in `assets/` are generated by `gui::icon::render`. After changing the drawing,
regenerate them with `RTM_REGEN_ICONS=1 cargo test -p rtm-sender --features gui icon`. The
same command rewrites `assets/icon.ico` (16–256 px, PNG entries), the Windows exe icon.
