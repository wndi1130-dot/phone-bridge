# Architecture Decision Records (ADR)

This document records the core engineering decisions that shape PhoneBridge's footprint, latency, reliability, and zero-cloud security posture.

---

## ADR-001: Zero-Dependency Native Java APK (`aapt2` + `javac` + `d8`) Instead of Flutter / React Native / Gradle

- **Status**: Accepted
- **Context**: An Android companion app for clipboard sync, MediaStore photo browsing, Share Sheet upload, and multi-transport networking stays resident as a Foreground Service all day. Modern cross-platform frameworks (Flutter, React Native) and even standard AndroidX/Kotlin/Jetpack Compose builds bundle megabytes of runtime engines, Skia/Impeller binaries, OkHttp, and reflection metadata — producing 15–60 MB APKs and elevated background RAM/PSS pressure that makes Android's LMK (Low Memory Killer) more aggressive.
- **Decision**: Write the entire Android client in **pure Java 11 against the Android platform SDK (`android.jar`, API 26–35)** with **zero third-party JAR/AAR dependencies** and compile it directly with Android SDK CLI tools (`aapt2` → `javac` → `d8` → `zipalign` → `apksigner`) via `scripts/build-apk.ps1`.
  - Cryptography uses built-in `javax.crypto` (`AES/GCM/NoPadding`, `HmacSHA256`) and `java.security.MessageDigest`.
  - JSON payloads use Android's built-in `org.json`.
  - UI in `MainActivity.java` is built programmatically with standard `android.widget.*` views and `GradientDrawable` cards.
- **Consequences**:
  - **60.6 KB (62,066 bytes)** signed release APK — fast enough to sideload over USB or temporary HTTP in well under a second.
  - Near-zero dependency supply-chain surface and sub-second clean rebuilds without a Gradle daemon.
  - Trade-off: Android UI stays deliberately utilitarian (status, pairing, permissions checklist) because the rich gallery experience lives on the Windows desktop.

---

## ADR-002: Pure Rust + Native Win32 (`windows-sys`) Instead of Electron / Tauri / WinUI

- **Status**: Accepted
- **Context**: Always-on phone-sync tools like Microsoft Phone Link or Electron-based utilities routinely consume 150–400+ MB of RAM, spawn multiple WebView2/Chromium renderer processes, and keep background threads waking the CPU. On a laptop running local dev toolchains, browsers, and VMs, an always-on clipboard daemon must be effectively invisible.
- **Decision**: Split the Windows side into two tiny native Rust binaries linked directly against Win32 APIs via `windows-sys` (no WebView2, no Chromium, no .NET runtime):
  1. **`phone-bridge-daemon.exe`**: Headless background daemon compiled with `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`.
     - Opts into **Windows EcoQoS** (`PROCESS_POWER_THROTTLING_EXECUTION_SPEED`) so idle work runs on efficiency cores.
     - Uses event-driven Win32 `AddClipboardFormatListener` (`WM_CLIPBOARDUPDATE`) and blocking sockets — **0.00% idle CPU** with no polling timers.
     - Trims working set periodically (`SetProcessWorkingSetSize`) so steady-state private RAM stays around **~4.6 MB**.
  2. **`PhoneBridge.exe`**: On-demand Win32 GDI / DWM dark-mode desktop gallery & pairing window.
     - Consumes **0 MB RAM when closed** and launches in **< 50 ms** on demand.
     - Renders thumbnails and QR codes directly into a top-down 32-bit BGRA DIB section (`render.rs`) with Per-Monitor V2 DPI awareness.
- **Consequences**:
  - Single-digit megabyte disk footprint (daemon + UI binaries combined ~2.3 MB) and ~4.6 MB idle RAM.
  - Zero installer runtime prerequisites on Windows 10/11.
  - Trade-off: Custom Win32 GDI rendering requires maintaining explicit hit-testing and layout math in `pb-ui`.

---

## ADR-003: Firewall-Proof Outbound Wi-Fi Design (`TCP 47823`) & 4-Tier Auto-Failover

