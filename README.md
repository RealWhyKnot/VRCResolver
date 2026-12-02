<p align="center">
  <img src=".github/assets/banner.png" alt="VRCResolver" width="100%">
</p>

<p align="center">
  <a href="https://github.com/RealWhyKnot/VRCResolver/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/RealWhyKnot/VRCResolver/ci.yml?branch=main&label=ci&style=flat-square&labelColor=0c2830"></a>
  <a href="https://github.com/RealWhyKnot/VRCResolver/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/RealWhyKnot/VRCResolver?label=release&style=flat-square&labelColor=0c2830&color=33e0ff"></a>
  <a href="https://github.com/RealWhyKnot/VRCResolver/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/RealWhyKnot/VRCResolver/total?label=downloads&style=flat-square&labelColor=0c2830&color=33e0ff"></a>
  <a href="https://vrcresolver.com"><img alt="vrcresolver.com status" src="https://img.shields.io/website?url=https%3A%2F%2Fvrcresolver.com&label=vrcresolver.com&up_message=online&down_message=offline&style=flat-square&labelColor=0c2830"></a>
  <img alt="Windows 10 and 11, 64-bit" src="https://img.shields.io/badge/windows-10%20%7C%2011%20x64-33e0ff?style=flat-square&labelColor=0c2830">
  <a href="LICENSE"><img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-33e0ff?style=flat-square&labelColor=0c2830"></a>
</p>

<p align="center">
  <a href="https://github.com/RealWhyKnot/VRCResolver/releases/latest">Download</a> ·
  <a href="https://vrcresolver.com">Website</a> ·
  <a href="https://github.com/RealWhyKnot/VRCResolver/issues/new">Report a bug</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href=".github/SECURITY.md">Security</a>
</p>

Makes VRChat in-world videos load faster, fail less, and pull higher quality streams. Alpha software for 64-bit Windows 10 and 11 (formerly WKVRCProxy).

VRCResolver doesn't bypass DRM, host video content, or sign into YouTube.

## How it works

1. VRCResolver backs up VRChat's `Tools/yt-dlp.exe` as `yt-dlp-og.exe` and installs a lightweight wrapper in its place.
2. When you paste a video link in VRChat, the wrapper forwards it to `vrcresolver.exe` running locally.
3. `vrcresolver.exe` resolves the stream through [vrcresolver.com](https://vrcresolver.com) and serves it via `localhost.youtube.com` (a domain VRChat's AVPro player trusts in public worlds).
4. If the server can't resolve the link, it falls back to resolving YouTube locally on your PC, and if that fails too, it runs `yt-dlp-og.exe` like normal.

`vrcresolver.com` is hosted by WhyKnot; the server code is private and can't be self-hosted.

## Install

1. Launch VRChat at least once so `Tools/yt-dlp.exe` exists for backup.
2. Download `vrcresolver-*.zip` from the [latest release](https://github.com/RealWhyKnot/VRCResolver/releases/latest) and extract it anywhere outside `Program Files`.
3. Run `vrcresolver.exe` and accept the one-time UAC prompt (adds `127.0.0.1 localhost.youtube.com` to your hosts file for public-world playback).
4. Wait for `Ready.` in the console, then launch VRChat.

Keep `vrcresolver.exe` running while you play. Type `update` in the console when a new version is announced.

## Uninstall

Run `vrcresolver.Uninstaller.exe`. Note that it runs immediately without asking for confirmation: it restores `yt-dlp.exe`, removes the hosts entry, and deletes `%USERPROFILE%\AppData\LocalLow\vrcresolver\`.

## Troubleshooting

Each video prints a status line:
- `Playing` (green): handled by VRCResolver
- `Skipped` (yellow): handed off to VRChat's stock `yt-dlp` (with reason)
- `Failed` (red): neither worked

If videos won't play:
1. Confirm `vrcresolver.exe` is open and shows `Ready.`.
2. If you skipped the UAC prompt, type `repair` in the console to add the hosts entry.
3. Check the reason on any `Skipped` or `Failed` line.
4. For a clean reinstall, run `vrcresolver.Uninstaller.exe`, open VRChat once, then extract a fresh copy and run `vrcresolver.exe`.

Client logs live in `%USERPROFILE%\AppData\LocalLow\vrcresolver\logs\`. Include the lines for the failing video when reporting a bug.

## Building

Requires 64-bit Windows 10/11, stable Rust, Visual Studio C++ build tools, PowerShell 5.1+, and Git.

```powershell
git clone https://github.com/RealWhyKnot/VRCResolver.git
cd VRCResolver
powershell -ExecutionPolicy Bypass -File build.ps1
```

Outputs go to `dist\`. See [CONTRIBUTING.md](CONTRIBUTING.md) for checks and PR rules.

## Privacy, terms, and support

Pasted links, player type, and max video height go to `vrcresolver.com` (which sees your IP and standard request metadata and keeps encrypted logs for 30 days, with no accounts, cookies, or analytics). Local YouTube fallbacks contact YouTube directly from your IP; client logs stay on your PC. Full terms are in [PRIVACY.md](PRIVACY.md) and [TERMS.md](TERMS.md).

Report bugs in [Issues](https://github.com/RealWhyKnot/VRCResolver/issues/new), security issues via [SECURITY.md](.github/SECURITY.md), and follow [CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
