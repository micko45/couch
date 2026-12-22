# Open Issues & Known Limitations (v1)

## Minor v1 Limitations / Follow-ups
1. **Remote Channel Logo Image Downloading:** Channel cards currently render clean high-contrast monogram logo badges to keep 5,000+ channel scrolling instant and offline-safe. Asynchronous on-disk HTTP thumbnail caching (`tvg-logo` -> `~/.cache/couch/logos/`) is a good v1.1 enhancement.
2. **Xtream Series Episode Drill-Down:** Series entries from `get_series` are indexed under the `Series` tab; adding an interactive Season/Episode picker dialog using `get_series_info` is planned for v1.1.
3. **Interactive Audio/Subtitle Track Popover Menu:** The Player OSD currently provides one-click track cycling (`Audio` / `Subs` buttons via `mpv` `cycle audio` / `cycle sub`). Replacing these with named dropdown pickers populated from mpv's `track-list` JSON property is a clean v1.1 upgrade.
4. **Hardware Decode & TV HDMI Verification:** Automated tests verify `libmpv` playback with software decode (`vo=null`) so they run reliably in any environment. Physical VA-API/NVDEC GPU decode and HDMI AVR bitstream passthrough require manual verification per [TESTPLAN.md](TESTPLAN.md).

## Explicitly Deferred to Phase 2 (Per Spec Section 8)
- Stalker / Ministra portals
- HDMI hotplug auto-monitor switching
- PipeWire live sink-change reattach
- Background `systemd` daemon for recordings when app is closed
- DRM / Widevine
- Multi-user profiles
- macOS / Windows support
