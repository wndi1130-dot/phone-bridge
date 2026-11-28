# Security Policy & Cryptographic Specification

PhoneBridge is designed as a **strictly local, zero-cloud** bridge between a Windows PC and an Android device. All network traffic between PC and phone — across USB, Wi-Fi LAN, Tailscale, and Bluetooth RFCOMM — is authenticated and end-to-end encrypted using the **PB01** protocol implemented in [`crates/pb-proto/src/crypto.rs`](crates/pb-proto/src/crypto.rs) and [`android/src/com/phonebridge/app/CryptoProtocol.java`](android/src/com/phonebridge/app/CryptoProtocol.java).

---

## 1. Cryptographic Primitives

| Component | Algorithm / Construction | Parameters |
|---|---|---|
| Pairing KDF | PBKDF2-HMAC-SHA256 | 60,000 iterations, domain salt `"PB01-PAIR-KDF-v1\x00\x00\x00\x01"`, 256-bit output |
| Pairing Secret Wrapping | AES-256-GCM | Key = `pair_key`, 96-bit IV = `server_nonce[0..12]`, AAD = `"PB01-NEW-SECRET"` |
| Handshake Mutual Auth | HMAC-SHA256 | 256-bit domain-separated tags (`"PB01-SERVER"`, `"PB01-CLIENT"`), constant-time verification |
| Session Key Derivation | HKDF-SHA256 (RFC 5869) | Salt = `client_nonce (32 B) \|\| server_nonce (32 B)`, IKM = 256-bit device secret |
| Directional Transport AEAD | AES-256-GCM (128-bit tag) | Separate keys & 32-bit IV prefixes for C2S (`PB01-C2S-KEY`/`IV`) and S2C (`PB01-S2C-KEY`/`IV`) |
| Discovery Authentication | HMAC-SHA256 (truncated 128-bit) | Signed UDP probes/replies (`PBDISC1`/`PBHERE1`, `PBSCAN1`/`PBPHONE1`) with 64-bit random nonce |
| File & Clipboard Integrity | SHA-256 | End-to-end payload digest verification + echo-loop suppression |
| Entropy Source | OS CSPRNG | `getrandom` (`BCryptGenRandom` on Windows) / `java.security.SecureRandom` on Android |

---

## 2. Pairing & Handshake Protocol (PB01)

### 2.1 Initial Wireless Pairing (6-Digit Code)
1. The PC daemon generates a cryptographically random 6-digit pairing code with a **5-minute TTL** and a strict **5-failed-attempt lockout** (`ActivePairing::is_valid`).
2. Both endpoints stretch the 6-digit code via **PBKDF2-HMAC-SHA256 (60,000 rounds)** to derive `pair_key`, hardening against offline brute-force even if a passive observer captures the handshake.
3. The phone sends `ClientHello(FLAG_AUTH_PAIRING, client_nonce[32], device_id, device_name, transport_hint)`.
4. The PC generates a fresh 256-bit `server_nonce` and a fresh 256-bit long-term device `new_secret`, encrypts `new_secret` under `pair_key` using AES-256-GCM (`AAD = "PB01-NEW-SECRET"`), computes:
   ```text
   server_mac = HMAC-SHA256(pair_key, "PB01-SERVER" || client_nonce || server_nonce || device_id)
   ```
   and sends `ServerHello(STATUS_OK, server_nonce, server_mac, server_name, encrypted_new_secret)`.
5. The phone verifies `server_mac` in constant time, decrypts `new_secret`, persists it in private `SharedPreferences` (`MODE_PRIVATE`, `android:allowBackup="false"`), and responds with:
   ```text
   client_mac = HMAC-SHA256(new_secret, "PB01-CLIENT" || server_nonce || client_nonce || device_id)
   ```
6. The PC verifies `client_mac` in constant time, commits the paired device to `config.json` atomically (`config.json.tmp` → rename), and immediately invalidates the active pairing code and closes the temporary APK HTTP port (`47822`).

### 2.2 1-Click USB Provisioning
When provisioned via USB (`adb`), `phone-bridge-daemon` generates a 256-bit random device secret and delivers it to `ProvisionReceiver` over the local USB ADB channel. `ProvisionReceiver` is guarded in `AndroidManifest.xml` with:
```xml
android:permission="android.permission.DUMP"
```
On Android, `DUMP` is a signature/privileged permission held only by the OS and `adb shell` — third-party apps installed on the device cannot invoke `ACTION_PROVISION` or `ACTION_TEST_CLIP`.

### 2.3 Reconnection & Directional Key Schedule
On every connection (USB, Wi-Fi, Tailscale, or Bluetooth), fresh 256-bit `client_nonce` and `server_nonce` values are exchanged and mutually authenticated via HMAC-SHA256 under the persisted 256-bit device secret.

