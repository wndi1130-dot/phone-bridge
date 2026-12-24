<div align="center">

# PhoneBridge

**순수 Rust + 무의존성 네이티브 Java로 만든 초경량 로컬 전용 Android ↔ Windows 브릿지**

무거운 클라우드 연동 앱을 **1.30 MiB** EcoQoS Rust 데몬, **60.6 KiB** Android APK, **E2E AES-256-GCM** 암호화, **4중 자동 전송망**(USB · 방화벽 무관 Wi-Fi · Tailscale · Bluetooth RFCOMM)으로 대체합니다.

[![CI](https://github.com/wndi1130-dot/phone-bridge/actions/workflows/ci.yml/badge.svg)](https://github.com/wndi1130-dot/phone-bridge/actions/workflows/ci.yml)
![Rust](https://img.shields.io/badge/Rust-Pure%20Win32-orange?logo=rust)
![Android APK](https://img.shields.io/badge/Android%20APK-60.6%20KiB%20Zero--Dep-3DDC84?logo=android&logoColor=white)
![Crypto](https://img.shields.io/badge/E2E-AES--256--GCM%20%2B%20HKDF--SHA256-4cd68a)
![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)

[English Documentation (README.md)](README.md) · [아키텍처](#아키텍처) · [실측 벤치마크](docs/BENCHMARK_REPORT.md) · [보안 스펙](SECURITY.md) · [설계 결정 (ADR)](DECISIONS.md)

</div>

---

## 핵심 지표 (실측)

| 항목 | 실측 수치 | 설계 포인트 |
|---|---:|---|
| **Windows 백그라운드 데몬 (`phone-bridge-daemon.exe`)** | **1.30 MiB** (`1,364,992 B`) | 순수 Rust + `windows-sys`, Fat LTO, Strip, Windows EcoQoS |
| **데스크톱 갤러리 UI (`PhoneBridge.exe`)** | **1.03 MiB** (`1,083,904 B`) | 네이티브 Win32 GDI/DWM 다크 UI · **창을 닫으면 RAM 0 MB** · 50 ms 미만 기동 |
| **Android 앱 (`PhoneBridge.apk`)** | **60.6 KiB** (`62,066 B`) | 순수 Java 11 + `android.jar` (API 26–35) · **외부 의존성 0개** |
| **데몬 유휴 리소스** | **RAM ~4.6 MB · CPU 0.00%** | 이벤트 기반 `AddClipboardFormatListener` + 블로킹 소켓 + 워킹셋 트림 |
| **AES-256-GCM 처리량 (64 KiB)** | **1,024.5 MiB/s** 암호화 · **1,738.8 MiB/s** 복호화 | 단일 스레드 Rust(`pb-proto`), 96-bit Nonce + 단조 시퀀스 AAD |
| **재연결 상호인증 핸드셰이크** | **2.48 µs** (초당 40.3만 회) | 직렬화 + 양방향 HMAC-SHA256 + HKDF-SHA256 세션 키 유도 |
| **자동 전송망 페일오버** | **4중 자동 전환** | USB `adb reverse` → 아웃바운드 공용 Wi-Fi → Tailscale → Win32 Bluetooth RFCOMM |
| **클라우드 · 계정 · 텔레메트리** | **없음 (0)** | 100% 로컬 기기 간 직접 암호화 통신 |

---

## 주요 기능

### 양방향 실시간 클립보드 (텍스트 + 이미지)
- **UTF-8 한글·이모지·대용량 텍스트 및 PNG / `CF_DIB` 이미지**를 PC ↔ 휴대폰 양방향으로 즉시 동기화합니다.
- **에코 루프 0건**: 양쪽 SHA-256 해시 링 버퍼가 자기 반사 루프를 원천 차단합니다.
- **Android 10–16 백그라운드 복사 자동 감지**: 명시적 복사 동작만 포착하는 `ClipboardAccessibilityService`, `getPrimaryClipDescription().getTimestamp()` 사전 변경 검사로 불필요한 `"붙여넣었습니다"` 시스템 토스트를 억제하는 1×1 오버레이 리더, 빠른 설정 타일, `PROCESS_TEXT` 백업을 통합 제공합니다.

### 휴대폰 사진 실시간 갤러리 & 원클릭 복사
- `PhoneBridge.exe`에서 Android `MediaStore` 앨범을 실시간 조회하고 하드웨어 디코딩 JPEG 썸네일, LRU 캐시, 새 사진 자동 푸시(`ContentObserver`)를 지원합니다.
- **다중 선택 저장**: `%USERPROFILE%\Pictures\PhoneBridge\`로 일괄 저장하며 **SHA-256 무결성 검증**을 수행합니다.
- **원클릭 클립보드 복사**: 단일 사진은 이미지(`CF_DIB` + `PNG`), 다중 선택은 파일(`CF_HDROP`)로 클립보드에 즉시 올려 메신저·발표 자료·브라우저에 `Ctrl+V`로 바로 붙여넣을 수 있습니다.

### 양방향 파일 전송 (최대 2 GB, 1 MiB 백프레셔 상한)
- **휴대폰 → 노트북**: Android 공유 시트 및 Direct Share(**노트북으로 보내기**, `*/*`, 다중 파일·텍스트/URL 지원). 사진은 `Pictures\PhoneBridge`, 일반 파일은 `Downloads\PhoneBridge`로 자동 분류하며 클릭 가능한 무음 Windows 알림을 표시합니다.
- **노트북 → 휴대폰** (4가지 진입점):
  1. `PhoneBridge.exe` 창에 파일 드래그 앤 드롭 (`WM_DROPFILES`)
  2. `PhoneBridge.exe` 상단 **[파일 보내기]** 버튼
  3. Windows 탐색기 우클릭 → **보내기 / 컨텍스트 메뉴** (`scripts/register-shell-menu.ps1`)
  4. CLI: `phone-bridge-daemon.exe --send-file <파일1> [파일2 ...]`
  - 휴대폰에서 사진은 `Pictures/PhoneBridge`(갤러리 즉시 표시), 일반 파일은 `Download/PhoneBridge`(내 파일)로 자동 분류되고 SHA-256 검증 ACK를 반환합니다.

### 64바이트 락프리 공유 메모리 상태 ABI
- 데몬 연결 상태(`connected`, `transport`, `rtt_ms`, `battery_pct`, 전송 카운터)를 **64바이트 캐시라인 정렬 Seqlock 공유 메모리**(`Local\PhoneBridge.Status`, [`crates/pb-proto/src/shm.rs`](crates/pb-proto/src/shm.rs))로 공개합니다. 외부 작업표시줄 위젯이나 상태 모니터가 데몬을 깨우지 않고 1 µs 미만으로 상태를 읽을 수 있습니다.

---

## 아키텍처

![PhoneBridge 시스템 아키텍처](docs/architecture.svg)

### 4중 자동 전송망 페일오버 & 자동 업그레이드

PhoneBridge는 가용한 가장 빠른 경로를 자동 선택하며, 저속 경로(Bluetooth)로 유지 중 USB나 Wi-Fi가 복구되면 자동으로 상위 경로로 업그레이드합니다(활성 상위 세션을 하위 경로로 강등하지 않음).

| 우선순위 | 전송망 | 동작 방식 | 설계 이유 |
|---:|---|---|---|
| **3 (최우선)** | **USB (`adb reverse`)** | 무프로세스 ADB 스마트소켓(`127.0.0.1:5037`, `host:track-devices`) → 루프백 `127.0.0.1:47820` | 1 ms 미만 RTT, 최대 대역폭, 오프라인 환경 지원 |
| **2** | **방화벽 무관 Wi-Fi LAN** | PC가 서명된 UDP `PBSCAN1` 송신 → 휴대폰 `:47823`으로 **아웃바운드** TCP 연결 | 카페·학교 등 공용 Wi-Fi에서도 **Windows 방화벽 관리자 허용 팝업 없이** 즉시 연결 |
| **2** | **Tailscale 메쉬** | RFC 6598 CGNAT 오버레이 인터페이스로 직접 TCP `:47820` 연결 | 다른 서브넷·원격 근무 환경 자동 대응 |
| **1 (백업)** | **Bluetooth RFCOMM** | 순수 Win32 `AF_BTH`(`ws2_32.dll` + `bthprops.cpl`) + `IncrementalFrameReader` | 휴대폰이 5G 데이터/VPN이고 노트북이 Wi-Fi일 때도 클립보드·파일 끊김 없이 유지 |

---

## 실측 벤치마크 요약

Intel Core Ultra 5 225H, Windows 11 환경에서 `cargo run --release -j 2 -p pb-proto --example bench` 단일 스레드 실측 결과입니다. 상세 분석과 원시 출력은 [`docs/BENCHMARK_REPORT.md`](docs/BENCHMARK_REPORT.md)를 참고하세요.

| 벤치마크 항목 | 지연 시간 | 처리량 |
|---|---:|---:|
| **AES-256-GCM 암호화 `seal` (1 KiB / 64 KiB / 1 MiB)** | 0.81 µs / 61.01 µs / 1.17 ms | **1,210 / 1,025 / 851 MiB/s** |
| **AES-256-GCM 복호화 `open` (1 KiB / 64 KiB / 1 MiB)** | 0.69 µs / 35.94 µs / 0.90 ms | **1,420 / 1,739 / 1,110 MiB/s** |
| **PBKDF2-HMAC-SHA256 페어링 KDF (60,000 라운드)** | 중앙값 **9.03 ms** | 오프라인 무차별 대입 공격 방어 |
| **HKDF-SHA256 `SessionCipher::derive`** | **0.67 µs** | **초당 149만 회** |
| **페어링 완료 기기 전체 상호인증 핸드셰이크 (양측 합계)** | **2.48 µs** | **초당 40.3만 회** |
| **프레임 인코딩/디코딩 (128 B 클립보드)** | **0.111 µs/frame** | **초당 897만 프레임** |
| **`IncrementalFrameReader` (64 KiB / 4 KiB 분할 읽기)** | **4.32 µs/frame** | **14,478 MiB/s** |

---

## 빌드 및 설치 가이드

### 사전 준비
- **Windows 10/11 (x86_64)** + [Rust 툴체인](https://rustup.rs/) (`stable`)
- **Android APK 빌드 시**: JDK 11+ (`JAVA_HOME`) + Android SDK Platform 35 & Build Tools 35 (`ANDROID_HOME` 또는 `%LOCALAPPDATA%\Android\Sdk`) — **Gradle·Android Studio 불필요**
- **USB 원클릭 설정 시**: Android SDK `platform-tools` (`adb.exe`)

### 1. Windows 바이너리 빌드 (Rust)
```powershell
cargo build --release --workspace -j 2
```
산출물: `target\release\phone-bridge-daemon.exe` (~1.30 MiB), `target\release\PhoneBridge.exe` (~1.03 MiB)

### 2. 60.6 KiB 무의존성 Android APK 빌드
`powershell -NoProfile -ExecutionPolicy Bypass -File …`는 그 명령 창에서만 적용되는 설정이며 PC의 실행 정책은 바뀌지 않습니다.

서명용 키스토어 비밀번호를 환경변수로 지정하고 빌드합니다(최초 1회 `%LOCALAPPDATA%\PhoneBridge\phonebridge-release.jks` 생성, 이후 업데이트 시 앱 권한 유지):
```powershell
$env:PB_KEYSTORE_PASS = "<로컬-키스토어-비밀번호>"
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-apk.ps1
```
산출물: `dist\PhoneBridge.apk` (~60.6 KiB)

### 3. Windows 설치 및 데몬 시작
```powershell
# %LOCALAPPDATA%\PhoneBridge 설치, HKCU 로그인 자동 시작 등록, 바탕화면 바로가기 생성, 데몬 기동
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install.ps1

# (선택) Windows 탐색기 "보내기" 및 파일 우클릭 컨텍스트 메뉴 등록 (HKCU 전용, 관리자 권한 불필요)
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\register-shell-menu.ps1
```

### 4. Android 휴대폰 연결 (15초)

**방법 A — USB 원클릭 연결 (권장)**
1. 휴대폰 `개발자 옵션 → USB 디버깅`을 켜고 PC에 USB 연결합니다.
2. **PhoneBridge** 실행 → **[+ 새 폰 연결]** → **[USB로 앱 설치 + 자동 연결 시작]** 클릭, 또는 아래 명령 실행:
   ```powershell
   powershell -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\PhoneBridge\pair-usb.ps1"
   ```
3. APK 설치, 런타임·오버레이·배터리 제외·접근성 권한 설정, `DUMP` 권한으로 보호된 ADB 브로드캐스트를 통한 256-bit 시크릿 주입까지 자동 완료됩니다. 이후 USB를 뽑아도 Wi-Fi·Tailscale·Bluetooth로 자동 전환됩니다.

**방법 B — Wi-Fi 무선 페어링**
1. **PhoneBridge** → **[+ 새 폰 연결]**을 열면 5분간 6자리 페어링 코드, QR 코드, 임시 APK 다운로드 주소(`http://<PC-IP>:47822/PhoneBridge.apk`)가 활성화됩니다.
2. 휴대폰에 APK 설치 후 PC LAN IP와 6자리 코드를 입력하고 체크리스트 권한을 허용합니다.

---

## 검증 및 테스트

```powershell
# 포맷, Clippy(-D warnings), 전체 단위 테스트
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -j 2 -- -D warnings
cargo test --workspace -j 2

# PB01 프로토콜·암호 실측 벤치마크 재현
cargo run --release -j 2 -p pb-proto --example bench

# 실기기 연결 E2E 통합 테스트
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\e2e-test.ps1
```

---

## 추가 문서

- [`README.md`](README.md) — 영문 메인 문서
- [`docs/BENCHMARK_REPORT.md`](docs/BENCHMARK_REPORT.md) — 실측 벤치마크 및 바이너리 크기 분석
- [`SECURITY.md`](SECURITY.md) — PB01 암호 프로토콜 스펙, 안티-리플레이 방어, 위협 모델
- [`DECISIONS.md`](DECISIONS.md) — 핵심 아키텍처 결정 기록 (ADR)
- [`AGENTS.md`](AGENTS.md) — 기여자 및 AI 코딩 에이전트 가이드

---

## 라이선스

MIT License — Copyright (c) 2026 Seokhwan An. 자세한 내용은 [`LICENSE`](LICENSE)를 참고하세요.
