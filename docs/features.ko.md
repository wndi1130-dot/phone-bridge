# PhoneBridge 기능과 구조

예전 [README.ko.md](../README.ko.md)에 있던 기능 설명, 실측 수치 표, 연결 방식 표, 검증 명령을 이 문서로 옮겼음. 숫자는 전부 [BENCHMARK_REPORT.md](BENCHMARK_REPORT.md)에서 가져왔음.

## 주요 수치 (실측)

| 항목 | 잰 값 | 만든 방식 |
|---|---:|---|
| Windows 백그라운드 데몬 (`phone-bridge-daemon.exe`) | **1.30 MiB** (`1,364,992 B`) | 순수 Rust + `windows-sys`, Fat LTO, Strip, Windows EcoQoS |
| 데스크톱 갤러리 UI (`PhoneBridge.exe`) | **1.03 MiB** (`1,083,904 B`) | 네이티브 Win32 GDI/DWM 다크 UI. 창을 닫으면 RAM 0 MB, 50 ms 안에 뜸 |
| Android 앱 (`PhoneBridge.apk`) | **60.6 KiB** (`62,066 B`) | 순수 Java 11 + `android.jar` (API 26–35). 외부 의존성 0개 |
| 데몬이 놀 때 쓰는 자원 | **RAM ~4.6 MB, CPU 0.00%** | 이벤트로 깨어나는 `AddClipboardFormatListener` + 블로킹 소켓 + 워킹셋 트림 |
| AES-256-GCM 처리량 (64 KiB) | 암호화 **1,024.5 MiB/s**, 복호화 **1,738.8 MiB/s** | 단일 스레드 Rust(`pb-proto`), 96-bit Nonce + 단조 증가 시퀀스 AAD |
| 재연결 상호인증 핸드셰이크 | **2.48 µs** (초당 40.3만 회) | 직렬화 + 양방향 HMAC-SHA256 + HKDF-SHA256으로 세션 키 만듦 |
| 연결 방식 자동 전환 | **네 가지 길을 알아서 바꿈** | USB `adb reverse` → 공용 Wi-Fi(PC가 먼저 연결) → Tailscale → Win32 Bluetooth RFCOMM |
| 클라우드·계정·텔레메트리 | **없음 (0)** | 기기끼리 바로, 암호화해서 주고받음 |


## 기능

### 클립보드 양방향 동기화 (글 + 그림)
- UTF-8 한글, 이모지, 긴 글, PNG / `CF_DIB` 그림을 PC와 휴대폰 사이에서 바로 주고받음.
- 보낸 내용이 되돌아와 다시 보내지는 일은 0건임. 양쪽이 최근 SHA-256 해시를 링 버퍼에 들고 있다가 자기가 보낸 걸 알아보고 멈춤.
- Android 10–16에서 뒤에서 복사한 것도 잡아냄. 명시적인 복사 동작만 잡는 `ClipboardAccessibilityService`를 씀. 1×1 오버레이 리더는 `getPrimaryClipDescription().getTimestamp()`로 바뀐 게 있는지 먼저 봐서, 쓸데없이 `"붙여넣었습니다"` 시스템 토스트가 뜨지 않게 함. 빠른 설정 타일과 `PROCESS_TEXT` 백업도 같이 넣었음.

