# PhoneBridge Benchmark Report

All cryptographic, framing, and binary footprint measurements below were collected directly on real hardware using the reproducible benchmark target in [`crates/pb-proto/examples/bench.rs`](../crates/pb-proto/examples/bench.rs).

---

## 1. Test Environment & Reproduction

| Parameter | Value |
|---|---|
| CPU | Intel Core Ultra 5 225H |
| Memory | 30.9 GiB RAM |
| OS | Windows 11 (x86_64) |
| Compiler | Rust stable (`edition = "2021"`, `opt-level = 3`, `lto = "fat"`, `codegen-units = 1`, `panic = "abort"`, `strip = true`) |
| Execution Mode | Single-threaded release binary (`pb-proto` `examples/bench`) |

Reproduce locally:
```bash
cargo run --release -j 2 -p pb-proto --example bench
```

---

## 2. AES-256-GCM AEAD Throughput & Latency

Measures the actual production [`SessionCipher::seal`](../crates/pb-proto/src/crypto.rs) and [`SessionCipher::open`](../crates/pb-proto/src/crypto.rs) wire path: monotonic 64-bit sequence increment, 96-bit nonce assembly (`4B directional IV prefix || 8B seq_be`), `seq_be` passed as AAD, 128-bit GCM authentication tag verification, and strict anti-replay state update.

| Payload Size | Iterations | `seal` Latency | `seal` Throughput | `open` Latency | `open` Throughput | Roundtrip Latency | Roundtrip Throughput |
|---|---:|---:|---:|---:|---:|---:|---:|
| **1 KiB** | 20,000 | **0.81 µs** | **1,210.2 MiB/s** | **0.69 µs** | **1,420.1 MiB/s** | 1.49 µs | 653.4 MiB/s |
| **64 KiB** (stream chunk) | 4,000 | **61.01 µs** | **1,024.5 MiB/s** | **35.94 µs** | **1,738.8 MiB/s** | 96.95 µs | 644.7 MiB/s |
| **1 MiB** | 400 | **1,174.82 µs** | **851.2 MiB/s** | **901.06 µs** | **1,109.8 MiB/s** | 2,075.89 µs | 481.7 MiB/s |

> Even at 64 KiB streaming chunks, single-thread AES-256-GCM encryption exceeds **1.0 GiB/s** (`1,024.5 MiB/s` seal / `1,738.8 MiB/s` open) — well above USB 3.0 (`~400 MB/s`) and Wi-Fi 6E practical throughput, ensuring E2E encryption is never the transport bottleneck.

---

## 3. Pairing Key Derivation & Mutual-Authentication Handshake

Measures PBKDF2-HMAC-SHA256 pairing key stretching (`60,000` rounds), AES-256-GCM 32-byte pairing secret wrap/unwrap, HKDF-SHA256 directional key derivation (`SessionCipher::derive`), and the full paired mutual-authentication handshake (`ClientHello` + `ServerHello` wire codec + bidirectional HMAC-SHA256 + both-sides `SessionCipher::derive`, excluding network RTT).

| Operation | Iterations | Mean / Median Latency | Rate |
|---|---:|---:|---:|
| **PBKDF2-HMAC-SHA256 (60,000 rounds)** | 10 | **8.97 ms** mean / **9.03 ms** median (`8.69..9.18 ms`) | ~111 keys/s (deliberate brute-force hardening) |
| **Pairing Secret Wrap + Unwrap (32 B AES-GCM)** | 20,000 | **0.45 µs/op** | 2,224,818 ops/s |
| **HKDF-SHA256 `SessionCipher::derive`** | 20,000 | **0.67 µs/op** | 1,493,764 ops/s |
| **Full Paired Handshake (Client + Server combined)** | 10,000 | **2.48 µs/op** | 403,013 handshakes/s |

- **Security invariant check**: `replay_rejected=true | tamper_rejected=true | post_tamper_recovery=true`

---

## 4. Wire Framing & Message Codec Throughput

Measures [`Message::encode`/`decode`](../crates/pb-proto/src/lib.rs), [`write_raw_frame`/`read_raw_frame`](../crates/pb-proto/src/lib.rs), and [`IncrementalFrameReader::read_frame`](../crates/pb-proto/src/lib.rs) under 4 KiB fragmented socket reads (modeling Bluetooth RFCOMM / partial TCP delivery).

| Benchmark | Iterations | Throughput (Frames/s) | Throughput (MiB/s) | Latency / Frame |
|---|---:|---:|---:|---:|
| **Raw Frame + Message (128 B clipboard)** | 100,000 | **8,970,541 frames/s** | 1,180.6 MiB/s | **0.111 µs** |
| **Raw Frame + Message (64 KiB stream)** | 10,000 | **101,861 frames/s** | 6,367.3 MiB/s | **9.82 µs** |
| **`IncrementalFrameReader` (64 KiB across 4 KiB reads)** | 10,000 | **231,612 frames/s** | 14,478.0 MiB/s | **4.32 µs** |

---

