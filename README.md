<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/brand/hero-dark.svg">
  <img src=".github/brand/hero-light.svg" alt="PhoneBridge. Your phone and PC, linked with no cloud. A phone and a PC monitor side by side, with one amber sheet of paper crossing straight from one to the other and nothing in between." width="100%">
</picture>

# PhoneBridge

[![CI](https://github.com/wndi1130-dot/phone-bridge/actions/workflows/ci.yml/badge.svg)](https://github.com/wndi1130-dot/phone-bridge/actions/workflows/ci.yml)

I built PhoneBridge to link an Android phone and a Windows PC directly, with no account and no cloud relay in the middle. Copy text or an image on one side and paste it on the other. From the PC you can browse the phone's photos and save the ones you want, and files go either way. Everything is encrypted with AES-256-GCM and travels over whichever link is available: USB, Wi-Fi, Tailscale or Bluetooth.

[Features and architecture](docs/features.md) · [Benchmarks](docs/BENCHMARK_REPORT.md) · [Security](SECURITY.md) · [Design decisions](DECISIONS.md) · [한국어](README.ko.md)

## What you get

| | |
|---|---|
| Clipboard | Text and images both ways, with a hash check that stops copy loops |
| Photos | Browse phone albums on the PC, save several at once, or copy one straight to the clipboard |
| Files | Phone to PC from the Android share sheet; PC to phone by drag and drop, the Explorer menu or `--send-file`. Up to 2 GiB per file |
| Links | USB (`adb reverse`), then Wi-Fi or Tailscale, then Bluetooth. It moves back up when a faster link returns |
| Size | 1.30 MiB Windows daemon, 1.03 MiB gallery app, 60.6 KiB Android APK with no third-party libraries |
| Cloud, accounts, telemetry | None |

Measured on an Intel Core Ultra 5 225H with Windows 11, one thread: encrypting 64 KiB chunks runs at 1,024.5 MiB/s, and a full reconnect handshake takes 2.48 µs. Setup and raw output are in [docs/BENCHMARK_REPORT.md](docs/BENCHMARK_REPORT.md).

## Getting started

You need Windows 10 or 11 (x86_64) and a stable [Rust toolchain](https://rustup.rs/). To build the APK you also need JDK 11+ and Android SDK Platform 35 with Build Tools 35 (no Gradle or Android Studio). USB pairing needs `adb.exe` from Android SDK `platform-tools`.

Build the two Windows programs:

```powershell
cargo build --release --workspace -j 2
```

Build the Android app. The password protects a signing key created once in `%LOCALAPPDATA%\PhoneBridge\phonebridge-release.jks`, so later updates keep their Android permissions:

```powershell
$env:PB_KEYSTORE_PASS = "<choose-a-strong-local-keystore-password>"
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-apk.ps1
```

Install on Windows. This copies the programs to `%LOCALAPPDATA%\PhoneBridge`, starts the daemon at login and adds a Desktop shortcut. The second line is optional and adds an Explorer "Send To" entry (current user only, no admin):

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\register-shell-menu.ps1
```

`-ExecutionPolicy Bypass` applies to that one run only; it does not change the execution policy of the PC.

Pair the phone. Turn on USB debugging, plug the phone in, open PhoneBridge and click **[+ 새 폰 연결]** (add a new phone), then **[USB로 앱 설치 + 자동 연결 시작]** (install the app over USB and pair). The buttons are in Korean. Or run this instead:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\PhoneBridge\pair-usb.ps1"
```

It installs the APK, grants its permissions and hands the phone a 256-bit secret, and after that you can unplug the cable. Without a cable, click **[+ 새 폰 연결]** alone. For 5 minutes it shows a 6-digit code and a QR code, and serves the APK at `http://<PC-IP>:47822/PhoneBridge.apk`.

## How it works

```mermaid
flowchart LR
  P[Android app] -- "USB / Wi-Fi / Tailscale / Bluetooth" --> D[phone-bridge-daemon.exe]
  D --> C[Windows clipboard]
  D --> F[Pictures and Downloads]
  U[PhoneBridge.exe] -- "loopback API" --> D
```

The daemon runs in the background and keeps one encrypted session with the phone. It picks the best link: USB first, then Wi-Fi or Tailscale, then Bluetooth. On Wi-Fi the PC makes the outbound connection, so public networks work without a Windows Firewall prompt. The gallery app talks to the daemon over a token-protected API on `127.0.0.1` and can be closed when you do not need it.

## Limits

- Windows 10/11 on x86_64 only. The Android app targets API 26 to 35 (Android 8 and later).
- Each PC pairs with one active phone at a time; other devices are refused during the handshake.
- Pairing uses a shared 256-bit secret, not a fresh key exchange per session, so there is no forward secrecy if that secret leaks. Re-pairing replaces it.
- Anyone who can read the 6-digit code during the 5-minute pairing window can pair. On an untrusted network, pair over USB instead of downloading the APK over HTTP.
- Any program running as the same Windows user can read the pairing config and API token. See the threat model in [SECURITY.md](SECURITY.md).
- The benchmark numbers come from one machine and do not include network time.

## Learn more

- [docs/features.md](docs/features.md): full feature list, transport table, architecture diagram and test commands
- [docs/BENCHMARK_REPORT.md](docs/BENCHMARK_REPORT.md): measured benchmarks and binary sizes
- [SECURITY.md](SECURITY.md): PB01 crypto specification, anti-replay, threat model and how to report a vulnerability
- [DECISIONS.md](DECISIONS.md): architecture decision records
- [AGENTS.md](AGENTS.md): repository map and invariants for contributors and coding agents

## License

MIT. Copyright (c) 2026 Seokhwan An. See [LICENSE](LICENSE).

<sub>Made by [Gwijebi](https://wndi1130-dot.github.io/).</sub>
