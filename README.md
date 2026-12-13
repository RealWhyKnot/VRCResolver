<p align="center">
  <img src=".github/assets/banner.png" alt="VRCResolver" width="100%">
</p>

<p align="center">
  <a href="https://github.com/RealWhyKnot/VRCResolver/releases/latest"><img src=".github/assets/download.svg" alt="Download VRCResolver"></a>
  <a href="https://vrcresolver.com"><img src=".github/assets/website.svg" alt="VRCResolver website"></a>
  <a href="#install"><img src=".github/assets/setup.svg" alt="Setup instructions"></a>
</p>

<p align="center">
  <a href="https://github.com/RealWhyKnot/VRCResolver/releases/latest"><img alt="Latest release" src="https://img.shields.io/github/v/release/RealWhyKnot/VRCResolver?label=&amp;style=flat&amp;labelColor=30223e&amp;color=924056"></a>
  <a href="https://github.com/RealWhyKnot/VRCResolver/releases"><img alt="Downloads" src="https://img.shields.io/github/downloads/RealWhyKnot/VRCResolver/total?label=downloads&amp;style=flat&amp;labelColor=30223e&amp;color=28665e"></a>
  <a href="https://vrcresolver.com"><img alt="vrcresolver.com status" src="https://img.shields.io/website?url=https%3A%2F%2Fvrcresolver.com&amp;label=site&amp;up_message=online&amp;down_message=offline&amp;style=flat&amp;labelColor=30223e&amp;up_color=16705a&amp;down_color=af2842"></a>
</p>

VRCResolver helps videos in VRChat load faster, play at higher quality, and fail less often. It used to be called WKVRCProxy.

It runs on **64-bit Windows 10 and 11**, **Linux with Steam Proton**, and **Steam Deck**.

It doesn't bypass DRM, host videos, or sign in to YouTube.

## How it works

1. VRCResolver backs up VRChat's `Tools/yt-dlp.exe` as `yt-dlp-og.exe` and installs a lightweight wrapper in its place.
2. When you paste a video link in VRChat, the wrapper forwards it to `vrcresolver.exe` running locally.
3. `vrcresolver.exe` resolves the stream through [vrcresolver.com](https://vrcresolver.com) and serves it via `localhost.youtube.com` (a domain VRChat's AVPro player trusts in public worlds).
4. If the server can't resolve the link, it falls back to resolving YouTube locally on your PC, and if that fails too, it runs `yt-dlp-og.exe` like normal.

WhyKnot runs `vrcresolver.com`. The server code is private, so you can't host it yourself.

## Install

### Windows

1. Launch VRChat at least once so `Tools/yt-dlp.exe` exists for backup.
2. Download `vrcresolver-v*.zip` from the [latest release](https://github.com/RealWhyKnot/VRCResolver/releases/latest) and extract it anywhere outside `Program Files`.
3. Run `vrcresolver.exe` and accept the one-time setup prompts (adds `127.0.0.1 localhost.youtube.com` to your hosts file and installs a local certificate for public-world playback).
4. Wait for `Ready.` in the console, then launch VRChat.

### Linux and Steam Deck (Steam Proton)

1. Launch VRChat through Steam Proton at least once so its `Tools/yt-dlp.exe` exists inside the Proton prefix.
2. Download `vrcresolver-linux-x86_64-v*.zip` from the [latest release](https://github.com/RealWhyKnot/VRCResolver/releases/latest) and extract it into its own folder.
3. Run `./vrcresolver` in a terminal and accept the one-time setup prompts (adds `127.0.0.1 localhost.youtube.com` to `/etc/hosts` and installs a local certificate via `pkexec` or `sudo`). If Steam is in an unusual path, set `VRCRESOLVER_VRC_TOOLS_DIR` to VRChat's `Tools` directory.
4. Wait for `Ready.` in the console, then launch VRChat. On Linux, pass `--enable-avpro-in-proton` in VRChat's Steam launch options if you want AVPro playback.

Keep VRCResolver running while you play. On startup it checks for updates and lets you know when a new version is ready; you can also type `update` in the console (`update beta` or `update stable` to switch channels), or `help` for all commands.

## Uninstall

> [!WARNING]
> The uninstaller runs immediately without asking for confirmation. It removes the local app data and install files.

Run `vrcresolver.Uninstaller.exe` on Windows or `./vrcresolver-uninstaller` on Linux. It closes VRCResolver, restores `yt-dlp.exe`, and removes the hosts entry and local certificate.

The local data folders are `%USERPROFILE%\AppData\LocalLow\vrcresolver\` on Windows and `~/.local/share/vrcresolver/` on Linux.

## Troubleshooting

Find the video’s status in the console.

| Status | What happened |
| --- | --- |
| `Playing` (green) | VRCResolver found a stream for VRChat. |
| `Skipped` (yellow) | VRCResolver skipped the link. The message tells you if VRChat will try it directly. |
| `Stalled` (yellow) | Playback stalled. The same line gives the reason. |
| `Problem` (yellow) | A playback request ran into trouble. Check the message beside it. |
| `Failed` (red) | The video couldn't play. |

If a video still won't play, try these steps.

1. Confirm `vrcresolver.exe` is open and shows `Ready.`.
2. If you skipped the setup prompts or public-world videos won't load, type `repair` in the console to rerun setup.
3. Read the reason next to `Skipped`, `Stalled`, `Problem`, or `Failed`.
4. For a clean reinstall, run `vrcresolver.Uninstaller.exe`, open VRChat once, then extract a fresh copy and run `vrcresolver.exe`.

Client logs live in `%USERPROFILE%\AppData\LocalLow\vrcresolver\logs\` on Windows and `~/.local/share/vrcresolver/logs/` on Linux. Include the lines for the failing video when reporting a bug.

## Building

<a href="https://github.com/RealWhyKnot/VRCResolver/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/RealWhyKnot/VRCResolver/ci.yml?branch=main&amp;label=build&amp;style=flat&amp;labelColor=30223e"></a>

On Windows (64-bit Windows 10/11, stable Rust, Visual Studio C++ build tools, PowerShell 5.1+, Git):

```powershell
git clone https://github.com/RealWhyKnot/VRCResolver.git
cd VRCResolver
powershell -ExecutionPolicy Bypass -File build.ps1
```

Outputs go to `dist\`.

On Linux (x86_64, stable Rust, Python 3, Git; pass `--ytdlp-exe` or install `x86_64-w64-mingw32-gcc` + the `x86_64-pc-windows-gnu` Rust target to bundle `tools/yt-dlp.exe` for Proton):

```bash
git clone https://github.com/RealWhyKnot/VRCResolver.git
cd VRCResolver
python3 build_linux.py
```

Outputs go to `dist-linux/`. See [CONTRIBUTING.md](CONTRIBUTING.md) for checks and PR rules.

## Privacy, terms, and support

[Changelog](CHANGELOG.md) · [Report a bug](https://github.com/RealWhyKnot/VRCResolver/issues/new) · [Security](.github/SECURITY.md)

Pasted links, player type, and max video height go to `vrcresolver.com` (which sees your IP and standard request metadata and keeps encrypted logs for 30 days, with no accounts, cookies, or analytics). Optional error and playback reports are off by default; VRCResolver asks once on first run, and you can toggle them anytime with `reports on` or `reports off`. Local YouTube fallbacks contact YouTube directly from your IP, and client logs stay on your PC. Full details are in [PRIVACY.md](PRIVACY.md) and [TERMS.md](TERMS.md).

Please follow the [code of conduct](CODE_OF_CONDUCT.md).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