### 휴대폰 사진 갤러리와 한 번에 복사
- `PhoneBridge.exe`에서 Android `MediaStore` 앨범을 그때그때 불러옴. JPEG 썸네일은 하드웨어로 디코딩하고 LRU 캐시에 담아 두며, 새로 찍은 사진은 `ContentObserver`로 알아서 넘어옴.
- 여러 장을 골라 `%USERPROFILE%\Pictures\PhoneBridge\`에 한꺼번에 저장할 수 있고, 저장한 파일은 SHA-256으로 맞는지 확인함.
- 한 장만 고르면 그림(`CF_DIB` + `PNG`)으로, 여러 장이면 파일(`CF_HDROP`)로 클립보드에 올림. 메신저, 발표 자료, 브라우저에 `Ctrl+V`로 바로 붙여 넣으면 됨.

### 양방향 파일 전송 (최대 2 GB, 백프레셔 상한 1 MiB)
- 휴대폰에서 노트북으로 보낼 때는 Android 공유 시트나 Direct Share의 **노트북으로 보내기**를 씀(`*/*`, 파일 여러 개, 글/URL도 됨). 사진은 `Pictures\PhoneBridge`, 나머지 파일은 `Downloads\PhoneBridge`로 나눠 담고, 눌러서 열 수 있는 무음 Windows 알림을 띄움.
- 노트북에서 휴대폰으로는 네 군데서 보낼 수 있음.
  1. `PhoneBridge.exe` 창에 파일 끌어다 놓기 (`WM_DROPFILES`)
  2. `PhoneBridge.exe` 위쪽 **[파일 보내기]** 단추
  3. Windows 탐색기 우클릭 → **보내기 / 컨텍스트 메뉴** (`scripts/register-shell-menu.ps1`)
  4. CLI: `phone-bridge-daemon.exe --send-file <파일1> [파일2 ...]`
  - 휴대폰에서는 사진을 `Pictures/PhoneBridge`(갤러리에 바로 보임)에, 나머지 파일을 `Download/PhoneBridge`(내 파일)에 나눠 담고, SHA-256으로 확인한 뒤 ACK를 돌려보냄.

### 64바이트 락프리 공유 메모리로 상태 공개
- 데몬 연결 상태(`connected`, `transport`, `rtt_ms`, `battery_pct`, 전송 카운터)를 64바이트 캐시라인에 맞춘 Seqlock 공유 메모리(`Local\PhoneBridge.Status`, [`crates/pb-proto/src/shm.rs`](../crates/pb-proto/src/shm.rs))에 올려 둠. 작업표시줄 위젯이나 상태 모니터가 데몬을 깨우지 않고 1 µs 안에 상태를 읽어 갈 수 있음.


## 구조

![PhoneBridge 시스템 구조](architecture.svg)

### 네 가지 연결 방식과 자동 전환

쓸 수 있는 길 가운데 가장 빠른 걸 알아서 고름. Bluetooth처럼 느린 길로 붙어 있다가 USB나 Wi-Fi가 살아나면 빠른 쪽으로 옮겨 감. 반대로 빠른 길로 잘 붙어 있는 세션을 느린 길로 내리지는 않음.

| 우선순위 | 연결 방식 | 붙는 방법 | 이렇게 한 이유 |
|---:|---|---|---|
| **3 (가장 먼저)** | **USB (`adb reverse`)** | 프로세스를 따로 띄우지 않고 ADB 스마트소켓(`127.0.0.1:5037`, `host:track-devices`)에 붙음 → 루프백 `127.0.0.1:47820` | RTT 1 ms 미만, 대역폭이 가장 넓고, 인터넷이 없어도 됨 |
| **2** | **방화벽 상관없는 Wi-Fi LAN** | PC가 서명한 UDP `PBSCAN1`을 보냄 → 휴대폰 `:47823`으로 PC가 TCP 연결을 검 | 카페나 학교 공용 Wi-Fi에서도 Windows 방화벽 관리자 허용 창 없이 바로 붙음 |
| **2** | **Tailscale 메시** | RFC 6598 CGNAT 오버레이 인터페이스로 TCP `:47820`에 바로 연결 | 다른 서브넷이나 원격 근무 환경에서도 알아서 붙음 |
| **1 (예비)** | **Bluetooth RFCOMM** | 순수 Win32 `AF_BTH`(`ws2_32.dll` + `bthprops.cpl`) + `IncrementalFrameReader` | 휴대폰은 5G 데이터나 VPN, 노트북은 Wi-Fi일 때도 클립보드와 파일이 끊기지 않음 |


## 실측 벤치마크 요약

Intel Core Ultra 5 225H, Windows 11에서 `cargo run --release -j 2 -p pb-proto --example bench`를 단일 스레드로 돌린 결과임. 자세한 분석과 원래 출력은 [`docs/BENCHMARK_REPORT.md`](BENCHMARK_REPORT.md)에 있음.

| 벤치마크 항목 | 걸린 시간 | 처리량 |
|---|---:|---:|
| **AES-256-GCM 암호화 `seal` (1 KiB / 64 KiB / 1 MiB)** | 0.81 µs / 61.01 µs / 1.17 ms | **1,210 / 1,025 / 851 MiB/s** |
| **AES-256-GCM 복호화 `open` (1 KiB / 64 KiB / 1 MiB)** | 0.69 µs / 35.94 µs / 0.90 ms | **1,420 / 1,739 / 1,110 MiB/s** |
| **PBKDF2-HMAC-SHA256 페어링 KDF (60,000 라운드)** | 중앙값 **9.03 ms** | 오프라인 무차별 대입을 늦춤 |
| **HKDF-SHA256 `SessionCipher::derive`** | **0.67 µs** | **초당 149만 회** |
| **페어링한 기기끼리 전체 상호인증 핸드셰이크 (양쪽 합)** | **2.48 µs** | **초당 40.3만 회** |
| **프레임 인코딩/디코딩 (128 B 클립보드)** | **0.111 µs/frame** | **초당 897만 프레임** |
| **`IncrementalFrameReader` (64 KiB를 4 KiB씩 나눠 읽기)** | **4.32 µs/frame** | **14,478 MiB/s** |


## 검증과 테스트

```powershell
# 포맷, Clippy(-D warnings), 전체 단위 테스트
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -j 2 -- -D warnings
cargo test --workspace -j 2

# PB01 프로토콜·암호 벤치마크 다시 재기
cargo run --release -j 2 -p pb-proto --example bench

# 실기기 연결 E2E 통합 테스트
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\e2e-test.ps1
```
