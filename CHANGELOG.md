# Changelog

All notable changes to VRCResolver. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project uses date-driven versioning (`YYYY.M.D.N` for releases, `YYYY.M.D.N-XXXX` for development builds).

Release entries are listed newest first. This changelog starts with the first public GitHub release.

<!-- Entries under "## Unreleased" are appended automatically by the changelog-append GitHub
     workflow on every push to main, then promoted to the versioned section by release.yml when
     a tag is cut. Keep this section public-facing and concise. To override an entry, amend the
     commit subject before merge or mark the commit [skip changelog]. -->

## Unreleased

### Added

- Add supporters link to startup banner (8e4cf2a)

### Fixed

- Fix release slice gh json args (d235d52)
- Version welcome cache entries (6e0d2d2)
- Confirm audio-only hls playback (5cc9d62)
- Mark stream probes live in simulator (38e2a83)
- Key plays by raw id and cap head read (598c2ff)
- Gate winget codec check to windows (937fe5b)
- Bound vrchat log reads and buffers (85cd587)
- Write hosts removal atomically as bytes (6d7ccd6)
- Parse wrapper event action as json (f4ad284)
- Keep msgpack when welcome omits format (924b274)
- Preserve set-cookie and hop headers (e640721)
- Enforce relay prefetch policy and caps (214c53c)
- Verify relay cert signature and dates (8f3ef76)
- Seal linux keys and private lock dir (20bb8de)
- Check retry hints and empty tool dir (ce9c29d)
- Parse utf8 timestamps without panic (d36c3a8)
- Wait for inaccessible process exit (05f5ae1)
- Report state folder removal errors (a2efd48)
- Scope updater stops to install dir (c75d71b)
- Accept nightly beta release tags (1e54483)

---

## [v2026.12.26.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.12.26.0) - 2026-12-26

### Added

- Add opt-in 18+ site gate (8a7a04f)

### Changed

