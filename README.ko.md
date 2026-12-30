<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/brand/hero-dark.svg">
  <img src=".github/brand/hero-light.svg" alt="PhoneBridge. 클라우드 없이 잇는 휴대폰과 PC. 휴대폰과 PC 모니터가 나란히 서 있고, 호박색 종이 한 장이 중간에 아무것도 거치지 않고 한쪽에서 다른 쪽으로 곧장 건너가는 그림." width="100%">
</picture>

# PhoneBridge

[![CI](https://github.com/wndi1130-dot/phone-bridge/actions/workflows/ci.yml/badge.svg)](https://github.com/wndi1130-dot/phone-bridge/actions/workflows/ci.yml)

Android 휴대폰과 Windows PC를 계정 가입도, 클라우드 중계도 없이 바로 이어 주는 도구임. 한쪽에서 복사한 글이나 그림은 다른 쪽에서 그대로 붙여 넣으면 됨. PC에서 휴대폰 사진을 넘겨 보다가 마음에 드는 것만 저장할 수 있고, 파일도 양쪽으로 보낼 수 있음. 오가는 데이터는 전부 AES-256-GCM으로 암호화하고, USB·Wi-Fi·Tailscale·Bluetooth 가운데 그때 쓸 수 있는 길로 보냄.

[기능과 구조](docs/features.ko.md) · [벤치마크](docs/BENCHMARK_REPORT.md) · [보안](SECURITY.md) · [설계 결정](DECISIONS.md) · [English](README.md)

## 할 수 있는 일

| | |
|---|---|
| 클립보드 | 글과 그림을 양쪽으로 주고받음. 해시를 비교해서 보낸 내용이 되돌아와 끝없이 도는 일을 막음 |
| 사진 | PC에서 휴대폰 앨범을 열어 보고, 여러 장을 한 번에 저장하거나 한 장만 골라 클립보드에 바로 올림 |
| 파일 | 휴대폰에서 PC로는 Android 공유 시트로 보냄. PC에서 휴대폰으로는 끌어다 놓기, 탐색기 메뉴, `--send-file` 중 편한 걸 쓰면 됨. 파일 하나에 2 GiB까지 |
| 연결 | USB(`adb reverse`)를 먼저 쓰고, 안 되면 Wi-Fi나 Tailscale, 그것도 안 되면 Bluetooth로 넘어감. 빠른 길이 다시 살아나면 그쪽으로 돌아감 |
| 크기 | Windows 데몬 1.30 MiB, 갤러리 앱 1.03 MiB, Android APK 60.6 KiB(외부 라이브러리 없음) |
| 클라우드·계정·텔레메트리 | 없음 |

Intel Core Ultra 5 225H, Windows 11에서 스레드 하나로 재 봤음. 64 KiB씩 암호화하면 1,024.5 MiB/s가 나왔고, 다시 연결할 때 서로 확인하는 핸드셰이크는 한 번에 2.48 µs 걸렸음. 측정 환경과 원래 출력은 [docs/BENCHMARK_REPORT.md](docs/BENCHMARK_REPORT.md)에 있음.

## 설치하는 법

Windows 10이나 11(x86_64)과 stable [Rust 툴체인](https://rustup.rs/)이 있어야 함. APK까지 직접 빌드하려면 JDK 11 이상, Android SDK Platform 35, Build Tools 35도 깔아 둬야 하는데, Gradle이나 Android Studio는 없어도 됨. USB로 연결할 때는 Android SDK `platform-tools`에 든 `adb.exe`를 씀.

먼저 Windows 프로그램 두 개를 빌드함.

```powershell
cargo build --release --workspace -j 2
```

다음은 Android 앱. 처음 빌드할 때 `%LOCALAPPDATA%\PhoneBridge\phonebridge-release.jks`에 서명 키를 하나 만들고, 아래 비밀번호로 그 키를 잠가 둠. 같은 키로 계속 서명하니까 나중에 앱을 업데이트해도 Android 권한이 풀리지 않음.

```powershell
$env:PB_KEYSTORE_PASS = "<로컬-키스토어-비밀번호>"
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\build-apk.ps1
```

이제 Windows에 설치함. 첫 줄을 돌리면 프로그램을 `%LOCALAPPDATA%\PhoneBridge`에 복사하고, 로그인할 때 데몬이 같이 뜨게 해 두고, 바탕화면 바로 가기도 만들어 줌. 둘째 줄은 안 돌려도 됨. 돌리면 탐색기 "보내기" 메뉴에 PhoneBridge가 생기는데, 지금 로그인한 사용자에게만 붙고 관리자 권한은 필요 없음.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\install.ps1
powershell -NoProfile -ExecutionPolicy Bypass -File .\scripts\register-shell-menu.ps1
```

`-ExecutionPolicy Bypass`는 그 한 번 실행에만 걸리고, PC에 설정된 실행 정책은 건드리지 않음.

마지막으로 휴대폰을 연결함. USB 디버깅을 켜고 휴대폰을 꽂은 다음 PhoneBridge에서 **[+ 새 폰 연결] → [USB로 앱 설치 + 자동 연결 시작]** 단추를 누르면 됨. 아래 명령을 돌려도 같음.

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File "$env:LOCALAPPDATA\PhoneBridge\pair-usb.ps1"
```

APK 설치, 권한 허용, 256-bit 비밀값 전달까지 알아서 끝나고, 그 뒤로는 케이블을 뽑아도 됨. 케이블이 없으면 **[+ 새 폰 연결]** 단추만 누르면 됨. 그러면 5분 동안 6자리 코드와 QR 코드가 뜨고, `http://<PC-IP>:47822/PhoneBridge.apk`에서 APK를 잠깐 받을 수 있음.

## 돌아가는 방식

```mermaid
flowchart LR
  P[Android 앱] -- "USB / Wi-Fi / Tailscale / Bluetooth" --> D[phone-bridge-daemon.exe]
  D --> C[Windows 클립보드]
  D --> F[사진·다운로드 폴더]
  U[PhoneBridge.exe] -- "루프백 API" --> D
```

데몬이 뒤에서 돌면서 휴대폰과 암호화된 세션 하나를 계속 붙잡고 있음. 연결은 USB, Wi-Fi나 Tailscale, Bluetooth 순으로 고름. Wi-Fi에서는 PC 쪽에서 휴대폰으로 연결을 걸기 때문에 공용 네트워크에서도 Windows 방화벽 허용 창이 안 뜸. 갤러리 앱은 `127.0.0.1`에 열린 API로 데몬과 이야기하는데, 토큰이 없으면 이 API를 못 씀. 안 쓸 때는 갤러리 앱을 꺼 둬도 데몬은 그대로 돎.

## 한계

- Windows 10/11 x86_64에서만 돌아감. Android 앱은 API 26~35(Android 8 이상)에 맞춰 만들었음.
- PC 한 대에 한 번에 붙는 휴대폰은 하나뿐임. 다른 기기가 붙으려 하면 핸드셰이크에서 거절함.
- 세션마다 키를 새로 주고받지 않고, 페어링 때 나눈 256-bit 비밀값을 계속 씀. forward secrecy가 없어서, 그 값이 새면 지난 세션도 함께 위험해짐. 다시 페어링하면 비밀값이 바뀜.
- 페어링 창이 열린 5분 동안 6자리 코드를 본 사람은 누구든 연결할 수 있음. 못 믿을 네트워크라면 HTTP로 APK를 받지 말고 USB로 연결하는 게 맞음.
- 같은 Windows 사용자로 도는 프로그램은 페어링 설정과 API 토큰을 읽을 수 있음. 위협 모델은 [SECURITY.md](SECURITY.md)에 정리해 뒀음.
- 벤치마크 숫자는 PC 한 대에서 잰 값이고, 네트워크를 오가는 시간은 빠져 있음.

## 더 보기

- 전체 기능, 연결 방식 표, 구조 그림, 검증 명령은 [docs/features.ko.md](docs/features.ko.md)에 모아 뒀음.
- 잰 벤치마크와 실행 파일 크기는 [docs/BENCHMARK_REPORT.md](docs/BENCHMARK_REPORT.md)에 있음(영어).
- PB01 암호 사양, 재전송 공격 막는 법, 위협 모델, 취약점 알리는 법은 [SECURITY.md](SECURITY.md)에 있음(영어).
- 설계하면서 내린 결정은 [DECISIONS.md](DECISIONS.md)에 적어 뒀음(영어).
- 저장소 지도와 고치면 안 되는 규칙은 [AGENTS.md](AGENTS.md)에 있음. 기여자와 코딩 에이전트가 보라고 쓴 글임(영어).

## 라이선스

MIT. Copyright (c) 2026 Seokhwan An. 전문은 [LICENSE](LICENSE)에 있음.

<sub>[귀제비](https://wndi1130-dot.github.io/)가 만들었음</sub>
