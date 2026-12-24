# AGENTS.md — Contributor & Coding Agent Guide

This file provides repository architecture, build/test commands, and invariants for human contributors and AI coding agents working on **PhoneBridge**.

## Repository Map

```text
phone-bridge/
├── Cargo.toml                 # Workspace root (opt-level=3, fat LTO, panic=abort, strip=true)
├── crates/
│   ├── pb-proto/              # Cross-platform PB01 wire protocol, AES-256-GCM/HKDF/PBKDF2 crypto, 64B SHM ABI
│   │   ├── src/lib.rs         # Channels, opcodes, ClientHello/ServerHello, Message, IncrementalFrameReader
│   │   ├── src/crypto.rs      # PBKDF2-60k, HKDF-SHA256, SessionCipher (nonce + anti-replay), ct_eq
│   │   ├── src/shm.rs         # 64-byte #[repr(C)] SharedStatus seqlock ABI
│   │   └── examples/bench.rs  # Reproducible crypto & framing benchmark suite
│   ├── pb-daemon/             # Windows headless daemon (phone-bridge-daemon.exe)
│   │   └── src/
│   │       ├── main.rs        # Single-instance mutex, EcoQoS, CLI (--quit, --send-file)
│   │       ├── transport.rs   # PB01 handshake, 4-channel PriorityQueue, LAN outbound dialer, file streams
│   │       ├── bluetooth.rs   # Pure Win32 AF_BTH RFCOMM transport (ws2_32 + bthprops.cpl)
│   │       ├── adb_watch.rs   # Zero-process ADB smartsocket watcher + 1-click USB provisioning
│   │       ├── clipboard.rs   # Event-driven Win32 clipboard listener (UTF-8, PNG/CF_DIB, CF_HDROP)
│   │       ├── local_api.rs   # Loopback HTTP API (:47821, X-PB-Token) + temp pairing APK server (:47822)
│   │       ├── shm_writer.rs  # Seqlock writer for Local\PhoneBridge.Status
│   │       ├── config.rs      # Atomic config.json, API token, RFC 6598 Tailscale detection
│   │       └── state.rs       # Shared DaemonState, LRU thumb cache, echo-suppression ring
│   └── pb-ui/                 # On-demand Windows native Win32/GDI desktop UI (PhoneBridge.exe)
│       └── src/
│           ├── main.rs        # Window loop, hit-testing, WM_DROPFILES, pairing QR modal
│           ├── render.rs      # 32-bit BGRA DIB renderer, rounded rects, thumbnails
│           └── ipc.rs         # Loopback HTTP client to pb-daemon
├── android/                   # Zero-dependency pure Java Android app (API 26-35)
│   ├── AndroidManifest.xml    # FGS specialUse, AccessibilityService, QS Tile, DUMP-protected ProvisionReceiver
│   └── src/com/phonebridge/app/
│       ├── CryptoProtocol.java       # Must remain bit-for-bit wire-compatible with crates/pb-proto
│       ├── PhoneBridgeService.java   # Multi-transport client/server, PriorityOutbox, 2GB file streaming
│       ├── ClipboardHelper.java      # Overlay + timestamp-gated clipboard sync
│       ├── ClipboardAccessibilityService.java
│       ├── PhotoStore.java           # MediaStore queries, album index, hardware thumbnails
│       └── MainActivity.java         # Programmatic dark-mode pairing & permission checklist UI
├── scripts/                   # Build, install, USB pairing, shell-menu & E2E scripts (PowerShell)
└── docs/                      # architecture.svg & BENCHMARK_REPORT.md
```

## Build, Verify & Benchmark Commands

Use `-j 2` on memory-constrained machines.

```powershell
# Format check
cargo fmt --all -- --check

# Lint all targets (including bench example and unit tests)
cargo clippy --workspace --all-targets -j 2 -- -D warnings

# Run all Rust unit tests
cargo test --workspace -j 2

# Build stripped fat-LTO release binaries
cargo build --release --workspace -j 2

# Run reproducible PB01 crypto & framing benchmark
cargo run --release -j 2 -p pb-proto --example bench

# Build 60.6 KB Android APK (requires Android SDK 35 + JDK 11+ + signing env vars)
$env:PB_KEYSTORE_PASS = "<your-keystore-password>"
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-apk.ps1
```

On Linux/macOS, `pb-proto` has zero Windows dependencies and can be checked independently:
```bash
cargo clippy -p pb-proto --all-targets -- -D warnings
cargo test -p pb-proto
cargo run --release -p pb-proto --example bench
```

## Critical Invariants (Do Not Break)

1. **Rust ↔ Java Protocol Parity**: Any change to wire framing, opcodes, KDF salts, HKDF info labels, or AEAD AAD in `crates/pb-proto` **must** be mirrored identically in `android/src/com/phonebridge/app/CryptoProtocol.java` and verified with round-trip tests.
2. **Zero-Dependency Android**: Do not introduce Gradle, AndroidX, or external JARs into `android/`. Keep the APK buildable directly via `aapt2` + `javac` + `d8`.
3. **No WebView / Heavy Runtime on Windows**: Keep `pb-daemon` and `pb-ui` pure Rust + `windows-sys`. Preserve EcoQoS and event-driven idle behavior (no polling loops that wake the CPU).
4. **64-Byte SHM ABI**: `pb_proto::shm::SharedStatus` must remain `#[repr(C)]` and exactly 64 bytes (`const _: () = assert!(size_of::<SharedStatus>() == 64)`).
5. **Security Hygiene**:
   - Never hardcode keystore passwords, local IP addresses, device serials, or user-specific paths in code or scripts.
   - Never relax `android:permission="android.permission.DUMP"` on `ProvisionReceiver` or constant-time token verification (`crypto::ct_eq`) on `local_api.rs`.
   - Always keep `rx_last_seq` updated strictly **after** AES-256-GCM authentication succeeds.
6. **Bounded Memory & Safe Shutdown**:
   - Keep `PhotoStream` backpressure bounded (`MAX_STREAM_QUEUED = 16`).
   - Close file handles before removing `.part` files on Windows (`drop(st)` before `remove_file`).
   - Preserve `IncrementalFrameReader` state across `TimedOut` / `WouldBlock` reads.
