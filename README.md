# ccxsplit

[![Crates.io](https://img.shields.io/crates/v/ccxsplit.svg)](https://crates.io/crates/ccxsplit)
[![CI](https://github.com/033A/ccxsplit/actions/workflows/ci.yml/badge.svg)](https://github.com/033A/ccxsplit/actions)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Topology-aware Linux CPU cache-domain and hybrid-core splitter for **AMD multi-CCX / multi-CCD** (Ryzen, Threadripper) and **Intel hybrid P-core / E-core** CPUs.

`ccxsplit` reads your CPU topology directly from Linux `sysfs` and uses `taskset` (no `sudo` required) to isolate background apps—and all of their child worker processes—onto a secondary cache domain or E-core cluster while you game, reducing cross-CCX/Infinity Fabric latency spikes and tightening low percentiles.

## Features
- **Zero-root isolation:** Works out of the box on Fedora, Arch, Ubuntu, and SteamOS without root daemons or manual cgroup delegation.
- **Automatic topology detection:** Detects **Intel hybrid** (`P-cores` / `E-cores` / `LP-E-cores`) via `/sys/devices/cpu_{core,atom,lowpower}/cpus` and **AMD L3 cache domains** (`CCX`/`CCD`) via `/sys/devices/system/cpu/*/cache/index3/shared_cpu_list`.
- **Recursive child-process isolation:** Walks `/proc` `PPid` trees and applies thread-level affinity (`taskset -a`) so nested browser workers (`Isolated Web Co`, `Web Content`, `msedge` renderers, Discord helpers) don't leak back onto your gaming cores.
- **Game wrapper mode (`wrap`):** Moves noisy background apps (Firefox, Chrome, Brave, Edge, Discord, OBS) to Domain 1 before launch and restores them automatically on exit.
- **Optional Proton topology export (`--proton`):** Automatically exports `WINE_CPU_TOPOLOGY` matching your chosen domain so Wine/Proton games don't oversubscribe worker threads.

## Install

### Prebuilt Linux Binary (No Rust Required)
Download the latest static `x86_64` binary from [GitHub Releases](https://github.com/033A/ccxsplit/releases):
~~~bash
tar -xzf ccxsplit-*-x86_64-unknown-linux-musl.tar.gz
install -Dm755 ccxsplit ~/.local/bin/ccxsplit
~~~

### From crates.io
~~~bash
cargo install ccxsplit
~~~

## Quickstart
~~~bash
# 1. Inspect your detected CPU domains (L3 CCX/CCD or Intel P/E cores)
ccxsplit info

# 2. Generate a default config at ~/.config/ccxsplit/config.toml
ccxsplit init

# 3. Keep heavy multi-threaded games on all cores while isolating background apps (recommended for 4-core/CCX chips)
ccxsplit wrap --all-cores -- <game-command>

# 4. Pin latency-sensitive games to Domain 0 (or P-cores / V-Cache CCD) while isolating background apps
ccxsplit wrap --domain 0 -- <game-command>

# 5. Same as above, also exporting WINE_CPU_TOPOLOGY for Proton/Wine
ccxsplit wrap --domain 0 --proton -- <game-command>

# 6. Check a running process's actual CPU affinity mask
ccxsplit check <pid>
~~~

### Heroic Games Launcher / Steam Usage
- **Heroic (Wrapper Command):** Set **Wrapper** to `~/.cargo/bin/ccxsplit` (or `~/.local/bin/ccxsplit`) and **Arguments** to `wrap --all-cores --` or `wrap --domain 0 --`.
- **Steam (Launch Options):** `ccxsplit wrap --all-cores -- %command%`

### Choosing `--all-cores` vs. `--domain 0`
| CPU Topology | Recommended Default | When to Use `--domain 0` |
| :--- | :--- | :--- |
| **4-core/CCX** (Zen 1 / Zen+ / Zen 2 6–8c) | `wrap --all-cores --` | Older/lightweight games that fit under 4 physical cores, or when prioritizing lowest peak frametime spikes. |
| **6-core or 8-core/CCD** (Ryzen 9 5900X / 7950X3D / 9950X3D) | `wrap --domain 0 --` | Most games—keeps the entire engine inside a single large L3 / 3D V-Cache CCD. |
| **Intel Hybrid** (12th Gen+ P-cores + E-cores) | `wrap --domain 0 --` | Keeps games on P-cores (Domain 0) and pins browsers/Discord/OBS onto E-cores (Domain 1). |

## Benchmarks

Tested on **AMD Ryzen 7 2700X** (dual-CCX, 4+4 cores) · **NVIDIA RTX 2060** · **16 GB single-channel DDR4** · **Fedora KDE Wayland** using fixed 60-second MangoHud replay runs.

### Rocket League (with Microsoft Edge ~44% CPU background load)
![Rocket League Benchmark](assets/ccxsplit_rocket_league.png)

| Mode | 0.1% Min | 1% Min | Average FPS | 97th Pct |
| :--- | :---: | :---: | :---: | :---: |
| Baseline | 141.2 | 185.9 | 296.2 | 377.2 |
| `wrap --domain 0` | 149.5 (`+5.9%`) | 187.1 (`+0.7%`) | 275.5 (`-7.0%`) | 346.7 (`-8.1%`) |
| **`wrap --all-cores`** | **149.8 (`+6.1%`)** | **188.1 (`+1.2%`)** | **297.4 (`+0.4%`)** | **384.3 (`+1.9%`)** |

### Fortnite DX11/DXVK (with Microsoft Edge ~44% CPU background load)
![Fortnite Edge Benchmark](assets/ccxsplit_fortnite_edge.png)

`wrap --all-cores` lifted 1% Min FPS (`+1.5%`) and Average FPS (`+1.1%`) while cutting recurring `#2–#4` worst frametime spikes by `7.0–13.2 ms` (`-15%` to `-25%`).

### Topology Study: Single-CCX Pinning & `WINE_CPU_TOPOLOGY`
![Fortnite Topology Study](assets/ccxsplit_fortnite_topology.png)

Pinning Fortnite to one 4-core CCX boosted 97th-percentile FPS by `+4.6%` from L3 cache locality and adding `WINE_CPU_TOPOLOGY` (`--proton`) dropped Peak CPU Load from `62.7% → 45.9%` (`-16.8 pts`) by eliminating worker oversubscription—while demonstrating why heavy DXVK shooters on 4-core/CCX chips perform best with `--all-cores`.

## Configuration
Run `ccxsplit init` to generate `~/.config/ccxsplit/config.toml`:

~~~toml
background_apps = ["firefox", "chrome", "brave", "msedge", "discord", "obs"]
~~~

## License
MIT
