# Astralis OS — VMware 설치 및 테스트 가이드

이 문서는 **VMware Workstation Pro / Player (Windows·Linux)** 및 **VMware Fusion (macOS x86-64)** 환경에서 `astralis-1.0-x86_64.iso` 이미지를 부팅하고, 가상 하드디스크에 Astralis OS를 설치한 뒤 주요 기능을 검증하는 단계별 안내서입니다.

---

## 1. 사전 준비 (Prerequisites)

- **설치 이미지**: `astralis-1.0-x86_64.iso` (저장소 빌드 시 `dist/astralis-1.0-x86_64.iso` 생성)
- **가상화 소프트웨어**: VMware Workstation Pro / Player 16+ 또는 VMware Fusion (x86-64 호스트 기준)
  > **참고**: Astralis OS는 64비트 **x86-64** 아키텍처 전용 OS입니다. Apple Silicon(ARM64) Mac에서는 VMware Fusion이 x86-64 게스트를 직접 실행하지 않으므로, x86-64 PC의 VMware Workstation/Player 또는 QEMU(`qemu-system-x86_64`) 환경을 사용하세요.

---

## 2. 새 가상머신 권장 설정 (Recommended VM Configuration)

VMware에서 **Create a New Virtual Machine → Custom (고급)** 마법사를 선택한 뒤 아래 권장 사양대로 구성하세요.

| 항목 (Setting) | 권장 설정 (Recommended) | 비고 (Notes) |
|---|---|---|
| **설치 미디어** | `I will install the operating system later` 선택 후 CD/DVD에 `astralis-1.0-x86_64.iso` 연결 | ISO 자동 감지(Easy Install) 방지 |
| **게스트 OS (Guest OS)** | **Other → Other 64-bit** | Astralis SVGA II 드라이버가 `GUEST_OS_OTHER`로 협상 |
| **프로세서 (vCPU)** | **2 ~ 4 vCPU** (1코어당 2~4 프로세서 또는 1 소켓 2~4코어) | 멀티코어 SMP 지원 (1 vCPU도 동작) |
| **메모리 (RAM)** | **2 GB ~ 4 GB** (`2048 MB` ~ `4096 MB`) | 최소 512 MB 이상, 2~4 GB 권장 (96 MiB 커널 힙 + Aero DWM 여유 확보) |
| **가상 디스크 컨트롤러** | **SATA** 또는 **NVMe** *(필수!)* | **SCSI(LSI Logic 등) 선택 금지** — Astralis는 네이티브 **SATA 3 AHCI**, **NVMe**, **IDE** 드라이버 제공 |
| **가상 디스크 용량** | **8 GB 이상** (Single file 또는 Split 모두 가능) | 설치 최소 요구량은 256 MiB 이상이나, A/B 업데이트 및 파일 저장 여유를 위해 8 GB+ 권장 |
| **네트워크 어댑터** | **NAT** (가상 장치: **`e1000`** 기본값, 또는 **`vmxnet3`**) | Astralis는 Intel `e1000`/`e1000e`와 `VMXNET3` 모두 네이티브 지원 |
| **디스플레이 (GPU)** | 기본 **VMware SVGA II** (`Accelerate 3D graphics`는 OFF 권장) | 네이티브 `VMware SVGA II (15AD:0405)` 2D/FIFO 드라이버 자동 활성화 |
| **오디오 (Sound Card)** | 기본 **HD Audio** (`Present`) | Intel HD Audio (`PCI 04:03`) 네이티브 드라이버 지원 |
| **펌웨어 (Firmware Type)** | **UEFI** 또는 **Legacy BIOS** 모두 지원 | **UEFI 선택 시 `Enable secure boot`는 반드시 해제(OFF)** |

### 중요 체크포인트 (생성 직후 VM Settings에서 꼭 확인!)

1. **디스크 컨트롤러 확인**:
   - VMware 마법사가 `Other 64-bit` 기본값으로 SCSI 디스크를 만들 수 있습니다.
   - 반드시 가상 디스크 생성 단계에서 **NVMe** 또는 **SATA**를 선택하세요. 이미 생성했다면 **VM Settings → Hard Disk**를 제거하고 **Add → Hard Disk → SATA 또는 NVMe**로 다시 추가합니다.