- **Status**: Accepted
- **Context**: Standard local sync tools open an inbound TCP listener on Windows and expect the phone to connect. When a laptop joins a coffee-shop, university, or hotel network, Windows automatically assigns the **Public network profile**, which silently drops all unsolicited inbound TCP/UDP connections unless the user grants administrator UAC privileges to modify Windows Defender Firewall rules. Furthermore, users frequently keep their phone on 5G cellular + VPN while their laptop is on Wi-Fi.
- **Decision**: Implement a **4-tier priority transport fabric** with automatic failover and seamless upgrade:
  1. **Priority 3 — USB (`adb reverse tcp:47820`)**: Zero-process ADB smartsocket watcher (`127.0.0.1:5037`, `host:track-devices`) sets up loopback forwarding the moment USB debugging connects. Sub-millisecond RTT and zero firewall friction.
  2. **Priority 2 — Firewall-Proof Outbound Wi-Fi (`PBSCAN1` → `TCP 47823`)**: In addition to the classic phone-to-PC listener (`47820`), the **Windows daemon initiates outbound** signed UDP probes (`PBSCAN1`) and opens an **outbound TCP connection** to the phone's LAN listener (`47823`, offset `+3` to avoid colliding with `adb reverse` on `47820`). Because Windows Defender Firewall permits outbound connections by default on Public networks, wireless sync works on public Wi-Fi with **zero admin UAC prompts**.
  3. **Priority 2 — Tailscale Overlay Mesh (RFC 6598 CGNAT)**: Direct encrypted tunnel over Tailscale interfaces when PC and phone are on different subnets.
  4. **Priority 1 — Pure Win32 Bluetooth RFCOMM (`AF_BTH`)**: Dynamically loads system `bthprops.cpl` and binds `ws2_32.dll` `AF_BTH` sockets with zero extra crates. Activates automatically when USB and Wi-Fi are unavailable (e.g., phone on 5G + laptop on Wi-Fi) and automatically upgrades back to USB or Wi-Fi whenever a higher-priority link appears.
- **Consequences**:
  - Works out-of-the-box without administrator privileges across office, home, public Wi-Fi, and 5G tethering/cellular setups.
  - `transport_priority()` refuses to downgrade an active USB or Wi-Fi session to Bluetooth while the higher-priority peer is still alive.

---

## ADR-004: 64-Byte Cache-Line Lock-Free Shared Memory (`Local\PhoneBridge.Status`)

- **Status**: Accepted
- **Context**: External status monitors (such as custom taskbar widgets or desktop status bars) need live connection state, transport type, RTT, battery percentage, and transfer counters without polling localhost HTTP or waking up the daemon every second.
- **Decision**: Export daemon status through a **64-byte (`#[repr(C)]`, single x86-64 cache line) Windows file mapping** (`Local\PhoneBridge.Status`) synchronized with a **seqlock** (`seq`: odd while writing, even when consistent) and monotonic boot timestamps (`GetTickCount64`).
- **Consequences**:
  - Readers take a consistent snapshot in sub-microsecond time without acquiring OS mutexes or sending IPC packets.
  - Compile-time size assertion (`assert!(size_of::<SharedStatus>() == 64)`) guards ABI stability in `pb-proto::shm`.

---

## ADR-005: 4-Channel Priority Multiplexer, 1 MiB Backpressure & `IncrementalFrameReader`

- **Status**: Accepted
- **Context**: Transferring a 2 GB video or batch of high-resolution photos over the same encrypted connection as real-time clipboard updates creates two hazards: (1) head-of-line blocking where clipboard text waits seconds behind queued file chunks, and (2) unbounded memory growth or stream desynchronization when slow transports (especially Bluetooth RFCOMM) hit partial reads and socket read timeouts.
- **Decision**:
  - Multiplex all traffic over **4 strict priority channels** (`Control = 0 > Clipboard = 1 > PhotoRpc = 2 > PhotoStream = 3`) in both Rust (`PriorityQueue`) and Java (`PriorityOutbox`).
  - Bound `PhotoStream` queue depth to **16 frames (64 KiB chunks = 1 MiB peak RAM cap)** via condvar backpressure, keeping daemon RAM flat even on multi-gigabyte transfers.
  - Partition `req_id` spaces by parity (even IDs for PC, odd IDs for Android) so concurrent bidirectional RPCs never collide.
  - Read encrypted wire frames via `IncrementalFrameReader`, preserving partial header/payload progress across `TimedOut` / `WouldBlock` interruptions so slow RFCOMM links never lose framing alignment.
- **Consequences**:
  - Clipboard sync stays responsive during bulk transfers, RAM remains bounded, and Bluetooth streams recover cleanly across read timeouts.
