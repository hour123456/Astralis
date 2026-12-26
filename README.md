# Astralis OS

> **100% Pure Rust x86-64 베어메탈 운영체제 — Dual BIOS/UEFI 네이티브 부트로더, Windows Vista/7 감성의 Aero Glass UI, 한국어/영어 이중언어 + 2벌식 한글 IME, 서명 기반 A/B 원자적 자동 업데이트, 하이브리드 `.iso` 설치 시스템**

[![Version](https://img.shields.io/badge/version-1.0.0-0ea5e9.svg)](#)
[![Architecture](https://img.shields.io/badge/arch-x86__64-2563eb.svg)](#)
[![Rust](https://img.shields.io/badge/Rust-100%25%20no__std-f97316.svg)](#)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-10b981.svg)](#)

---

## 1. 개요 (Overview)

**Astralis OS**는 부트로더부터 커널, 하드웨어 드라이버, 저널링 파일시스템, TCP/IP 네트워크 스택, Windows Vista/7 스타일의 Aero Glass 컴포지터, 한글 입력기, 서명 기반 A/B 자동 업데이터, 그리고 베어메탈 설치 프로그램까지 전 계층을 **순수 Rust(`#![no_std]`)**로 직접 구현한 64비트 x86-64 운영체제입니다.

### 핵심 특징 (Key Highlights)

- **100% Pure Rust x86-64 커널 & 드라이버**: 외부 런타임 크레이트에 의존하지 않는 독립형 `no_std` 워크스페이스로 설계되었으며, x86-64 상위 반주소(Higher-Half, `0xFFFF_FFFF_8000_0000`) 커널과 HHDM(Higher-Half Direct Map) 메모리 모델을 사용합니다.
- **Dual BIOS / UEFI 네이티브 부트로더**:
  - `boot-uefi` (`BOOTX64.EFI`): 순수 Rust UEFI 64비트 부트로더 (GOP 프레임버퍼, 메모리 맵, ACPI/SMBIOS 테이블 전달, FAT32 ESP에서 `SLOT_A`/`SLOT_B` ELF64 커널 및 `INITRD.IMG` 로드).
  - `boot-bios` (`mbr.bin` + `bios_stage.bin`): 16비트 Real Mode 인라인 어셈블리 + 64비트 Long Mode 전환 부트로더 (El Torito CD/ISO 부팅과 GPT + Protective MBR 설치 디스크 부팅 모두 지원).
- **Windows Vista/7 Aero Glass UI (`aero-wm` + `aero-desktop` + `aero-apps`)**:
  - 실시간 프로스트 블러(Frosted Glass Blur), 절차적 Astralis Aurora 배경화면, 6종 글래스 테마(`스카이 블루`, `프로스트`, `오로라`, `그래파이트`, `에메랄드`, `루비`), 더티-렉트(Dirty-Rect) 최적화 컴포지터, Aero Snap, Aero Peek.
  - 로그인 화면, 광택 작업 표시줄, 시작 오브(Start Orb), 실시간 한/영 검색을 지원하는 2단 시작 메뉴, 시스템 트레이, 그리고 내장 데스크톱 앱(`파일 탐색기`, `Astralis 터미널`, `작업 관리자`, `장치 관리자`, `제어판`, `Astralis 자동 업데이트`, `메모장`, `계산기`).
- **한국어/영어(KR/EN) 완전 이중언어 + 2벌식 한글 IME**:
  - `fontbake` 도구로 NanumGothic TrueType 글꼴을 4배 슈퍼샘플링 안티앨리어싱 비트맵 아틀라스(`assets/astralis_font.afnt`, 14/16/22px)로 베이킹하여 선명한 한글·영문 렌더링 제공.
  - KS X 5002 표준 2벌식 한글 입력기(`HangulIme`): 초성 19자(쌍자음 포함), 중성 21자(복합 모음 포함), 종성 27자(복합 받침 11종 포함), 후속 모음 입력 시 자동 종성 분리, `Backspace` 단계별 자모 분해, `한/영` 키(`0xF2`) 및 `Right Alt` 키 즉시 전환.
- **서명 기반 A/B 원자적 자동 업데이터 (`astralis-updater`)**:
  - 순수 Rust `no_std` **Ed25519** 서명 검증 + **SHA-256** 무결성 검증.
  - 오프라인 서명 패키지(`.aupd`) 적용 및 네이티브 TCP/IP + HTTP/1.1 스택을 통한 원격 `manifest.json` 업데이트 확인.
  - `SLOT_A` / `SLOT_B` 이중 부트 슬롯 전환 및 부팅 실패 시 부트로더 워치독 자동 롤백.
- **완전한 베어메탈 하이브리드 `.iso` 설치 프로그램 (`aero-installer` + `mkiso`)**:
  - 단일 하이브리드 이미지(`dist/astralis-1.0-x86_64.iso`)로 UEFI와 Legacy BIOS 시스템 모두에서 부팅 가능.
  - Windows 7 스타일 설치 마법사로 대상 디스크 감지, GPT + Protective MBR 듀얼 부트 파티셔닝, FAT32 ESP(`ASTRALISESP`) 포맷, AstralisFS 루트 파일시스템 구축, OOBE(사용자/호스트명/테마/자동 업데이트) 설정, 설치 무결성 자체 검증까지 원스톱으로 수행.

---

## 2. 지원 하드웨어 및 네이티브 드라이버 (Supported Hardware & Native Drivers)

| 서브시스템 (Subsystem) | 지원 하드웨어 및 표준 (Supported Hardware & Standards) | 담당 크레이트 (Crate) |
|---|---|---|
| **CPU (x86-64)** | **Intel 2세대 Core (Sandy Bridge) 이상 / AMD FX (Bulldozer) 이상**<br>CPUID 토폴로지·기능 검증, SSE/AVX/SMEP/NX/FSGSBASE, `IA32_PAT` Write-Combining(WC), GDT/IDT, LAPIC/x2APIC, IOAPIC, HPET/TSC, 멀티코어 SMP, `SYSCALL`/`SYSRET` | [`kernel-arch`](crates/kernel-arch) |
| **메모리 (RAM)** | **DDR3 / DDR3L / DDR3U / DDR4 / LPDDR4 / DDR5 / LPDDR5**<br>DMTF SMBIOS Type 17 DIMM 파서, Physical Buddy Frame Allocator, 4-레벨 페이징(4 KiB / 2 MiB / PAT WC), 슬랩(Slab) + 병합 프리리스트 커널 힙 | [`kernel-mm`](crates/kernel-mm) |
| **GPU 계층형 디스플레이 스택** | **Tier 1**: **VMware SVGA II** (`15AD:0405`) — `SVGA_ID_2` FIFO 링, `SVGA_CMD_UPDATE` 더티-렉트, 알파 하드웨어 커서, 동적 32bpp 모드 전환(`800×600`~`2560×1440`)<br>**Tier 2**: **Bochs / QEMU BGA** (`1234:1111`) · **VirtualBox BGA** (`80EE:BEEF`) — VBE DISPI 실시간 모드 전환(`800×600`~`1920×1080`)<br>**Tier 3**: **UEFI GOP / Legacy BIOS VBE** 선형 프레임버퍼 + **PAT WC** + 64-bit/SSE2 블리팅<br>**PCIe 벤더 모듈 (`pcie_vendors`)**: **NVIDIA** GTX 600(Kepler)~RTX 50(Blackwell) (`NV_PMC_BOOT_0`/`BOOT_42`·BAR1), **AMD Radeon** HD 7000(GCN 1)~RX 9000(RDNA 4) (`MM_CONFIG_MEMSIZE`), **Intel** HD 2000/3000(Sandy Bridge)~Arc Battlemage(BAR/GGC) 디스커버리 및 텔레메트리 | [`drivers-gpu`](crates/drivers-gpu) |
| **스토리지 & 파티션** | **SATA 1/2/3 AHCI + SATAPI** (HDD/SSD/CD-ROM), **NVMe PCIe SSD**, **Legacy IDE / ATA / ATAPI**, RAM Disk<br>**GPT + Protective MBR** 듀얼 부트 파티션 엔진 (IEEE 802.3 CRC32 일관성 검증) | [`drivers-storage`](crates/drivers-storage) |
| **파일시스템** | **AstralisFS** (저널링 루트 FS), **FAT32** (읽기/쓰기 및 FATGEN103/UEFI 호환 포맷터), **ISO-9660 + Rock Ridge**, VFS (`/dev`, `/proc`, `/tmp`) | [`astralis-fs`](crates/astralis-fs) |
| **메인보드 칩셋 & 플랫폼** | **Intel H61 / P67 / Z68·Z67 (6-Series PCH)** ~ 600/700-Series(Z690/Z790), Q35/ICH9/440FX·440BX<br>**AMD 900-Series (970 / 990FX / SB950)** ~ AM4/AM5 (B550/X570)<br>**ACPI** (RSDP/XSDT/FADT/MADT/MCFG/HPET 및 전원 종료), **PCIe ECAM + Legacy PCI** + MSI, **CMOS RTC** | [`drivers-platform`](crates/drivers-platform) |
| **입력 장치 (HID)** | **USB 3.0+ xHCI / USB 2.0 EHCI** (`USBLEGSUP` BIOS 핸드오프 & HID Boot-Protocol 키보드/마우스)<br>**PS/2 키보드/마우스** (한국어 106키 `0xF2` · `Right Alt` 한/영 키 매핑)<br>**VMware `vmmouse`** (`0x5658` 백도어 절대 좌표 포인터 — CPUID 하이퍼바이저 체크로 베어메탈 안전 격리) | [`drivers-platform`](crates/drivers-platform) |
| **네트워크 & TCP/IP** | **Intel e1000 / e1000e**, **Realtek RTL8168/8111/8136/8169/8125**, **VMware VMXNET3**, Loopback<br>순수 Rust `no_std` **Ethernet / ARP / IPv4 / ICMP / UDP / DHCP / DNS / TCP / HTTP/1.1** 스택 | [`drivers-net`](crates/drivers-net) |
| **오디오** | **Intel HD Audio (`PCI 04:03`)** (BAR0 MMIO, CORB/RIRB DMA, 48 kHz 16-bit 스테레오 BDL 스트리밍) + **8254 PIT PC Speaker** 폴백 + 고정소수점 프로시저럴 PCM 사운드 신시사이저 | [`drivers-audio`](crates/drivers-audio) |

---

## 3. 워크스페이스 크레이트 아키텍처 (Workspace Architecture)

```text
Astralis/
├── Cargo.toml                  # Rust Workspace (18 members + 3 standalone bare-metal/UEFI targets)
├── assets/
│   └── astralis_font.afnt      # NanumGothic 안티앨리어싱 한/영 비트맵 폰트 아틀라스 (14/16/22px)
├── dist/
│   └── astralis-1.0-x86_64.iso # mkiso가 생성하는 듀얼 UEFI + Legacy BIOS 하이브리드 ISO
├── docs/
│   └── VMWARE_GUIDE.md         # VMware Workstation Pro / Player / Fusion 단계별 설치·테스트 가이드
├── crates/
│   ├── boot-uefi/              # [standalone: x86_64-unknown-uefi] UEFI 부트로더 (BOOTX64.EFI)
│   ├── boot-bios/              # [standalone: x86_64-unknown-none] Legacy BIOS 부트로더 (mbr.bin, bios_stage.bin)
│   ├── astralis-kernel/        # [standalone: x86_64-unknown-none] 64-bit Higher-Half 커널 바이너리 (KERNEL.ELF)
│   ├── astralis-abi/           # 공통 no_std ABI 계약 (BootInfo, ELF64 파서, HAL 트레이트, 동기화)
│   ├── astralis-font/          # .afnt 안티앨리어싱 한/영 비트맵 폰트 렌더러 및 폴백 글리프
│   ├── kernel-arch/            # x86-64 CPUID, SIMD/AVX, PAT, GDT/IDT, LAPIC/IOAPIC, HPET/TSC, SMP, SYSCALL
│   ├── kernel-mm/              # Buddy Frame Allocator, 4-레벨 페이징(PAT WC), Slab 힙, SMBIOS DDR3/4/5 파서
│   ├── kernel-sched/           # 선점형 SMP 스케줄러, 프로세스/스레드, IPC 채널, 타이머, dmesg 링버퍼
│   ├── drivers-platform/       # ACPI, PCIe ECAM, 칩셋 DB, CMOS RTC, PS/2, VMware vmmouse, USB xHCI/EHCI
│   ├── drivers-gpu/            # GOP/VBE+PAT WC, VMware SVGA II, Bochs BGA, NVIDIA/AMD/Intel PCIe GPU 모듈
│   ├── drivers-storage/        # SATA 3 AHCI/SATAPI, NVMe, IDE/ATA/ATAPI, GPT/MBR 듀얼 부트 파티션 엔진
│   ├── drivers-net/            # Intel e1000/e1000e, RTL8168, VMXNET3 드라이버 + 순수 Rust TCP/IP/HTTP 스택
│   ├── drivers-audio/          # Intel HD Audio (04:03), PC Speaker 폴백, 48 kHz PCM 신시사이저
│   ├── astralis-fs/            # VFS, 저널링 AstralisFS, FAT32 R/W+포맷터, ISO-9660+Rock Ridge, MemFS
│   ├── astralis-updater/       # 순수 Rust Ed25519 + SHA-256 검증기, .aupd 번들, A/B 슬롯 롤백 엔진
│   ├── aero-wm/                # AeroDwm 글래스 컴포지터, 프로스트 블러, Aero Snap, i18n, 2벌식 한글 IME
│   ├── aero-installer/         # Windows 7 스타일 베어메탈 설치 마법사 및 듀얼 부트 디스크 설치 엔진
│   ├── aero-desktop/           # Aero 로그인 화면, 작업 표시줄, 시작 오브, 2단 시작 메뉴, Aero Peek
│   └── aero-apps/              # 내장 앱 (탐색기, 터미널, 작업/장치 관리자, 제어판+업데이터, 메모장, 계산기)
└── tools/
    ├── fontbake/               # 호스트 빌드 도구: TTF -> .afnt 안티앨리어싱 폰트 아틀라스 생성
    └── mkiso/                  # 호스트 빌드 도구: 듀얼 UEFI + Legacy BIOS 하이브리드 ISO 및 INITRD 조립
```

### 계층 구조 요약 (Layered Architecture)

```text
+-----------------------------------------------------------------------------+
|  Aero User Experience: aero-desktop · aero-apps · aero-installer            |
+-----------------------------------------------------------------------------+
|  Compositor & Text: aero-wm (AeroDwm, Glass Blur, i18n, 2-Beolsik IME)      |
|                     astralis-font (.afnt KR/EN Anti-Aliased Renderer)       |
+-----------------------------------------------------------------------------+
|  OS Services: astralis-fs (VFS, AstralisFS, FAT32, ISO-9660)                |
|               astralis-updater (Ed25519, SHA-256, .aupd, A/B Slot Manager)  |
+-----------------------------------------------------------------------------+
|  Native Drivers: drivers-gpu · drivers-storage · drivers-net                |
|                  drivers-audio · drivers-platform                           |
+-----------------------------------------------------------------------------+
|  Core Kernel: astralis-kernel -> kernel-sched · kernel-mm · kernel-arch     |
|               astralis-abi (BootInfo, ELF64, HAL Traits)                    |
+-----------------------------------------------------------------------------+
|  Dual Bootloaders: boot-uefi (BOOTX64.EFI) | boot-bios (mbr + bios_stage)   |
+-----------------------------------------------------------------------------+
```

> **참고 (`[workspace].exclude`)**: `crates/boot-uefi`(`x86_64-unknown-uefi`), `crates/boot-bios`(`x86_64-unknown-none`, 커스텀 링커 스크립트), `crates/astralis-kernel`(`x86_64-unknown-none`, 커스텀 `linker.ld`)은 각각 전용 타깃 트리플과 링커 설정으로 빌드되므로 루트 `Cargo.toml`의 `exclude`에 지정되어 있으며, `cargo run --release -p mkiso` 실행 시 자동으로 모두 릴리스 빌드됩니다.

### 내장 데스크톱 애플리케이션 및 셸 명령어 (Built-in Apps & Shell)

- **데스크톱 앱 (`aero-desktop` / `aero-apps`)**: `파일 탐색기 (Explorer)`, `Astralis 터미널 (Terminal)`, `작업 관리자 (Task Manager)`, `장치 관리자 (Device Manager)`, `제어판 (Control Panel)`, `Astralis 자동 업데이트 (Auto-Update)`, `메모장 (Notepad)`, `계산기 (Calculator)`.
- **터미널 주요 내장 명령어**: `help`, `ls`, `cd`, `pwd`, `cat`, `mkdir`, `touch`, `write`, `rm`, `uname`, `date`, `ps`, `mem`, `lscpu`, `lspci`, `lsblk`, `dmesg`, `ifconfig`, `ping`, `update status|check|apply`, `lang`, `theme`, `reboot`, `shutdown`.

---

## 4. 빌드, 테스트 및 ISO 생성 (Build, Test & ISO Packaging)

### 사전 요구 사항 (Prerequisites)

Ubuntu / Debian 계열 Linux 개발 환경 기준:

```bash
# 1. Rust bare-metal 및 UEFI 타깃 추가
rustup target add x86_64-unknown-none x86_64-unknown-uefi

# 2. ISO 조립, 바이너리 추출, QEMU/UEFI 실행 도구 설치
sudo apt-get update
sudo apt-get install -y binutils xorriso qemu-system-x86 ovmf
```

### 단위 테스트 및 크로스 컴파일 검사 (Unit Tests & Bare-Metal Check)

```bash
# 전체 워크스페이스 단위 테스트 실행
cargo test --workspace

# 경고 없는 엄격 모드 단위 테스트
RUSTFLAGS="-D warnings" cargo test --workspace

# 모든 no_std 크레이트 x86_64-unknown-none 베어메탈 크로스 컴파일 검사
RUSTFLAGS="-D warnings" cargo check \
  --target x86_64-unknown-none \
  --workspace \
  --exclude fontbake \
  --exclude mkiso
```

### 하이브리드 `.iso` 이미지 생성 (Build Dual BIOS/UEFI Hybrid ISO)

```bash
# boot-uefi, boot-bios(mbr.bin + bios_stage.bin), astralis-kernel을 릴리스 빌드하고
# INITRD.IMG, EFIBOOT.IMG, 서명된 v1.0.1 샘플 .aupd를 포함해 dist/astralis-1.0-x86_64.iso 생성
cargo run --release -p mkiso
```

주요 `mkiso` 옵션:
- `--out <PATH>`: 출력 ISO 경로 지정 (기본값: `dist/astralis-1.0-x86_64.iso`)
- `--skip-cargo-build`: 기존 빌드된 부트로더/커널 아티팩트를 그대로 재패키징
- `--font <PATH>`: 사용자 정의 `.afnt` 폰트 아틀라스 경로 지정 (기본값: `assets/astralis_font.afnt`)

> **폰트 아틀라스 재생성 (선택)**: `fonts-nanum` 패키지가 설치된 환경에서 `cargo run --release -p fontbake`로 `assets/astralis_font.afnt`를 재생성할 수 있습니다.

---

## 5. QEMU에서 실행 및 설치 테스트 (Running in QEMU)

### 5.1 가상 디스크 생성 (Create a Target Virtual Disk)

```bash
# 설치 대상 빈 가상 디스크 생성 (예: 256 MiB 또는 8 GiB qcow2)
qemu-img create -f qcow2 astralis_disk.qcow2 8G
```

### 5.2 UEFI (OVMF) + NVMe SSD + 4-Core SMP + VMware SVGA II + e1000

```bash
# OVMF NVRAM 변수 파일 로컬 복사
cp /usr/share/OVMF/OVMF_VARS_4M.fd ./OVMF_VARS.fd

# (1단계) Live ISO로 부팅하여 NVMe SSD에 설치
qemu-system-x86_64 \
  -M q35 -m 2G -smp 4 \
  -vga vmware \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
  -drive if=pflash,format=raw,file=./OVMF_VARS.fd \
  -device ich9-ahci,id=ahci \
  -drive id=cd,file=dist/astralis-1.0-x86_64.iso,if=none,media=cdrom \
  -device ide-cd,drive=cd,bus=ahci.0 \
  -drive id=nvme0,file=astralis_disk.qcow2,if=none \
  -device nvme,drive=nvme0,serial=ASTRNVME01 \
  -device e1000,netdev=n0 -netdev user,id=n0 \
  -device intel-hda -device hda-duplex \
  -serial stdio

# (2단계) 설치 완료 후 ISO를 제거하고 설치된 NVMe SSD로 부팅
qemu-system-x86_64 \
  -M q35 -m 2G -smp 4 \
  -vga vmware \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd \
  -drive if=pflash,format=raw,file=./OVMF_VARS.fd \
  -drive id=nvme0,file=astralis_disk.qcow2,if=none \
  -device nvme,drive=nvme0,serial=ASTRNVME01 \
  -device e1000,netdev=n0 -netdev user,id=n0 \
  -device intel-hda -device hda-duplex \
  -serial stdio
```

### 5.3 Legacy BIOS + SATA 3 AHCI + VMware SVGA II

```bash
# (1단계) Legacy BIOS El Torito CD-ROM으로 부팅하여 SATA 디스크에 설치
qemu-system-x86_64 \
  -M q35 -m 2G -smp 2 \
  -vga vmware \
  -device ich9-ahci,id=ahci \
  -drive id=cd,file=dist/astralis-1.0-x86_64.iso,if=none,media=cdrom \
  -device ide-cd,drive=cd,bus=ahci.0 \
  -drive id=disk0,file=astralis_disk.qcow2,if=none \
  -device ide-hd,drive=disk0,bus=ahci.1 \
  -boot d \
  -device e1000,netdev=n0 -netdev user,id=n0 \
  -serial stdio

# (2단계) 설치 완료 후 ISO를 제거하고 설치된 SATA 디스크(MBR + GPT BIOS Boot)로 부팅
qemu-system-x86_64 \
  -M q35 -m 2G -smp 2 \
  -vga vmware \
  -device ich9-ahci,id=ahci \
  -drive id=disk0,file=astralis_disk.qcow2,if=none \
  -device ide-hd,drive=disk0,bus=ahci.0 \
  -boot c \
  -device e1000,netdev=n0 -netdev user,id=n0 \
  -serial stdio
```

> **참고 (헤드리스·시리얼 자동화)**: `-serial stdio` 연결 시 COM1(`0x3F8`, 115200 8N1)을 통해 `PING`, `DUMP_STATE`, `AUTO_INSTALL 0`, `ENTER_LIVE`, `LOGIN`, `OPEN_APP <name>`, `TERM_CMD <cmd>`, `APPLY_UPDATE_LOCAL`, `SET_LANG ko|en`, `SET_THEME sky|frost|aurora|graphite|emerald|ruby`, `REBOOT`, `SHUTDOWN` 명령을 비차단(non-blocking)으로 입력할 수 있습니다.
> Linux 호스트에서 KVM 가속이 가능한 경우 `-enable-kvm -cpu host` 옵션을 추가하면 더욱 빠르게 동작합니다.

---

## 6. VMware에서 테스트하기 (Testing in VMware)

**VMware Workstation Pro / Player / Fusion**에서 `astralis-1.0-x86_64.iso`를 설치하고 VMware SVGA II 해상도 전환, `vmmouse` 1:1 커서, 2벌식 한글 입력, Aero 테마, A/B 자동 업데이트를 체험하는 전체 절차는 전용 가이드를 참고하세요:

- 👉 **[VMware 설치 및 테스트 가이드 (`docs/VMWARE_GUIDE.md`)](docs/VMWARE_GUIDE.md)**

---

## 7. 라이선스 (License)

Astralis OS는 **MIT License** 또는 **Apache License, Version 2.0** 중 선택하여 사용할 수 있습니다 (`MIT OR Apache-2.0`).