## 5. Measured Footprint & Architectural Comparison

### 5.1 Measured PhoneBridge Artifacts

| Artifact | Measured Size | Build / Runtime Composition |
|---|---:|---|
| `phone-bridge-daemon.exe` (Windows background daemon) | **1,364,992 bytes (1.30 MiB)** | Pure Rust + `windows-sys`, fat LTO, stripped, EcoQoS, ~4.6 MB idle private RAM |
| `PhoneBridge.exe` (Windows gallery & control UI) | **1,083,904 bytes (1.03 MiB)** | Pure Rust + Win32 GDI / DWM, **0 MB RAM when closed**, < 50 ms launch |
| `PhoneBridge.apk` (Android 8–16 client, API 26–35) | **62,066 bytes (60.6 KiB)** | Zero external JAR/AAR deps (`13` Java files, `3,054` LOC, `classes.dex` = `99,204` bytes) |
| Shared status ABI (`Local\PhoneBridge.Status`) | **64 bytes** | Single x86-64 cache line, lock-free seqlock (`#[repr(C)]`) |
| Rust workspace source (`pb-proto` + `pb-daemon` + `pb-ui`) | **18 files / 8,037 LOC** | Zero WebView, zero Electron, zero cloud SDK |

### 5.2 Architectural Comparison vs. Typical Desktop/Mobile Bridges

*Only PhoneBridge values above are directly measured in this repository; comparison rows summarize architectural components rather than estimated vendor benchmarks.*

| Dimension | PhoneBridge | Typical Electron / WebView Desktop + Cross-Platform Mobile App | Cloud-Mediated OS Bridge (e.g. Microsoft Phone Link) |
|---|---|---|---|
| **Desktop Binary Architecture** | Two stripped native Rust/Win32 binaries (**1.30 MiB** daemon + **1.03 MiB** on-demand UI) | Bundles Chromium + Node.js runtime or WebView2 renderer processes | WinUI/UWP host + background broker services + cloud sync stack |
| **Desktop Idle Model** | Single headless EcoQoS process (~4.6 MB private RAM); UI closed = **0 MB** | Persistent renderer/GPU helper processes | Persistent OS background processes |
| **Android APK Architecture** | **60.6 KiB** zero-dependency Java (`aapt2` + `javac` + `d8`) | Bundles framework runtime (Skia/Hermes/React/AndroidX/Kotlin stdlib) | System/Play Services companion + cloud push |
| **Data Path** | **100% local** (USB / Outbound Wi-Fi / Tailscale / Bluetooth RFCOMM) | Often LAN-only (inbound firewall prompt) or cloud relay | Account-linked Microsoft cloud relay |
| **Public Wi-Fi Firewall Prompt** | **None** (PC initiates outbound UDP `PBSCAN1` + TCP `47823`) | Typically requires inbound Windows Firewall allow rule | Cloud relay bypasses LAN |

---

## 6. Raw Benchmark Output

```text
==========================================================================================
 PhoneBridge PB01 Protocol & Cryptography Benchmark (release, single-thread)
==========================================================================================

[1] AES-256-GCM AEAD (SessionCipher::seal / open with 96-bit nonce + seq AAD)
1 KiB    |  20000 iters | seal:     0.81 us (  1210.2 MiB/s) | open:     0.69 us (  1420.1 MiB/s) | roundtrip:     1.49 us (   653.4 MiB/s)
64 KiB   |   4000 iters | seal:    61.01 us (  1024.5 MiB/s) | open:    35.94 us (  1738.8 MiB/s) | roundtrip:    96.95 us (   644.7 MiB/s)
1 MiB    |    400 iters | seal:  1174.82 us (   851.2 MiB/s) | open:   901.06 us (  1109.8 MiB/s) | roundtrip:  2075.89 us (   481.7 MiB/s)

[2] Key Derivation & Mutual-Authentication Handshake
PBKDF2-HMAC-SHA256 (60,000 rounds) | 10 runs   | mean:    8.97 ms | median:    9.03 ms | min..max: 8.69..9.18 ms
Pairing secret wrap+unwrap (32 B)  |  20000 iters |    0.45 us/op (   2224818 ops/sec)
HKDF-SHA256 SessionCipher::derive  |  20000 iters |    0.67 us/op (   1493764 ops/sec)
Full Paired Handshake (both sides) |  10000 iters |    2.48 us/op (    403013 handshakes/sec)

[3] Wire Framing & Message Codec
Raw frame + Msg (128 B clip)     | 100000 iters |    8970541 frames/sec |   1180.6 MiB/s |  0.111 us/frame
Raw frame + Msg (64 KiB stream)  |  10000 iters |     101861 frames/sec |   6367.3 MiB/s |   9.82 us/frame
IncrementalReader (64 KiB/4K rd) |  10000 iters |     231612 frames/sec |  14478.0 MiB/s |   4.32 us/frame (reads=180000)

[4] Cryptographic Invariants
Security sanity: replay_rejected=true | tamper_rejected=true | post_tamper_recovery=true
```