2. **펌웨어 및 Secure Boot 설정**:
   - **VM Settings → Options → Advanced → Firmware type**에서 **UEFI** 또는 **BIOS**를 선택합니다.
   - **UEFI**를 사용할 경우 아래의 **`Enable secure boot` 체크를 반드시 해제**하세요 (Astralis `BOOTX64.EFI`는 오픈소스 미서명 EFI 부트로더입니다).
3. **CD/DVD ISO 연결 확인**:
   - **VM Settings → Hardware → CD/DVD (SATA 또는 IDE)** → `Use ISO image file`에서 `astralis-1.0-x86_64.iso`를 지정하고 **`Connect at power on`**에 체크합니다.
4. *(선택)* **네트워크 어댑터 모델 확인 (`.vmx`)**:
   - `Other 64-bit`은 기본적으로 `e1000`을 사용합니다. 필요하면 `.vmx` 파일에서 `ethernet0.virtualDev = "e1000"`(또는 `"vmxnet3"`)으로 명시할 수 있습니다.

---

## 3. `.iso` 부팅 및 Astralis Aero 설치 마법사 진행

가상머신 전원을 켜면 (`Power on this virtual machine`) UEFI 또는 Legacy BIOS 펌웨어가 자동으로 `astralis-1.0-x86_64.iso`를 부팅하여 **Windows Vista/7 스타일 Astralis Aero 설치 마법사**를 시작합니다.

### 단계별 설치 흐름

1. **스플래시 화면 (`Splash`)**:
   - 절차적 Astralis Aurora 배경 위로 빛나는 Astralis 오브와 에메랄드 진행 바가 표시된 뒤 자동으로 다음 단계로 넘어갑니다.
2. **언어 및 시간대 선택 (`Language`)**:
   - **`한국어`** (기본값) 또는 **`English`**를 선택하면 전체 UI가 즉시 전환됩니다.
   - 시간대(`Asia/Seoul (KST +09:00)`, `UTC`, `America/Los_Angeles`)를 선택하고 **다음**을 클릭합니다.
3. **시작 화면 (`Welcome`)**:
   - 우측 상단/창 내부의 펌웨어 배지(`UEFI` 또는 `Legacy BIOS`)가 올바르게 감지되었는지 확인합니다.
   - **`지금 설치 (Install Now)`** 버튼을 클릭합니다.
   - *(참고: 가상 디스크를 포맷하지 않고 OS UI만 먼저 둘러보려면 **`라이브 데스크톱 체험 (Try Live Desktop)`**을 클릭할 수 있습니다.)*
4. **라이선스 동의 (`License`)**:
   - Astralis OS (`MIT / Apache-2.0`) 라이선스 및 주요 기능을 확인하고 동의 체크박스에 체크한 뒤 **다음**을 클릭합니다.
5. **디스크 선택 및 듀얼 부트 파티션 확인 (`DiskSelect`)**:
   - 연결한 가상 디스크가 `SATA3` 또는 `NVMe` 배지 및 용량(예: `8 GiB`)과 함께 목록에 표시됩니다.
   - 설치할 디스크를 선택한 뒤 하단의 **GPT 듀얼 부트 레이아웃 미리보기**를 확인하고 **`포맷 및 설치 (Format & Install)`**를 클릭합니다.
6. **자동 포맷 및 듀얼 부트로더 설치 진행 (`Installing`)**:
   - 에메랄드 글래스 진행 바와 함께 아래 6단계가 자동으로 수행됩니다:
     1. **파티션 구성**: GPT + Protective MBR 듀얼 부트 테이블 생성 (`BIOS Boot` LBA 34..2047, `EFI System Partition`, `AstralisFS` 루트)
     2. **ESP 포맷**: UEFI/VMware 호환 FAT32 (`ASTRALISESP`) 포맷
     3. **부트로더 및 커널 복사**: `BOOTX64.EFI`, `SLOT_A/KERNEL.ELF`, `SLOT_A/INITRD.IMG`, `BOOT.CFG` 기록
     4. **BIOS/UEFI 듀얼 부트 설정**: LBA 0 Protective MBR(`mbr.bin`, `AMBR` 헤더) 및 LBA 34 Stage 2(`bios_stage.bin`, `ASTB` 헤더) 패치 기록
     5. **AstralisFS 시스템 파일 설치**: `/system`, `/apps`, `/etc/*`, `/users/<사용자명>`, 오프라인 업데이트 패키지(`/updates/astralis-1.0.1.aupd`) 구축
     6. **설치 무결성 검증**: Primary/Backup GPT CRC32, `0x55AA`/`AMBR`/`ASTB` 시그니처, 커널·초기 램디스크 섹터 바이트 일치 여부 자체 검증
