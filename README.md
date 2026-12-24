<div align="center">

# PhoneBridge

**Ultra-light, local-only Android ↔ Windows bridge written in pure Rust and zero-dependency native Java.**

Replace bloated cloud phone-sync suites with a **1.30 MiB** EcoQoS Rust daemon, a **60.6 KiB** Android APK, **E2E AES-256-GCM** encryption, and **4-tier automatic transport failover** (USB · Firewall-Proof Wi-Fi · Tailscale · Bluetooth RFCOMM).

[![CI](https://github.com/wndi1130-dot/phone-bridge/actions/workflows/ci.yml/badge.svg)](https://github.com/wndi1130-dot/phone-bridge/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-Pure%20Win32-orange?logo=rust)
![Android APK](https://img.shields.io/badge/Android%20APK-60.6%20KiB%20Zero--Dep-3DDC84?logo=android&logoColor=white)
![Crypto](https://img.shields.io/badge/E2E-AES--256--GCM%20%2B%20HKDF--SHA256-4cd68a)
![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)

[한국어 문서 (README.ko.md)](README.ko.md) · [Architecture](#architecture) · [Benchmarks](docs/BENCHMARK_REPORT.md) · [Security](SECURITY.md) · [Design Decisions](DECISIONS.md)

</div>

---

## Highlights at a Glance

| Metric | Measured Value | Engineering Note |
|---|---:|---|
| **Windows Daemon (`phone-bridge-daemon.exe`)** | **1.30 MiB** (`1,364,992 B`) | Pure Rust + `windows-sys`, fat LTO, stripped, Windows EcoQoS |
| **Desktop Gallery UI (`PhoneBridge.exe`)** | **1.03 MiB** (`1,083,904 B`) | Native Win32 GDI/DWM dark UI · **0 MB RAM when closed** · < 50 ms launch |
| **Android Companion (`PhoneBridge.apk`)** | **60.6 KiB** (`62,066 B`) | Pure Java 11 against `android.jar` (API 26–35) · **0 third-party dependencies** |
| **Daemon Idle Footprint** | **~4.6 MB RAM · 0.00% CPU** | Event-driven `AddClipboardFormatListener` + blocking sockets + working-set trim |
| **AES-256-GCM Throughput (64 KiB)** | **1,024.5 MiB/s** seal · **1,738.8 MiB/s** open | Single-thread Rust (`pb-proto`), 96-bit nonce + monotonic anti-replay AAD |
| **Paired Handshake Latency** | **2.48 µs** (403K handshakes/s) | Wire codec + bidirectional HMAC-SHA256 + HKDF-SHA256 key derivation |
| **Transport Failover** | **4 Automatic Tiers** | USB `adb reverse` → Outbound Public Wi-Fi → Tailscale → Win32 Bluetooth RFCOMM |
| **Cloud / Telemetry / Accounts** | **Zero** | 100% direct local device-to-device traffic |

---

## Features

### Real-Time Bidirectional Clipboard (Text & Images)
- **UTF-8 text, CJK, emoji, large text blocks, and PNG / `CF_DIB` images** synced instantaneously in both directions.
- **Zero echo loops**: SHA-256 content ring buffer suppresses ping-pong loops on both PC and Android.
- **Android 10–16 background copy detection**: Combines `ClipboardAccessibilityService` (explicit copy actions only), a 1×1 overlay reader gated by `getPrimaryClipDescription().getTimestamp()` (eliminating spurious Android *"pasted from clipboard"* system toasts), Quick Settings tile, and `PROCESS_TEXT` fallback.

### Live Phone Photo Gallery & One-Click Copy
- Browse Android `MediaStore` albums directly from `PhoneBridge.exe` with hardware-decoded JPEG thumbnails, LRU cache, and live `ContentObserver` push updates when you snap a new photo.
- **Multi-select save** to `%USERPROFILE%\Pictures\PhoneBridge\` with end-to-end **SHA-256 verification**.
- **One-click clipboard copy**: Copy single photos as `CF_DIB`+`PNG` image or multi-select batches as `CF_HDROP` files to paste (`Ctrl+V`) directly into chat apps, slides, or browsers.

### Bidirectional File Transfer (Up to 2 GB, 1 MiB Backpressure Cap)
- **Phone → PC**: Android Share Sheet & Direct Share (*Send to Laptop*, `*/*`, multi-file + text/URL). Auto-sorts photos to `Pictures\PhoneBridge` and general files to `Downloads\PhoneBridge` with clickable silent Windows notifications.
- **PC → Phone** (4 entry points):
  1. Drag-and-drop onto `PhoneBridge.exe` (`WM_DROPFILES`)
  2. `[Send Files]` picker inside `PhoneBridge.exe`
  3. Windows Explorer right-click → **Send To** / context menu (`scripts/register-shell-menu.ps1`)
  4. CLI: `phone-bridge-daemon.exe --send-file <file1> [file2 ...]`
  - Auto-sorts into Android `Pictures/PhoneBridge` (Gallery) or `Download/PhoneBridge` (My Files) with SHA-256 ACK verification.

### 64-Byte Lock-Free Shared Memory Status ABI
- Exposes live daemon state (`connected`, `transport`, `rtt_ms`, `battery_pct`, transfer counters) via a **64-byte cache-line aligned seqlock** at `Local\PhoneBridge.Status` ([`crates/pb-proto/src/shm.rs`](crates/pb-proto/src/shm.rs)), allowing external taskbar/status widgets to poll connection health in sub-microsecond time without IPC wakeups.

---

## Architecture

![PhoneBridge System Architecture](docs/architecture.svg)

### 4-Tier Automatic Transport Failover

PhoneBridge continuously selects the fastest available link and automatically upgrades back whenever a faster transport returns (while refusing to downgrade a live higher-priority session):

| Priority | Transport | Mechanism | Why It Matters |
|---:|---|---|---|
| **3 (Highest)** | **USB (`adb reverse`)** | Zero-process ADB smartsocket (`127.0.0.1:5037`, `host:track-devices`) → loopback `127.0.0.1:47820` | Sub-millisecond RTT, max throughput, works on air-gapped networks |
| **2** | **Firewall-Proof Wi-Fi LAN** | PC sends signed outbound UDP `PBSCAN1` probe → opens **outbound** TCP to phone `:47823` | Works on Public Wi-Fi (cafes, universities, hotels) with **zero Windows Firewall admin prompts** |
| **2** | **Tailscale Mesh** | Direct TCP `:47820` over RFC 6598 CGNAT overlay interfaces | Seamless cross-subnet & remote work fallback |
| **1 (Fallback)** | **Bluetooth RFCOMM** | Pure Win32 `AF_BTH` (`ws2_32.dll` + `bthprops.cpl`) + `IncrementalFrameReader` | Keeps clipboard & files working when phone is on 5G cellular/VPN and laptop is on Wi-Fi |

---

## Benchmarks (Measured)

Single-threaded release build (`cargo run --release -j 2 -p pb-proto --example bench`) on Intel Core Ultra 5 225H, Windows 11. Full methodology and raw output in [`docs/BENCHMARK_REPORT.md`](docs/BENCHMARK_REPORT.md).

| Benchmark | Latency | Throughput |
|---|---:|---:|
| **AES-256-GCM `seal` (1 KiB / 64 KiB / 1 MiB)** | 0.81 µs / 61.01 µs / 1.17 ms | **1,210 / 1,025 / 851 MiB/s** |
| **AES-256-GCM `open` (1 KiB / 64 KiB / 1 MiB)** | 0.69 µs / 35.94 µs / 0.90 ms | **1,420 / 1,739 / 1,110 MiB/s** |
| **PBKDF2-HMAC-SHA256 Pairing KDF (60,000 rounds)** | **9.03 ms** median | Deliberate offline brute-force hardening |
| **HKDF-SHA256 `SessionCipher::derive`** | **0.67 µs** | **1.49M ops/s** |
| **Full Paired Handshake (Client + Server)** | **2.48 µs** | **403K handshakes/s** |
| **Wire Frame + Codec (128 B clipboard)** | **0.111 µs/frame** | **8.97M frames/s** |
| **`IncrementalFrameReader` (64 KiB / 4 KiB reads)** | **4.32 µs/frame** | **14,478 MiB/s** |

---

## Quick Start & Build from Source

### Prerequisites
- **Windows 10/11 (x86_64)** with [Rust toolchain](https://rustup.rs/) (`stable`)
- **For building the Android APK**: JDK 11+ (`JAVA_HOME`) and Android SDK Platform 35 + Build Tools 35 (`ANDROID_HOME` or `%LOCALAPPDATA%\Android\Sdk`) — **no Gradle or Android Studio required**
- **For 1-click USB provisioning**: Android SDK `platform-tools` (`adb.exe`)

### 1. Build Windows Binaries (Rust)
```powershell
cargo build --release --workspace -j 2
```
Outputs `target\release\phone-bridge-daemon.exe` (~1.30 MiB) and `target\release\PhoneBridge.exe` (~1.03 MiB).

### 2. Build the 60.6 KiB Android APK (Zero-Dependency)
`powershell -NoProfile -ExecutionPolicy Bypass -File …` applies to that command window only; it does not change the execution policy of the PC.

Set a signing keystore password (created once in `%LOCALAPPDATA%\PhoneBridge\phonebridge-release.jks` so future updates preserve Android permissions):
```powershell
$env:PB_KEYSTORE_PASS = "<choose-a-strong-local-keystore-password>"
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-apk.ps1
```
Output: `dist\PhoneBridge.apk` (~60.6 KiB).

### 3. Install & Start on Windows
```powershell
# Installs to %LOCALAPPDATA%\PhoneBridge, registers HKCU login autostart, creates Desktop shortcut, starts daemon
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install.ps1

# Optional: register Windows Explorer "Send To" and file right-click context menu (HKCU only, no admin)
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\register-shell-menu.ps1
```

### 4. Pair Your Android Phone (15 Seconds)

**Option A — 1-Click USB Setup (Recommended)**
1. Enable **USB Debugging** on Android and plug into your PC.
2. Open **PhoneBridge** → **[+ Pair Phone]** → click **USB Auto-Install & Pair**, or run:
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\PhoneBridge\pair-usb.ps1"
   ```
3. Installs `PhoneBridge.apk`, grants runtime + overlay + battery-exemption + accessibility permissions, provisions a 256-bit secret over `DUMP`-protected ADB broadcast, and connects immediately. Unplug USB anytime to switch seamlessly to Wi-Fi, Tailscale, or Bluetooth.

**Option B — Wireless Wi-Fi Pairing**
1. Open **PhoneBridge** → **[+ Pair Phone]** to open a 5-minute pairing session (6-digit code, QR payload, and temporary APK download URL `http://<PC-IP>:47822/PhoneBridge.apk`).
2. Install the APK on Android, enter your PC LAN IP and the 6-digit code, and grant the permissions shown in the checklist.

---

## Verification & Testing

```powershell
# Formatting, strict Clippy lints, and Rust unit tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -j 2 -- -D warnings
cargo test --workspace -j 2

# Reproducible PB01 crypto & framing benchmark
cargo run --release -j 2 -p pb-proto --example bench

# Live end-to-end test suite against a connected Android phone
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\e2e-test.ps1
```

---

## Documentation

- [`README.ko.md`](README.ko.md) — Full Korean documentation
- [`docs/BENCHMARK_REPORT.md`](docs/BENCHMARK_REPORT.md) — Detailed measured benchmarks & binary breakdown
- [`SECURITY.md`](SECURITY.md) — PB01 cryptographic specification, anti-replay guarantees, and threat model
- [`DECISIONS.md`](DECISIONS.md) — Architecture Decision Records (why zero-dep Java, why pure Win32 Rust, why outbound Wi-Fi)
- [`AGENTS.md`](AGENTS.md) — Repository map and invariants for contributors and coding agents

---

## License

MIT License — Copyright (c) 2026 Seokhwan An. See [`LICENSE`](LICENSE).