Session ciphers are then derived via HKDF-SHA256:
```text
PRK     = HKDF-Extract(salt = client_nonce || server_nonce, IKM = active_secret)
C2S_KEY = HKDF-Expand(PRK, "PB01-C2S-KEY", 32)
S2C_KEY = HKDF-Expand(PRK, "PB01-S2C-KEY", 32)
C2S_IV  = HKDF-Expand(PRK, "PB01-C2S-IV",  4)
S2C_IV  = HKDF-Expand(PRK, "PB01-S2C-IV",  4)
```
Every transport reconnection therefore produces unique directional session keys and IV prefixes.

---

## 3. Record Layer, Nonce Discipline & Anti-Replay

Each encrypted wire frame has the layout:
```text
[ 4B frame_len (BE, <= 20 MiB) ]
[ 8B seq_be (u64, strictly increasing from 1) ]
[ AES-256-GCM ciphertext || 16B GCM authentication tag ]
```
- **Nonce construction**: `nonce[0..4] = directional_iv_prefix`, `nonce[4..12] = seq_be`. Because each direction has an independent key and `seq` starts at 1 and monotonically increments (`checked_add(1)` on Rust, failing closed on overflow), a `(key, nonce)` pair is never reused within or across sessions.
- **AAD binding**: `seq_be` is passed as Associated Authenticated Data (`AAD`) so sequence headers cannot be modified in transit.
- **Strict anti-replay**: Receivers reject any frame with `seq <= rx_last_seq` before decryption.
- **Tamper resilience**: `rx_last_seq` is updated **only after** GCM tag verification succeeds, preventing a forged or corrupted frame from desynchronizing or poisoning the receive window.

---

## 4. Local Host & Endpoint Hardening

- **Authenticated loopback API (`127.0.0.1:47821`)**: Bound strictly to IPv4 loopback. Every control endpoint (except `/health`) requires a 256-bit random `X-PB-Token` loaded from `%LOCALAPPDATA%\PhoneBridge\api.token` and verified with constant-time comparison (`crypto::ct_eq`).
- **Ephemeral APK download server (`0.0.0.0:47822`)**: Opened **only** while an active 5-minute pairing window is open, and torn down immediately when pairing succeeds, fails out, or is cancelled.
- **Active device lock**: `config.json` records `active_device_id`; unknown or non-active devices receive `STATUS_UNKNOWN_DEVICE` during handshake.
- **Atomic file writes & path sanitization**: Inbound filenames are sanitized against path traversal, Windows reserved device names (`CON`, `NUL`, etc.), and NTFS/UTF-8 length limits, streamed to `.part` files, verified against SHA-256, and atomically renamed.
- **Android backup exclusion**: `android:allowBackup="false"` prevents paired secrets from leaking into cloud backups.

---

## 5. Threat Model

### Protected Against (In Scope)
- **Passive eavesdropping on public/shared Wi-Fi**: All clipboard contents, thumbnails, photos, and file streams are encrypted with AES-256-GCM under per-session HKDF keys.
- **Active LAN MitM / packet injection / replay**: Mutual HMAC handshake prevents impersonation; GCM tags + strict monotonic sequence numbers reject tampering and replay.
- **Unauthorized UDP discovery spoofing**: Both discovery directions (`PBDISC1`/`PBHERE1` and `PBSCAN1`/`PBPHONE1`) require keyed HMAC tags bound to a fresh 64-bit nonce.
- **Drive-by local browser CSRF against localhost API**: Custom `X-PB-Token` header prevents simple cross-origin requests from invoking daemon actions.
- **Malicious local Android apps provisioning fake hosts**: Blocked by `android.permission.DUMP` on `ProvisionReceiver`.

### Out of Scope / Residual Risks
- **Compromised host OS or rooted device**: Any process running as the same Windows user can read `%LOCALAPPDATA%\PhoneBridge\config.json` and `api.token` (and on Android, root can inspect private `SharedPreferences`).
- **Physical access during an open 5-minute pairing window**: Anyone who can read the 6-digit code off the PC monitor during the 5-minute window can pair. Keep the pairing modal closed when not pairing.
- **Unsigned APK tampering during initial Wi-Fi sideload**: The temporary HTTP APK server (`:47822`) is intended for initial convenience on trusted local networks; for adversarial LANs, prefer USB provisioning (`pair-usb.ps1`) or verify the APK signature manually.
- **Forward secrecy against long-term secret compromise**: PB01 uses a symmetric pre-shared 256-bit device secret with fresh per-session nonces (not ephemeral X25519 DH). Re-pairing rotates the 256-bit device secret immediately.

---

## 6. Reporting a Vulnerability

If you discover a security vulnerability in PhoneBridge:
1. **Do not** open a public GitHub issue with exploit details.
2. Report privately via GitHub Security Advisories on `https://github.com/wndi1130-dot/phone-bridge/security/advisories/new`.
3. Include affected component (`pb-proto`, `pb-daemon`, `pb-ui`, or `android/`), reproduction steps, and impact assessment.

Security fixes receive highest priority and are validated with deterministic regression tests in `pb-proto` / `pb-daemon`.
