# Couch — Native Linux IPTV Player

**Couch** is a fast, native, single-user IPTV player and DVR for Ubuntu LTS (24.04 & 26.04) built with Rust, GTK4, libadwaita, `libmpv` (`GLArea`), SQLite (WAL), and `ffmpeg`.

> **Notice:** Couch ships with zero preloaded channels, playlists, or scraping. It is designed exclusively for playing and recording user-owned IPTV subscriptions using standard formats (M3U/M3U8, Xtream Codes, XMLTV).

## Features
- **Native Performance:** Rust + GTK4 + libadwaita (Wayland-first, X11 fallback) with virtualized `GridView` supporting 5,000+ channels smoothly.
- **Standards-Compliant Playlists:** Lenient M3U/M3U8 parser (`#EXTVLCOPT`, `#EXTGRP`, `catch-up*`, `x-tvg-url`) and Xtream Codes client (Live, Movies, Series, XMLTV).
- **Channel & Category Manager:** Bulk hide/unhide categories and channels, pin categories, create custom local groups, rename channels, and override EPG IDs — all persisted in SQLite across playlist refreshes.
- **libmpv Video Engine:** Embedded OpenGL `GLArea` with `hwdec=auto-safe`, PipeWire audio & optional HDMI bitstream passthrough (AC-3/EAC-3/DTS), subtitles, and exponential-backoff auto-reconnect.
- **Zero-Overhead DVR:** Instant (`R`) and scheduled EPG recordings via `ffmpeg -c copy` to `.ts` or `.mkv`.
- **EPG Guide (`G`):** 24-hour timeline with "now" indicator, XMLTV `.xml`/`.xml.gz`/`.xml.xz` ingestion, and fuzzy channel matching.
- **Linux Desktop Integration:** GNOME Keyring secret storage (`oo7`) with `0600` TOML fallback, `org.freedesktop.login1` idle/sleep inhibition, and suspend/resume stream recovery.

## System Dependencies (Ubuntu 24.04 / 26.04)
```bash
sudo apt update && sudo apt install -y \
  libgtk-4-dev \
  libadwaita-1-dev \
  libmpv-dev \
  libepoxy-dev \
  ffmpeg \
  pkg-config
```

## Build, Run & Test
```bash
# Run full automated test suite (golden M3U, proptest fuzz, wiremock Xtream,
# 500-channel EPG .xml.gz matcher, SQLite persistence, local AES-128 HLS & AC-3 MPEG-TS
# playback + 3s DVR recording)
cargo test --workspace

# Run headless/automated 5,000-channel UI smoke test
cargo run --bin couch -- --smoke-test

# Launch Couch
cargo run --release --bin couch
```

## Keyboard Shortcuts (Couch Mode)
| Key | Action |
|---|---|
| `Enter` | Play selected channel / EPG item |
| `G` | Open 24h EPG Guide |
| `I` | Toggle Player OSD |
| `R` | Instant Record toggle (Player) / Schedule Recording (EPG Guide) |
| `F` / `F11` | Toggle Fullscreen |
| `M` | Mute / Unmute |
| `Space` | Pause / Resume |
| `PgUp` / `PgDn` | Previous / Next channel |
| `Esc` | Exit fullscreen / Back to browse grid |

## License
Licensed under the GNU General Public License v3.0 or later. See [LICENSE](LICENSE).
