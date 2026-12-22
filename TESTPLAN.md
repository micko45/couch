# Couch — Manual Test Plan (`TESTPLAN.md`)

Run these manual checks on Ubuntu 24.04 / 26.04 LTS desktop and TV/HDMI setups to complement the automated `cargo test` and `--smoke-test` suites.

## 1. Wayland Fullscreen & Auto-Hiding Cursor (R6)
1. Launch `cargo run --release --bin couch` in a Wayland session (`echo $XDG_SESSION_TYPE` -> `wayland`).
2. Add a local M3U or valid test stream in **Menu -> Settings -> Sources**.
3. Start playback of a channel.
4. Press `F` or `F11` to enter fullscreen.
5. Leave the mouse idle for the configured cursor/OSD timeout (default 3-4 seconds).
   - **Expected:** Bottom OSD bar hides and cursor disappears (`none`).
6. Move the mouse or press `I`.
   - **Expected:** OSD bar and cursor reappear immediately.
7. Press `Esc` once to exit fullscreen, `Esc` again to return to the browse grid.

## 2. TV HDMI Output & Bitstream Passthrough (R14)
1. Connect the Linux host to an HDMI TV / AVR.
2. Open **Menu -> Settings -> Audio & Subs**.
3. Select the HDMI PipeWire sink (or leave `auto`) and toggle **HDMI Bitstream Passthrough (AC-3 / EAC-3 / DTS)** on.
4. Play an MPEG-TS stream containing AC-3 audio.
   - **Expected:** Receiver reports Dolby Digital / AC-3 bitstream when supported, or cleanly falls back to stereo LPCM without silence or crashes.

## 3. VA-API / Hardware Decode Verification (R14)
1. Ensure **Menu -> Settings -> Playback -> Hardware Decode Mode** is set to `auto-safe` (or `vaapi` on Intel/AMD, `nvdec` on NVIDIA).
2. Play a 1080p HEVC (H.265) stream.
3. Press `I` (or open **Menu -> Settings -> Diagnostics**) and inspect the `hwdec` badge.
   - **Expected:** `hw:vaapi` (or `hw:nvdec`) is displayed and CPU usage stays low (< 15% on a modern desktop CPU).

## 4. Idle & Sleep Inhibition (R18)
1. Start playback of any channel (or start an active DVR recording with `R`).
2. In a terminal, run:
   ```bash
   systemd-inhibit --list
   ```
   - **Expected:** An entry for `Couch IPTV` holding `idle:sleep` (`block`) is listed.
3. Stop playback (and any active recordings) and re-run `systemd-inhibit --list`.
   - **Expected:** The `Couch IPTV` inhibitor is released.

## 5. Suspend / Resume Stream Recovery (R19)
1. Start playback of a live stream with **Auto-Reconnect** enabled.
2. Suspend the system (`systemctl suspend`) for 10 seconds, then wake it.
   - **Expected:** Couch receives `PrepareForSleep(false)` from `org.freedesktop.login1` and automatically triggers reconnect with exponential backoff (1s, 2s, 4s) without freezing the UI.