- Spell out generic names (fa47389)
- **deps:** Bump serde past the yanked release (a80fb63)
- **deps:** Bump the minor-and-patch group with 5 updates (#94) (52fcd6b)
- **deps:** Bump the minor-and-patch group with 3 updates (#95) (3e28a11)

### Fixed

- Keep the player sim silent (88f81c4)
- Reconnect quietly on 1001 mesh handoff (f6be70f)

---

## [v2026.12.12.2](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.12.12.2) - 2026-12-12

### Added

- Add Linux and Proton runtime support (668ec17)

### Changed

- **deps:** Bump windows-sys from 0.61.2 to 0.101.0 (#91) (74e4e86)
- **deps:** Bump minor-and-patch group and use aws_lc_rs (#90) (33e1571)
- **deps:** Bump windows and windows-core to 0.101.0 (#93) (46b2f44)
- Optimize client hot paths and add v4 tunnel (c012581)
- Add v5 protocol and relay prefetch (215cc06)

### Fixed

- Accept v4-native subprotocol on upgrade (f1981cf)
- Strip beta and pr build stamps (deddca0)

---

## [v2026.12.7.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.12.7.0) - 2026-12-07

### Added

- Report player errors and relay state on stalls (bdf3dc7)
- Add opt-in error reports (d3ace8c)
- Add full-stack relay WMF gate (1612cd3)
- Add player sim and fix relay pause (8fc8dd8)

### Changed

- **deps:** Bump minor-and-patch group (2 updates) (7ade2a0)
- **deps:** Bump cookie from 0.18.2 to 0.18.3 (9001455)

### Fixed

- Widen unity keyframe seek window (6c6547a)
- Watchdog, relay and mesh stability (53381a3)

---

## [v2026.12.1.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.12.1.0) - 2026-12-01

### Added

- **ytdlp:** Log VRChat's format on the START line (7742dba)

### Changed

- Spell out dev as development (0975251)
- Spell out info, args, temp and win names (b69ec9b)
- Spell out amp and semi (d6c3728)
- Spell out out, exe and single-letter names (0127e05)
- Spell out abbreviated Rust names (21f3ad2)
- style(watchdog): spell out abbreviated names (57030cd)
- **watchdog:** Move VRChat log tailing into tail.rs (c32ec11)
- Spell out single-letter names (67176b7)
- **watchdog:** Share one room-change matcher (c3f101d)

### Fixed

- **watchdog:** Close playback contract bypasses (1fd8f90)
- **changelog:** Add blank line after section headings (8696a70)
- **watchdog:** Log a delivery after the reply is written (744ea8b)
- **watchdog:** Keep a gateway excuse past mid-play failures (24b55bb)
- **watchdog:** Record gateway delivery before replying (29e473f)
- **watchdog:** Pin Unity route to the rejected screen (891e30a)
- **watchdog:** Clear only the playing screen's Unity route (65a1963)
- **watchdog:** Retry transient failures, pause per video (8901484)
- **watchdog:** Keep the Unity route to one world and player (f819c6b)
- **watchdog:** Read the player from VRChat's format pin (8fac8f9)
- **watchdog:** Keep AVPro quality on world reloads (228ebf2)

---

## [v2026.11.27.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.11.27.0) - 2026-11-27

### Added
- **fallback:** Skip the server for native fallback hosts (1b28571)
- **relay:** Log cf-ray on hitches and failures (89767e6)
- **update:** Add native update prompt dialog (2c65d44)
- **update:** Add release notes and manual check (9e2e386)
- **console:** Add Spotify link feedback (0c38bdd)

### Changed
- **deps:** Bump the minor-and-patch group with 3 updates (#86) (0f4d330)

### Fixed
- **fallback:** Harden native fallback and exit watch (89dd9e2)
- **hooks:** Run pre-push from wsl (c22d613)
- **update:** Keep dialog above console (6dea369)
- **watchdog:** Route non-AVPro rejections to Unity (ae1d5ec)

---

## [v2026.11.20.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.11.20.0) - 2026-11-20

### Added
- **console:** Rewrite the console in plain words (c10f395)
- **console:** Show server errors in the console (5022381)
- **relay:** Play a slow live stream straight from the CDN (b7aba7f)
- **console:** Add repair, trim commands, ask before UAC (7e30c83)

### Changed
- **deps:** Bump the minor-and-patch group with 3 updates (#85) (92437fc)

### Fixed
- **console:** Fix narrow layout and repeated Failed rows (f9ef90a)
- **console:** Print each server error once (da7d14c)
- **local:** Play the original audio instead of the dub (a94a89b)
- **patch:** Poll for re-apply in the running-target test (e6a2dbb)
- **vrclog:** Keep quieting repeats after 64 failed links (116ee5f)
- **vrclog:** Report a failing link once every 10 s (52352c1)
- **console:** Keep Failed row, match request keys (306e973)

---

## [v2026.11.10.1](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.11.10.1) - 2026-11-10

### Added
- Resolve YouTube on the PC when the server can't (10045cb)

### Changed
- **deps:** Bump tokio-tungstenite from 0.29.0 to 0.30.0 (#78) (794caec)
- **deps:** Bump rustls from 0.23.45 to 0.23.46 (#79) (f70544e)
- **deps:** Bump zip from 2.4.2 to 9.0.3 (#80) (7567526)
- **deps:** Update crates and ruff (e04cfe8)
- **deps:** Update cc, flate2 and zip (620471e)
- **deps:** Update winnow (64a657d)
- **relay:** Split oversized modules (d11538f)

### Fixed
- **uninstall:** Only delete files the app installed (f66a7fa)
- Set the exec bit on the shell hooks (f49ac09)
- Tighten client security and match the style guide (8cdbc29)
- **relay:** Trim live playlists and stop retry storms (1d0c03d)
- **patch:** Report startup recovery as a normal line (8ace1ba)
- Keep the shell lint files on LF (f69923a)

---

## [v2026.10.17.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.10.17.0) - 2026-10-17

### Added
- **rust:** Port the uninstaller and only ask for admin rights to clean up relay TLS when something is left (072753c)
- **rust:** Port the updater with shared release, hosts and stop helpers (d61fe09)
- **rust:** Add the vrcresolver watchdog binary wiring startup, relay fallback and shutdown (05dd89b)
- **rust:** Port the interactive terminal, command registry and console input (c03a85b)
- **rust:** Port patch manager, codec probe, update and shutdown maintenance (bff4e39)
- **rust:** Port the hosts entry manager and the VRChat log monitor (bffe32d)
- **rust:** Serve the relay over https with a locally trusted certificate (828e765)
- **rust:** Port the local video relay (cc61491)
- **rust:** Port the mesh client, welcome cache and failure reporting (2c14b0c)
- **rust:** Port the IPC pipe server, resolve cache, og hint and health gate (da45a0a)
- **rust:** Start the watchdog crate with settings and the setting registry (cd5a571)
- **rust:** Port the logger, console, tools restore, crash log and WinINet limit (cc2eba5)
- **rust:** Port the shared library and the yt-dlp shim to Rust (75cf477)
- **relay:** Treat /api/stream links as first-party playback and drop the Popcorn and Archive sections from the legal docs (ddc252e)
- **logging:** Stamp nightlies as dev, write startup, perf and session numbers to the log and cap client logs at 64 MiB (7caea65)

### Changed
- **terminal:** Block on key input and skip unchanged idle frames; rescan the VRChat log dir every 5 s (960d706)
- **relay:** Stop allocating per chunk and per manifest line (1bdf338)
- **build:** Cap the gen0 GC budget at 4 MB for the shipped exes (8c07082)
- **build:** Ship the Rust executables and remove the C# projects (c8bd85c)

### Fixed
- **vrclog:** Say when videos fail because VRChat has no sound output (7efd757)
- **patch:** Only keep a newer VRChat binary when it checks out (e0f3122)
- **mesh:** Resend a pending resolve once, then fall back (2ea71fc)
- **hosts:** Don't prompt again after a declined startup UAC prompt (e864ea9)
- **client:** Stop repeat UAC prompts, log replays and id churn (4f35345)
- **uninstall:** Skip a watchdog process that has already exited (7794f2f)
- **uninstall:** Share the watchdog's restore and stop on a watchdog it can't inspect (34b00e1)
- **updater:** Relaunch the watchdog even though the console is gone (f179043)
- **shutdown:** Log whether the clean-exit flag was written (9b663d2)
- **shutdown:** Restore VRChat's tools first and run one shutdown for every exit path (4baed9c)
- **patch:** Back up VRChat's yt-dlp only once the download is complete (ae604e4)
- **patch:** Restore yt-dlp safely when the wrapper is running or the og is gone (23a56cb)
- **wrapper:** Skip notifications once the watchdog pipe is gone (c93a0c8)
- **ipc:** Let real timeouts and probes reach the health gate (1099ec4)
- **ipc:** Don't count a skipped video as a resolver failure (0bc0576)
- **ipc:** Tell the server the time that's actually left on every attempt (94b1415)
- **mesh:** Accept the server's playback quality update quietly (55168e3)
- **mesh:** Notice a dead socket within seconds while a resolve is waiting (7da2b4a)
- **mesh:** Keep backing off from a node that drops links right after welcome (94541f4)
- **mesh:** Reconnect at once when a resolve arrives during a backoff (26a67f5)
- **mesh:** Give up on a stuck connect after 8 s and log which phase stalled (e1b03f7)
- **mesh:** Keep retrying the mesh socket after a failed first connect (1a698a0)

---

## [v2026.9.30.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.9.30.0) - 2026-09-30

### Added
- **vrclog:** Warn when VRChat starts with no audio devices (26f83c1)

### Changed
- **wrapper:** Move relay wrapping and request building into shared (0b4dc6d)

### Fixed
- **release:** Resolve author handles from the commits api (d357371)
- **hosts:** Single-flight the uac prompt (9b89b5a)
- **ytdlp:** Rotate the wrapper log and share one stdout stream (b16c385)
- **relay:** Time out stalled client writes (7bc5bff)
- **mesh:** Abort half-dead sockets and reset backoff on welcome (183c4a6)
- **release:** Credit authors by profile link instead of a mention (1ff9858)
- **patch:** Sweep orphaned PyInstaller temp dirs from the VRChat tools dir (89476c5)
- **console:** Turn off QuickEdit so selecting text in the window cannot stall resolves (58fcd0e)
- **relay:** Stop leaking player connections and fall back to direct links when the relay jams (094da26)
- **relay:** Enforce the netsh timeout during HTTPS setup (67eda5b)
- **mesh:** Bound websocket connect and send so one stall cannot block every resolve (32b404b)
- **ipc:** Time out a resolver health probe that never reports back (a961d7b)
- **patch:** Keep watching when the bundled wrapper goes missing instead of halting (0bc0a61)
- **mesh:** Log why each failed reconnect attempt failed (a6255ae)
- **relay:** Drop the late-segment hitch warning that fired on normal playback pacing (3233f51)
- **ipc:** Keep videos on our resolver while VRChat's own resolver is blocked on that site (4cdb236)
- **vrclog:** Stop counting a play cut short by a world change as a failure (41e9ae7)
- **mesh:** Resend a resolve that was in flight when the socket dropped (f24caa2)
- **mesh:** Reset reconnect backoff when the server confirms a cached welcome (cda9268)
- **patch:** Stop re-backing-up VRChat's yt-dlp every tick while the wrapper is missing (4aabd3a)

---

## [v2026.9.5.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.9.5.0) - 2026-09-05

### Fixed
- **wrapper:** Skip the post-og re-ask when the server already re-raced (cc1393f)
- **wrapper:** Record combined terminal resolve failures (e5cb872)

---

## [v2026.9.1.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.9.1.0) - 2026-09-01

### Added
- **terminal:** Complete as you type, suggest on typos, and edit mid-line (ea3d61a)
- **client:** Add a high quality option for the best rung a source offers (d7c4a1b)

### Fixed
- **terminal:** Repaint the prompt while typing into a suggestion (fc13a5f)
- **resolve:** Return to the server after a failed native fallback (7ce6095)
- **wrapper:** Anchor the server retry hint and never exit 0 without a url (e5acf59)
- **wrapper:** Fail og timeouts, cap default avpro height at 1080, split client deadline reason (573184a)

---

## [v2026.8.21.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.8.21.0) - 2026-08-21

### Added
- **watchdog:** Resolver health gate pauses mesh resolving after repeated failures (40b6c52)
- **shared:** Blocked-address policy, resolved-url emit guard, relay liveness probe (8b42d4b)
- **client:** Verified codec claims and the richer server wire contract (3f6e8f6)

### Changed
- Bump the minor-and-patch group with 3 updates (#71) (9b6106d)
- Bump the minor-and-patch group with 1 update (#72) (773dad4)
- style(shared): ascii punctuation in new comments (849afb7)
- **watchdog:** Group sources into subfolders (a2c53ed)
- Bump xunit.runner.visualstudio from 3.1.5 to 4.0.0 (#73) (3eef23c)

### Fixed
- **mesh:** Fail pending resolves on clean close and lost sends, bound ipc fallback write (167d2f5)
- **mesh:** Discovery redirects must land on a first-party dns host (c887d77)
- **relay:** Connect-time address guard, origin rejection, in-flight cap (76503c5)
- **wrapper:** Emit-shape guard, relay probe on direct urls, bounded og wait, stdout write hardening (d0dd3fc)

---

## [v2026.7.14.0](https://github.com/RealWhyKnot/VRCResolver/releases/tag/v2026.7.14.0) - 2026-07-14

### Breaking
- Rename product to vrcresolver (d8dd29b)

### Changed
- Bump the minor-and-patch group with 1 update (#68) (7da7132)

---

## [v2026.6.30.1](https://github.com/RealWhyKnot/WKVRCProxy/releases/tag/v2026.6.30.1) - 2026-06-30

### Fixed
- **release:** Use central date for changelog promotion (c7a570d)
- **wrapper:** Fall back to native yt-dlp when og backup is missing (013bae9)

---

## [v2026.6.15.1](https://github.com/RealWhyKnot/WKVRCProxy/releases/tag/v2026.6.15.1) - 2026-06-16

### Changed
- **proxy:** Remove client gpu helper sharing (aec5a6a)

---

## [v2026.6.15.0](https://github.com/RealWhyKnot/WKVRCProxy/releases/tag/v2026.6.15.0) - 2026-06-15

### Fixed
- **vrc:** Arm native fallback on playback failure (4c506cd)
- **updater:** Recover release update flow (a70a452)

---

## [v2026.6.12.0](https://github.com/RealWhyKnot/WKVRCProxy/releases/tag/v2026.6.12.0) - 2026-06-12

### Changed
- Refactor proxy client hotspots (27aa711)
- Bump the minor-and-patch group with 1 update (#63) (cc33fb8)
- Bump MessagePack and MessagePackAnalyzer (#64) (eb1e893)

### Fixed
- **mesh:** Use proxy public endpoint (648c66b)
- **resolve:** Forward wrapper height caps (e5d25a3)
- **build:** Keep BuildInfo generated under obj (3100fd2)

---

## [v2026.5.27.0](https://github.com/RealWhyKnot/WKVRCProxy/releases/tag/v2026.5.27.0) - 2026-05-27

### Added
- **helper:** Surface helper_eligibility_skipped frames on watchdog console (f402c53)
- **helper:** Hold-and-announce flow for window-pull leases (100e71f)
- **updater:** Opt-in to prereleases for both startup nudge and updater (44d6b81)
- **wrapper:** Reactive og fallback on observed AVPro load_failure (59dc5d7)
- **wrapper:** Surface server public_message via og_fallback_notify (58e2c35)

### Changed
- **helper:** Hardcode GPU throttle; refuse integrated GPUs (79439bd)
- Bump the minor-and-patch group with 2 updates (#61) (b4528b1)

### Fixed
- **helper:** NVENC scale_cuda filter syntax and NVDEC reference-frame pool (0d339d3)
- **helper:** Route seg 0 through software decode + reject empty output (0aca4ac)
- **helper:** Widen NVDEC pool to 32 + retry truncated video via software (ab18327)
- **helper:** Run video-duration check on every decode path (f66790f)
- **helper:** Fall back to container duration when stream tag missing (b39602a)
- **relay:** Scope manifest classification to .m3u8/.mpd extensions (d23943d)
- **vrclog:** Avoid replaying old failures on startup (f2bc3d0)
- **relay:** Retry fresh port after bind failure (07c9ba7)
- **helper:** Drop +discardcorrupt and emit SPS at every IDR (3c0eb3e)

---

## [v2026.5.16.0](https://github.com/RealWhyKnot/WKVRCProxy/releases/tag/v2026.5.16.0) - 2026-05-16

### Added
- **helper:** Expand helper lease + resolve diagnostics (29d82cf)
- **helper:** Trust key challenge, encoder smoke test, pre-upload validation (9f913f4)
- **wrapper:** Retry resolve on discovery_in_progress with deadline-aware hold (49fb3b7)
- **wrapper:** Bump resolve deadline from 18s to 28s (c89e234)
- **wrapper:** Classify og-fallback content_not_found patterns (c7a4376)

### Fixed
- **wrapper:** Re-establish pipe per retry so resolve retries can actually send (5070472)
- **ipc:** Align watchdog per-request budget with wrapper deadline (c64298e)

---

## [v2026.5.14.0](https://github.com/RealWhyKnot/WKVRCProxy/releases/tag/v2026.5.14.0) - 2026-05-14

### Added
- **watchdog:** Add interactive terminal and HTTPS relay bootstrap (b0475d0)
- **watchdog:** Add advanced terminal renderer (11749d3)
- **helper:** Ship ffmpeg and handle transcode leases (f150370)
- **helper:** Add hitch diagnostics and benchmarked presets (036692e)
- **mesh:** Playback_feedback emits delivered_height + kind=playing telemetry (f133ffb)
- **helper:** Add ffmpeg hardware decode fallback (2caac69)

### Changed
- Improve helper diagnostics and terminal input (3988dad)
- **patcher:** Identify wrappers by marker; drop bundled yt-dlp (0286d54)

### Fixed
- **relay:** Stream-localize manifests so playback_id tokens dont 502 (fa74463)

---

## [v2026.5.10.4](https://github.com/RealWhyKnot/WKVRCProxy/releases/tag/v2026.5.10.4) - 2026-05-10

### Added
- Local WhyKnot trust gateway for VRChat video players, including `localhost.youtube.com` playback URLs that keep first-party WhyKnot streams inside the allowed playback path.
- Direct handling for pasted `whyknot.dev` playback proxy URLs, so a first-party proxy URL in a video player resolves to a local manifest instead of recursively re-resolving itself.
- Local HLS/DASH manifest localization for first-party WhyKnot proxy URLs, including child manifests and segment URLs with stable local names.
- Mesh client support for WhyKnot backend protocol negotiation, binary response handling, cached welcomes, reconnects, and playback feedback.
- WKVRCProxy updater and uninstaller executables with zip verification, rollback-aware updates, hosts cleanup, state cleanup, and install-folder removal.
- Persistent logs, crash snapshots, startup/runtime context, and redacted error reporting.

### Changed
- Reorganized the client into focused modules for URL policy, relay target validation, manifest rewriting, header forwarding, port tracking, resolve cache, and wrapper behavior.
- Hardened relay shutdown and cleanup so port files, patched binaries, sidecar files, state files, named pipes, and child processes are cleaned when possible.
- Build and release pipeline now signs tagged builds, emits a per-file SHA256 manifest, and gates release notes for public wording and ASCII output.
- Documentation now describes the current watchdog-only architecture, trust gateway behavior, quick start, updater, uninstaller, build pipeline, and release process.

### Fixed
- Prevented non-WhyKnot URLs and local gateway URLs from being wrapped into the trust gateway accidentally.
- Rejected unsafe relay requests with invalid Host headers, unsupported HTTP methods, non-HTTP targets, or non-WhyKnot playback targets.
- Avoided stale localhost gateway cache entries by canonicalizing playback feedback back to first-party WhyKnot target URLs.
- Kept upstream manifest responses uncompressed while they are inspected so headers and body content stay consistent.
- Preserved third-party manifest URLs and data URIs during localization so external media references are not rewritten incorrectly.
- Added regression coverage for direct WhyKnot URLs, Popcorn proxy URLs, manifest localization, local-gateway canonicalization, cache eviction, target validation, and relay host validation.
