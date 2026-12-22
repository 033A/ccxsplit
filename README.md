# ccxsplit

[![Crates.io](https://img.shields.io/crates/v/ccxsplit.svg)](https://crates.io/crates/ccxsplit)
[![CI](https://github.com/033A/ccxsplit/actions/workflows/ci.yml/badge.svg)](https://github.com/033A/ccxsplit/actions)
[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Topology-aware Linux CPU cache-domain splitter for multi-CCX / multi-CCD CPUs (AMD Ryzen, Threadripper, etc.).

`ccxsplit` reads your CPU's L3 cache topology directly from `/sys/devices/system/cpu` and uses `taskset` (no `sudo` required) to isolate background apps onto a secondary L3 cache domain while you game—reducing cross-CCX/Infinity Fabric latency spikes and tightening 1% lows.

## Features
- **Zero-root isolation:** Works out of the box on Fedora, Arch, Ubuntu, and SteamOS without root daemons or manual cgroup delegation.
- **Automatic L3 topology detection:** Maps your exact CCX/CCD CPU lists via `sysfs`.
- **Game wrapper mode (`wrap`):** Moves noisy background apps (browsers, Discord, OBS) to a secondary domain before launch and restores them automatically on exit.
- **Flexible per-game modes:** Pin latency-sensitive games to a single L3 domain (`--domain 0`) or leave heavy multi-threaded games on all cores (`--all-cores`) while still isolating background noise.

## Install
~~~bash
cargo install ccxsplit
~~~

## Quickstart
~~~bash
# 1. Inspect your CPU's L3 cache domains
ccxsplit info

# 2. Launch a game pinned to Domain 0 while moving background apps to Domain 1
ccxsplit wrap --domain 0 -- <game-command>

# 3. Keep a heavy multi-threaded game on all cores, but isolate background apps
ccxsplit wrap --all-cores -- <game-command>

# 4. Check a running process's actual CPU affinity mask
ccxsplit check <pid>
~~~

### Heroic Games Launcher / Steam Usage
- **Heroic (Wrapper Command):** Set wrapper to `ccxsplit` and arguments to `wrap --domain 0 --` (or `wrap --all-cores --`).
- **Steam (Launch Options):** `ccxsplit wrap --domain 0 -- %command%`

## Configuration
Create `~/.config/ccxsplit/config.toml` to customize which background processes get isolated:

~~~toml
background_apps = ["firefox", "chrome", "brave", "discord", "obs"]
~~~

## License
MIT