7. **초기 사용자 및 테마 설정 — OOBE (`Oobe`)**:
   - **사용자 이름**: 원하는 계정을 입력합니다 (실시간 2벌식 한글 입력 지원, 입력창 옆 `한/영` 버튼 또는 `Right Alt` / `한/영` 키로 전환).
   - **컴퓨터 이름**: 호스트명을 설정합니다 (기본값: `ASTRALIS-PC`).
   - **Aero Glass 테마 선택**: 6종 테마(`스카이 블루`, `프로스트`, `오로라`, `그래파이트`, `에메랄드`, `루비`)를 클릭할 때마다 배경화면과 유리 프레임 색상이 즉시 미리보기로 반영됩니다.
   - **자동 업데이트** 옵션을 확인하고 완료 버튼을 클릭합니다.
8. **설치 완료 (`Complete`)**:
   - 설치 완료 카드가 나타나면 **`지금 다시 시작 (Restart Now)`** 또는 **종료 (Shutdown)**를 선택합니다.

---

## 4. `.iso` 연결 해제 및 설치된 하드디스크로 재부팅

설치가 완료된 뒤 다시 Live ISO 설치 화면으로 진입하지 않도록 가상 CD/DVD의 ISO 연결을 해제해야 합니다.

1. 가상머신이 재부팅되기 직전(또는 전원 종료 후), VMware 상단 메뉴에서 **VM → Settings (또는 Removable Devices → CD/DVD → Disconnect)**를 엽니다.
2. **Hardware → CD/DVD (SATA/IDE)** 항목에서:
   - **`Connected`** 체크 해제
   - **`Connect at power on`** 체크 해제
3. **OK**를 눌러 저장한 뒤 가상머신을 부팅(재시작)합니다.
4. 설치된 가상 하드디스크(SATA/NVMe)에서 Astralis OS가 `SLOT_A (v1.0.0)`로 부팅되며 **Aero 로그인 화면**이 나타납니다.
5. OOBE에서 만든 사용자 계정을 클릭(또는 `Enter`)하여 로그인하면 **Windows 7 스타일 Astralis Aero 데스크톱**으로 진입합니다.

> **듀얼 부트 전환 팁**: Astralis 설치 엔진은 단일 디스크에 **UEFI(`BOOTX64.EFI`)**와 **Legacy BIOS(`mbr.bin` + `bios_stage.bin`)**를 모두 설치합니다. 가상머신 전원을 끈 뒤 **VM Settings → Options → Advanced → Firmware type**을 `UEFI ↔ BIOS`로 바꿔 부팅해도 동일한 설치 디스크와 사용자 데이터가 그대로 유지됩니다!

---

## 5. 설치 후 기능별 확인 포인트 (Post-Install Verification Checklist)

데스크톱에 진입한 뒤 아래 5가지 핵심 포인트를 순서대로 확인해 보세요.

### 5.1 VMware SVGA II 실시간 해상도 전환

1. 작업 표시줄 또는 시작 메뉴에서 **`제어판 (Control Panel)`**을 실행합니다.
2. **`디스플레이 및 언어 (Display & Language)`** 탭으로 이동합니다.
3. 지원 해상도 목록(`1024×768`, `1280×720`, `1280×800`, `1440×900`, `1600×900`, `1920×1080` 등) 중 원하는 해상도를 선택하고 **적용** 버튼을 클릭합니다.
4. **확인 포인트**: 네이티브 **VMware SVGA II** 드라이버가 FIFO 레지스터를 재설정하여 재부팅 없이 즉시 해상도가 전환되고, Aurora 배경화면·작업 표시줄·창 레이아웃이 깔끔하게 재배치됩니다.

### 5.2 `vmmouse` 끊김 없는 1:1 절대 좌표 커서

1. 별도의 VMware Tools를 설치하지 않은 상태에서 마우스 커서를 VMware 창 안팎으로 자유롭게 이동해 보세요.
2. **확인 포인트**: Astralis의 네이티브 **`vmmouse`** 드라이버(`0x5658` 백도어 프로토콜)가 자동 활성화되어, `Ctrl+Alt`로 마우스 캡처를 해제할 필요 없이 호스트 커서와 게스트 커서가 1:1로 어긋남 없이 매끄럽게 추적됩니다.

### 5.3 장치 관리자 (`장치 관리자 / Device Manager`) 하드웨어 확인

1. 시작 메뉴(좌측 하단 Astralis 시작 오브 클릭 또는 `Win` 키)에서 **`장치 관리자`**를 실행합니다.
2. 좌측 하드웨어 트리에서 7개 카테고리를 펼쳐 VMware 가상 하드웨어가 네이티브로 인식되었는지 확인합니다:
   - **프로세서 (CPU)**: 할당한 vCPU 코어 수, CPUID 기능(SSE/AVX/PAT 등)
   - **메모리 (Memory)**: SMBIOS 인식 RAM 용량 및 커널 힙 상태
   - **디스플레이 어댑터 (GPU)**: `VMware SVGA II (15AD:0405)`, 현재 해상도, VRAM/PAT WC 상태
   - **저장소 (Storage)**: 연결한 `SATA3 AHCI` 또는 `NVMe` 디스크 모델·용량·파티션 정보
   - **메인보드 및 시스템 장치 (System & PCIe)**: PCIe 장치 목록 및 칩셋 정보
   - **네트워크 어댑터 (Network)**: `Intel e1000` (또는 `VMXNET3`), MAC 주소 및 IPv4 설정
   - **오디오 (Audio)**: `Intel HD Audio (04:03)` 컨트롤러
3. *(선택)* **`Astralis 터미널`**을 열어 `lscpu`, `lspci`, `lsblk`, `mem`, `ifconfig`, `dmesg` 명령어로 동일한 하드웨어 상세 정보를 CLI에서도 확인할 수 있습니다.

### 5.4 한/영 실시간 UI 전환 및 2벌식(KS X 5002) 한글 입력

1. **`메모장 (Notepad)`**을 실행합니다 (또는 시작 메뉴 하단 검색창 클릭).
2. **한/영 입력 모드 전환 방법** (세 가지 중 편한 방식 사용):
   - 한국어 106키 키보드의 **`한/영`** 키 (`0xF2`)
   - 일반 US/노트북 키보드의 **`Right Alt`** 키 (`0xE0 0x38` — VMware에서도 안정적으로 전달됨)
   - 메모장/작업표시줄의 **`한` / `EN`** 배지 클릭
3. **2벌식 한글 조합 확인**:
   - 일반 음절, 쌍자음(`Shift`+`ㅂㅈㄷㄱㅅ`), 복합 모음(`ㅘ`, `ㅙ`, `ㅝ`, `ㅢ`), 복합 받침(`닭`, `삶`) 입력 및 후속 모음 입력 시 종성 자동 분리(예: `닭` + `ㅏ` → `달가`) 확인.
   - 조합 중 `Backspace` 입력 시 완성 음절이 한 번에 지워지지 않고 자모 단위로 단계별 분해되는지 확인.
   - `Ctrl+S`로 저장한 파일이 재부팅 후에도 AstralisFS에 유지되는지 `파일 탐색기` 또는 `메모장`에서 확인.
4. **전체 OS 언어 즉시 전환**:
   - `제어판 → 디스플레이 및 언어` 또는 작업 표시줄 시스템 트레이의 언어 토글을 클릭해 OS 전체 메뉴·창 제목·앱 UI가 **`한국어 ↔ English`**로 재부팅 없이 즉시 전환되는지 확인합니다.

### 5.5 제어판 Aero 글래스 테마 및 서명 기반 A/B 자동 업데이트 테스트

#### A. Aero Glass 개인 설정 & 창 관리

1. **`제어판 → 개인 설정 (Personalization)`** 탭에서:
   - 6종 글래스 테마(`스카이 블루`, `프로스트`, `오로라`, `그래파이트`, `에메랄드`, `루비`)를 클릭해 즉시 색상 변경 확인.
   - **블러 반경 (`0..14`)** 및 **유리 투명도 (`80..240`)** 슬라이더를 드래그해 실시간 프로스트 블러 강도 변화를 확인합니다.
2. 열린 창 제목 표시줄을 화면 좌/우 가장자리나 상단으로 드래그해 **Aero Snap**을 테스트하고, 작업 표시줄 맨 오른쪽의 **바탕 화면 보기(Aero Peek)** 영역에 커서를 올려보세요.

#### B. Ed25519 + SHA-256 서명 기반 A/B 슬롯 자동 업데이트 테스트

Astralis 설치 시 오프라인 테스트용 서명 업데이트 패키지(`/updates/astralis-1.0.1.aupd`)가 디스크에 함께 스테이징됩니다.

1. **`제어판 → 자동 업데이트 (Auto Update)`** 탭(또는 시작 메뉴의 **`Astralis 자동 업데이트`** 앱)을 엽니다.
2. 현재 상태를 확인합니다:
   - 현재 버전: `1.0.0`
   - 펌웨어: `UEFI` 또는 `BIOS`
   - 활성 부트 슬롯: **`SLOT_A`**
   - 보안 배지: `Ed25519 + SHA-256` 서명 검증 활성화
3. **`로컬 .aupd 패키지 적용 (Apply Local .aupd)`** 버튼을 클릭합니다.
   - 커널 업데이터가 `/updates/astralis-1.0.1.aupd`의 **Ed25519 디지털 서명**과 **SHA-256 해시**를 검증한 뒤, 현재 실행 중인 `SLOT_A`를 건드리지 않고 비활성 슬롯 **`SLOT_B`**에 원자적으로 기록하고 부트 메타데이터(`BOOT.CFG` / `ASTB` 헤더)를 전환합니다.
4. 완료 후 **`지금 설치 및 재부팅`**(또는 시작 메뉴의 **`다시 시작`**)을 클릭해 재부팅합니다.
5. 재부팅 후 다시 **`제어판 → 자동 업데이트`** (또는 터미널에서 `update status`)를 열어:
   - 버전이 **`1.0.1`**로 상승하고,
   - 활성 슬롯이 **`SLOT_B`**로 전환 및 정상 부팅 확정(`Confirmed`)되었는지 확인합니다!
   - *(만약 업데이트 슬롯이 손상되어 부팅에 실패할 경우, 부트로더 워치독 카운터가 만료되면서 자동으로 기존 정상 슬롯인 `SLOT_A`로 롤백됩니다.)*

---

## 6. 자주 겪는 문제 해결 (Troubleshooting)

| 증상 (Symptom) | 원인 및 해결 방법 (Cause & Fix) |
|---|---|
| **설치 마법사 디스크 목록이 비어 있음** | 가상 디스크가 **SCSI** 컨트롤러로 생성된 경우입니다. VM Settings에서 기존 SCSI 디스크를 제거하고 **SATA** 또는 **NVMe** 컨트롤러로 새 디스크를 추가하세요. |
| **UEFI 모드에서 부팅이 거부되거나 보안 경고 발생** | **VM Settings → Options → Advanced**에서 **`Enable secure boot`** 체크를 해제(OFF)하세요. |
| **재부팅했는데 설치 화면이 다시 나타남** | CD/DVD에 `astralis-1.0-x86_64.iso`가 여전히 연결되어 있습니다. **CD/DVD → `Connected` 및 `Connect at power on` 해제** 후 재부팅하세요. |
| **한/영 키를 눌러도 호스트 OS의 한/영이 바뀜** | 호스트 OS(Windows/Linux)가 물리 `한/영` 키를 가로챌 수 있습니다. 대신 **`Right Alt`** 키를 누르거나 앱/작업 표시줄의 **`한`/`EN`** 버튼을 클릭하세요. |
| **네트워크가 연결되지 않음 (`ifconfig`에 어댑터 없음)** | VM Settings에서 네트워크 어댑터가 **Connected (NAT)** 상태인지 확인하고, `.vmx`에서 `ethernet0.virtualDev = "e1000"` 또는 `"vmxnet3"`를 사용하세요. |
| **마우스 커서가 화면과 어긋남** | VMware **Preferences → Input → Optimize mouse for games**가 강제로 Relative 모드로 고정되어 있지 않은지 확인하세요(기본 `Automatic` 권장). |
