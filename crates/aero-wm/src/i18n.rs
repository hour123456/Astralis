//! Bilingual Korean (`한국어`) & English localization library (`i18n`) for Astralis OS.
//!
//! Covers all OS screens: Installer wizard, Login, Aero Desktop, Start Menu, Taskbar, Power menu,
//! File Explorer, Terminal, Task Manager, Device Manager, Control Panel, A/B Auto-Update,
//! Notepad, Calculator, and system dialogs.

use astralis_abi::Language;

/// Localization keys across all Astralis OS UI shells and built-in applications.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextKey {
    // --- Branding & Common Controls ---
    OsName,
    OsTagline,
    BtnNext,
    BtnBack,
    BtnCancel,
    BtnOk,
    BtnApply,
    BtnClose,
    BtnRefresh,
    BtnSave,
    BtnOpen,
    BtnDelete,
    BtnNew,
    BtnInstall,
    BtnFinish,
    BtnRestartNow,
    BtnTryLive,
    Yes,
    No,
    StatusReady,
    StatusLoading,
    StatusError,
    StatusSuccess,

    // --- Installer Wizard ---
    InstallerTitle,
    InstallerStepLanguage,
    InstallerStepWelcome,
    InstallerStepLicense,
    InstallerStepDisk,
    InstallerStepProgress,
    InstallerStepOobe,
    InstallerStepComplete,
    InstallerSelectLangPrompt,
    InstallerKeyboardLayout,
    InstallerAcceptLicense,
    InstallerLicenseBody,
    InstallerDiskWarning,
    InstallerNoDiskFound,
    InstallerStagePartition,
    InstallerStageFormat,
    InstallerStageCopy,
    InstallerStageBootloader,
    InstallerStageConfig,
    InstallerUsernameLabel,
    InstallerHostnameLabel,
    InstallerPasswordLabel,
    InstallerThemeLabel,
    InstallerCompleteSubtitle,

    // --- Login, Desktop & Taskbar ---
    LoginWelcome,
    LoginEnterPassword,
    LoginSignIn,
    DesktopComputer,
    DesktopExplorer,
    DesktopTerminal,
    DesktopControlPanel,
    DesktopNotepad,
    DesktopTaskManager,
    DesktopDeviceManager,
    DesktopCalculator,
    DesktopUpdater,
    TaskbarStart,
    TaskbarShowDesktop,
    TaskbarNetworkConnected,
    TaskbarNetworkOffline,
    TaskbarVolume,
    TaskbarImeKorean,
    TaskbarImeEnglish,

    // --- Start Menu & Power Menu ---
    StartSearchPlaceholder,
    StartAllPrograms,
    StartPinnedApps,
    StartDocuments,
    StartSystemInfo,
    PowerShutDown,
    PowerRestart,
    PowerLock,
    PowerLogOff,

    // --- File Explorer ---
    AppExplorerTitle,
    ExplorerAddress,
    ExplorerUp,
    ExplorerNewFolder,
    ExplorerNewFile,
    ExplorerColName,
    ExplorerColType,
    ExplorerColSize,
    ExplorerTypeFolder,
    ExplorerTypeFile,
    ExplorerEmptyFolder,
    ExplorerItemsCount,

    // --- Astralis Shell Terminal ---
    AppTerminalTitle,
    TerminalWelcome,
    TerminalPromptHint,

    // --- Task Manager ---
    AppTaskManagerTitle,
    TaskMgrTabProcesses,
    TaskMgrTabPerformance,
    TaskMgrTabHardware,
    TaskMgrCpuUsage,
    TaskMgrMemoryUsage,
    TaskMgrUptime,
    TaskMgrColPid,
    TaskMgrColName,
    TaskMgrColState,
    TaskMgrColMemory,

    // --- Device Manager ---
    AppDeviceManagerTitle,
    DevMgrCategoryCpu,
    DevMgrCategoryMemory,
    DevMgrCategoryGpu,
    DevMgrCategoryStorage,
    DevMgrCategoryNetwork,
    DevMgrCategoryAudio,
    DevMgrCategoryPci,
    DevMgrDriverStatusOk,

    // --- Control Panel & Auto-Update ---
    AppControlPanelTitle,
    CtrlTabAppearance,
    CtrlTabDisplay,
    CtrlTabLanguage,
    CtrlTabUpdate,
    CtrlTabAbout,
    CtrlAeroColor,
    CtrlAeroBlur,
    CtrlAeroOpacity,
    CtrlResolution,
    CtrlLanguageSelect,
    UpdateTitle,
    UpdateCurrentVersion,
    UpdateActiveSlot,
    UpdateCheckBtn,
    UpdateApplyBtn,
    UpdateStatusIdle,
    UpdateStatusChecking,
    UpdateStatusUpToDate,
    UpdateStatusAvailable,
    UpdateStatusDownloading,
    UpdateStatusVerifying,
    UpdateStatusStaging,
    UpdateStatusReady,
    UpdateStatusFailed,

    // --- Notepad & Calculator ---
    AppNotepadTitle,
    NotepadUntitled,
    NotepadPlaceholder,
    NotepadSaved,
    AppCalculatorTitle,
    CalcClear,
    CalcErrorDivZero,

    // --- System Dialogs ---
    DialogConfirmShutdown,
    DialogConfirmRestart,
    DialogConfirmFormat,
    DialogAboutText,
}

impl TextKey {
    /// Complete slice of every [`TextKey`] variant for automated bilingual test coverage.
    pub const ALL: &'static [Self] = &[
        Self::OsName,
        Self::OsTagline,
        Self::BtnNext,
        Self::BtnBack,
        Self::BtnCancel,
        Self::BtnOk,
        Self::BtnApply,
        Self::BtnClose,
        Self::BtnRefresh,
        Self::BtnSave,
        Self::BtnOpen,
        Self::BtnDelete,
        Self::BtnNew,
        Self::BtnInstall,
        Self::BtnFinish,
        Self::BtnRestartNow,
        Self::BtnTryLive,
        Self::Yes,
        Self::No,
        Self::StatusReady,
        Self::StatusLoading,
        Self::StatusError,
        Self::StatusSuccess,
        Self::InstallerTitle,
        Self::InstallerStepLanguage,
        Self::InstallerStepWelcome,
        Self::InstallerStepLicense,
        Self::InstallerStepDisk,
        Self::InstallerStepProgress,
        Self::InstallerStepOobe,
        Self::InstallerStepComplete,
        Self::InstallerSelectLangPrompt,
        Self::InstallerKeyboardLayout,
        Self::InstallerAcceptLicense,
        Self::InstallerLicenseBody,
        Self::InstallerDiskWarning,
        Self::InstallerNoDiskFound,
        Self::InstallerStagePartition,
        Self::InstallerStageFormat,
        Self::InstallerStageCopy,
        Self::InstallerStageBootloader,
        Self::InstallerStageConfig,
        Self::InstallerUsernameLabel,
        Self::InstallerHostnameLabel,
        Self::InstallerPasswordLabel,
        Self::InstallerThemeLabel,
        Self::InstallerCompleteSubtitle,
        Self::LoginWelcome,
        Self::LoginEnterPassword,
        Self::LoginSignIn,
        Self::DesktopComputer,
        Self::DesktopExplorer,
        Self::DesktopTerminal,
        Self::DesktopControlPanel,
        Self::DesktopNotepad,
        Self::DesktopTaskManager,
        Self::DesktopDeviceManager,
        Self::DesktopCalculator,
        Self::DesktopUpdater,
        Self::TaskbarStart,
        Self::TaskbarShowDesktop,
        Self::TaskbarNetworkConnected,
        Self::TaskbarNetworkOffline,
        Self::TaskbarVolume,
        Self::TaskbarImeKorean,
        Self::TaskbarImeEnglish,
        Self::StartSearchPlaceholder,
        Self::StartAllPrograms,
        Self::StartPinnedApps,
        Self::StartDocuments,
        Self::StartSystemInfo,
        Self::PowerShutDown,
        Self::PowerRestart,
        Self::PowerLock,
        Self::PowerLogOff,
        Self::AppExplorerTitle,
        Self::ExplorerAddress,
        Self::ExplorerUp,
        Self::ExplorerNewFolder,
        Self::ExplorerNewFile,
        Self::ExplorerColName,
        Self::ExplorerColType,
        Self::ExplorerColSize,
        Self::ExplorerTypeFolder,
        Self::ExplorerTypeFile,
        Self::ExplorerEmptyFolder,
        Self::ExplorerItemsCount,
        Self::AppTerminalTitle,
        Self::TerminalWelcome,
        Self::TerminalPromptHint,
        Self::AppTaskManagerTitle,
        Self::TaskMgrTabProcesses,
        Self::TaskMgrTabPerformance,
        Self::TaskMgrTabHardware,
        Self::TaskMgrCpuUsage,
        Self::TaskMgrMemoryUsage,
        Self::TaskMgrUptime,
        Self::TaskMgrColPid,
        Self::TaskMgrColName,
        Self::TaskMgrColState,
        Self::TaskMgrColMemory,
        Self::AppDeviceManagerTitle,
        Self::DevMgrCategoryCpu,
        Self::DevMgrCategoryMemory,
        Self::DevMgrCategoryGpu,
        Self::DevMgrCategoryStorage,
        Self::DevMgrCategoryNetwork,
        Self::DevMgrCategoryAudio,
        Self::DevMgrCategoryPci,
        Self::DevMgrDriverStatusOk,
        Self::AppControlPanelTitle,
        Self::CtrlTabAppearance,
        Self::CtrlTabDisplay,
        Self::CtrlTabLanguage,
        Self::CtrlTabUpdate,
        Self::CtrlTabAbout,
        Self::CtrlAeroColor,
        Self::CtrlAeroBlur,
        Self::CtrlAeroOpacity,
        Self::CtrlResolution,
        Self::CtrlLanguageSelect,
        Self::UpdateTitle,
        Self::UpdateCurrentVersion,
        Self::UpdateActiveSlot,
        Self::UpdateCheckBtn,
        Self::UpdateApplyBtn,
        Self::UpdateStatusIdle,
        Self::UpdateStatusChecking,
        Self::UpdateStatusUpToDate,
        Self::UpdateStatusAvailable,
        Self::UpdateStatusDownloading,
        Self::UpdateStatusVerifying,
        Self::UpdateStatusStaging,
        Self::UpdateStatusReady,
        Self::UpdateStatusFailed,
        Self::AppNotepadTitle,
        Self::NotepadUntitled,
        Self::NotepadPlaceholder,
        Self::NotepadSaved,
        Self::AppCalculatorTitle,
        Self::CalcClear,
        Self::CalcErrorDivZero,
        Self::DialogConfirmShutdown,
        Self::DialogConfirmRestart,
        Self::DialogConfirmFormat,
        Self::DialogAboutText,
    ];
}

/// Returns the natural, polished Korean (`한국어`) or English UI string for `key`.
pub const fn tr(lang: Language, key: TextKey) -> &'static str {
    match (lang, key) {
        // --- Branding & Common Controls ---
        (Language::Korean, TextKey::OsName) => "Astralis OS",
        (Language::English, TextKey::OsName) => "Astralis OS",
        (Language::Korean, TextKey::OsTagline) => "차세대 64비트 Aero 글래스 데스크톱 운영체제",
        (Language::English, TextKey::OsTagline) => "Next-Generation 64-bit Aero Glass Desktop OS",
        (Language::Korean, TextKey::BtnNext) => "다음",
        (Language::English, TextKey::BtnNext) => "Next",
        (Language::Korean, TextKey::BtnBack) => "이전",
        (Language::English, TextKey::BtnBack) => "Back",
        (Language::Korean, TextKey::BtnCancel) => "취소",
        (Language::English, TextKey::BtnCancel) => "Cancel",
        (Language::Korean, TextKey::BtnOk) => "확인",
        (Language::English, TextKey::BtnOk) => "OK",
        (Language::Korean, TextKey::BtnApply) => "적용",
        (Language::English, TextKey::BtnApply) => "Apply",
        (Language::Korean, TextKey::BtnClose) => "닫기",
        (Language::English, TextKey::BtnClose) => "Close",
        (Language::Korean, TextKey::BtnRefresh) => "새로 고침",
        (Language::English, TextKey::BtnRefresh) => "Refresh",
        (Language::Korean, TextKey::BtnSave) => "저장",
        (Language::English, TextKey::BtnSave) => "Save",
        (Language::Korean, TextKey::BtnOpen) => "열기",
        (Language::English, TextKey::BtnOpen) => "Open",
        (Language::Korean, TextKey::BtnDelete) => "삭제",
        (Language::English, TextKey::BtnDelete) => "Delete",
        (Language::Korean, TextKey::BtnNew) => "새로 만들기",
        (Language::English, TextKey::BtnNew) => "New",
        (Language::Korean, TextKey::BtnInstall) => "지금 설치",
        (Language::English, TextKey::BtnInstall) => "Install Now",
        (Language::Korean, TextKey::BtnFinish) => "완료",
        (Language::English, TextKey::BtnFinish) => "Finish",
        (Language::Korean, TextKey::BtnRestartNow) => "지금 다시 시작",
        (Language::English, TextKey::BtnRestartNow) => "Restart Now",
        (Language::Korean, TextKey::BtnTryLive) => "라이브 데스크톱 체험",
        (Language::English, TextKey::BtnTryLive) => "Try Live Desktop",
        (Language::Korean, TextKey::Yes) => "예",
        (Language::English, TextKey::Yes) => "Yes",
        (Language::Korean, TextKey::No) => "아니오",
        (Language::English, TextKey::No) => "No",
        (Language::Korean, TextKey::StatusReady) => "준비됨",
        (Language::English, TextKey::StatusReady) => "Ready",
        (Language::Korean, TextKey::StatusLoading) => "불러오는 중...",
        (Language::English, TextKey::StatusLoading) => "Loading...",
        (Language::Korean, TextKey::StatusError) => "오류",
        (Language::English, TextKey::StatusError) => "Error",
        (Language::Korean, TextKey::StatusSuccess) => "완료됨",
        (Language::English, TextKey::StatusSuccess) => "Success",

        // --- Installer Wizard ---
        (Language::Korean, TextKey::InstallerTitle) => "Astralis OS 설치",
        (Language::English, TextKey::InstallerTitle) => "Install Astralis OS",
        (Language::Korean, TextKey::InstallerStepLanguage) => "언어 및 입력 설정",
        (Language::English, TextKey::InstallerStepLanguage) => "Language & Input",
        (Language::Korean, TextKey::InstallerStepWelcome) => "Astralis OS 설치 시작",
        (Language::English, TextKey::InstallerStepWelcome) => "Welcome to Astralis OS",
        (Language::Korean, TextKey::InstallerStepLicense) => "소프트웨어 사용권 계약",
        (Language::English, TextKey::InstallerStepLicense) => "Software License Terms",
        (Language::Korean, TextKey::InstallerStepDisk) => "설치할 디스크 선택",
        (Language::English, TextKey::InstallerStepDisk) => "Select Installation Disk",
        (Language::Korean, TextKey::InstallerStepProgress) => "Astralis OS 설치 중...",
        (Language::English, TextKey::InstallerStepProgress) => "Installing Astralis OS...",
        (Language::Korean, TextKey::InstallerStepOobe) => "사용자 계정 및 테마 설정",
        (Language::English, TextKey::InstallerStepOobe) => "User Account & Personalization",
        (Language::Korean, TextKey::InstallerStepComplete) => "설치가 완료되었습니다!",
        (Language::English, TextKey::InstallerStepComplete) => "Installation Complete!",
        (Language::Korean, TextKey::InstallerSelectLangPrompt) => {
            "설치 과정과 데스크톱에서 사용할 언어를 선택하세요."
        }
        (Language::English, TextKey::InstallerSelectLangPrompt) => {
            "Select the language to use during setup and across your desktop."
        }
        (Language::Korean, TextKey::InstallerKeyboardLayout) => {
            "키보드 배열: 한국어 2벌식 / US QWERTY (한/영 전환 지원)"
        }
        (Language::English, TextKey::InstallerKeyboardLayout) => {
            "Keyboard layout: Korean 2-Beolsik / US QWERTY (instant toggle)"
        }
        (Language::Korean, TextKey::InstallerAcceptLicense) => {
            "사용권 계약 조건에 동의합니다."
        }
        (Language::English, TextKey::InstallerAcceptLicense) => {
            "I accept the license terms."
        }
        (Language::Korean, TextKey::InstallerLicenseBody) => {
            "Astralis OS는 MIT / Apache-2.0 듀얼 라이선스로 제공되는 순수 Rust x86-64 운영체제입니다. 자유롭게 설치, 사용 및 수정할 수 있으며, 소프트웨어는 별도 보증 없이 있는 그대로 제공됩니다."
        }
        (Language::English, TextKey::InstallerLicenseBody) => {
            "Astralis OS is a pure Rust x86-64 operating system dual-licensed under MIT and Apache-2.0. You may freely install, use, and modify this software; it is provided \"as is\" without warranty of any kind."
        }
        (Language::Korean, TextKey::InstallerDiskWarning) => {
            "선택한 디스크가 GPT + FAT32 EFI 시스템 파티션 + AstralisFS 구조로 초기화됩니다."
        }
        (Language::English, TextKey::InstallerDiskWarning) => {
            "The selected disk will be formatted with GPT + FAT32 EFI System Partition + AstralisFS."
        }
        (Language::Korean, TextKey::InstallerNoDiskFound) => {
            "설치 가능한 스토리지 디스크를 찾을 수 없습니다."
        }
        (Language::English, TextKey::InstallerNoDiskFound) => {
            "No installable storage disks were detected."
        }
        (Language::Korean, TextKey::InstallerStagePartition) => "GPT 파티션 테이블 생성 중...",
        (Language::English, TextKey::InstallerStagePartition) => "Creating GPT partition table...",
        (Language::Korean, TextKey::InstallerStageFormat) => {
            "EFI(FAT32) 및 AstralisFS 파일시스템 포맷 중..."
        }
        (Language::English, TextKey::InstallerStageFormat) => {
            "Formatting EFI (FAT32) and AstralisFS filesystems..."
        }
        (Language::Korean, TextKey::InstallerStageCopy) => "커널 및 시스템 이미지 복사 중...",
        (Language::English, TextKey::InstallerStageCopy) => "Copying kernel and system files...",
        (Language::Korean, TextKey::InstallerStageBootloader) => {
            "UEFI 및 Legacy BIOS 듀얼 부트로더 설치 중..."
        }
        (Language::English, TextKey::InstallerStageBootloader) => {
            "Installing UEFI & Legacy BIOS dual bootloader..."
        }
        (Language::Korean, TextKey::InstallerStageConfig) => "초기 시스템 구성 및 A/B 슬롯 기록 중...",
        (Language::English, TextKey::InstallerStageConfig) => {
            "Writing initial system configuration & A/B boot slots..."
        }
        (Language::Korean, TextKey::InstallerUsernameLabel) => "사용자 이름",
        (Language::English, TextKey::InstallerUsernameLabel) => "Username",
        (Language::Korean, TextKey::InstallerHostnameLabel) => "컴퓨터 이름",
        (Language::English, TextKey::InstallerHostnameLabel) => "Computer Name",
        (Language::Korean, TextKey::InstallerPasswordLabel) => "암호 (선택 사항)",
        (Language::English, TextKey::InstallerPasswordLabel) => "Password (optional)",
        (Language::Korean, TextKey::InstallerThemeLabel) => "Aero 글래스 테마 색상",
        (Language::English, TextKey::InstallerThemeLabel) => "Aero Glass Theme Color",
        (Language::Korean, TextKey::InstallerCompleteSubtitle) => {
            "지금 다시 시작하면 설치된 디스크의 Astralis OS로 즉시 부팅됩니다."
        }
        (Language::English, TextKey::InstallerCompleteSubtitle) => {
            "Click Restart Now to boot directly into your installed Astralis OS."
        }

        // --- Login, Desktop & Taskbar ---
        (Language::Korean, TextKey::LoginWelcome) => "환영합니다",
        (Language::English, TextKey::LoginWelcome) => "Welcome",
        (Language::Korean, TextKey::LoginEnterPassword) => "암호를 입력하세요",
        (Language::English, TextKey::LoginEnterPassword) => "Enter password",
        (Language::Korean, TextKey::LoginSignIn) => "로그인",
        (Language::English, TextKey::LoginSignIn) => "Sign In",
        (Language::Korean, TextKey::DesktopComputer) => "내 컴퓨터",
        (Language::English, TextKey::DesktopComputer) => "Computer",
        (Language::Korean, TextKey::DesktopExplorer) => "파일 탐색기",
        (Language::English, TextKey::DesktopExplorer) => "File Explorer",
        (Language::Korean, TextKey::DesktopTerminal) => "터미널",
        (Language::English, TextKey::DesktopTerminal) => "Terminal",
        (Language::Korean, TextKey::DesktopControlPanel) => "제어판",
        (Language::English, TextKey::DesktopControlPanel) => "Control Panel",
        (Language::Korean, TextKey::DesktopNotepad) => "메모장",
        (Language::English, TextKey::DesktopNotepad) => "Notepad",
        (Language::Korean, TextKey::DesktopTaskManager) => "작업 관리자",
        (Language::English, TextKey::DesktopTaskManager) => "Task Manager",
        (Language::Korean, TextKey::DesktopDeviceManager) => "장치 관리자",
        (Language::English, TextKey::DesktopDeviceManager) => "Device Manager",
        (Language::Korean, TextKey::DesktopCalculator) => "계산기",
        (Language::English, TextKey::DesktopCalculator) => "Calculator",
        (Language::Korean, TextKey::DesktopUpdater) => "시스템 업데이트",
        (Language::English, TextKey::DesktopUpdater) => "System Update",
        (Language::Korean, TextKey::TaskbarStart) => "시작",
        (Language::English, TextKey::TaskbarStart) => "Start",
        (Language::Korean, TextKey::TaskbarShowDesktop) => "바탕 화면 보기",
        (Language::English, TextKey::TaskbarShowDesktop) => "Show Desktop",
        (Language::Korean, TextKey::TaskbarNetworkConnected) => "네트워크 연결됨",
        (Language::English, TextKey::TaskbarNetworkConnected) => "Network Connected",
        (Language::Korean, TextKey::TaskbarNetworkOffline) => "오프라인",
        (Language::English, TextKey::TaskbarNetworkOffline) => "Offline",
        (Language::Korean, TextKey::TaskbarVolume) => "소리",
        (Language::English, TextKey::TaskbarVolume) => "Volume",
        (Language::Korean, TextKey::TaskbarImeKorean) => "한글 (2벌식)",
        (Language::English, TextKey::TaskbarImeKorean) => "Korean (2-Beolsik)",
        (Language::Korean, TextKey::TaskbarImeEnglish) => "영문 (US)",
        (Language::English, TextKey::TaskbarImeEnglish) => "English (US)",

        // --- Start Menu & Power Menu ---
        (Language::Korean, TextKey::StartSearchPlaceholder) => "프로그램 및 파일 검색...",
        (Language::English, TextKey::StartSearchPlaceholder) => "Search programs and files...",
        (Language::Korean, TextKey::StartAllPrograms) => "모든 프로그램",
        (Language::English, TextKey::StartAllPrograms) => "All Programs",
        (Language::Korean, TextKey::StartPinnedApps) => "고정된 프로그램",
        (Language::English, TextKey::StartPinnedApps) => "Pinned Programs",
        (Language::Korean, TextKey::StartDocuments) => "문서",
        (Language::English, TextKey::StartDocuments) => "Documents",
        (Language::Korean, TextKey::StartSystemInfo) => "시스템 정보",
        (Language::English, TextKey::StartSystemInfo) => "System Info",
        (Language::Korean, TextKey::PowerShutDown) => "시스템 종료",
        (Language::English, TextKey::PowerShutDown) => "Shut Down",
        (Language::Korean, TextKey::PowerRestart) => "다시 시작",
        (Language::English, TextKey::PowerRestart) => "Restart",
        (Language::Korean, TextKey::PowerLock) => "화면 잠금",
        (Language::English, TextKey::PowerLock) => "Lock",
        (Language::Korean, TextKey::PowerLogOff) => "로그오프",
        (Language::English, TextKey::PowerLogOff) => "Log Off",

        // --- File Explorer ---
        (Language::Korean, TextKey::AppExplorerTitle) => "파일 탐색기",
        (Language::English, TextKey::AppExplorerTitle) => "File Explorer",
        (Language::Korean, TextKey::ExplorerAddress) => "주소",
        (Language::English, TextKey::ExplorerAddress) => "Address",
        (Language::Korean, TextKey::ExplorerUp) => "상위 폴더",
        (Language::English, TextKey::ExplorerUp) => "Up",
        (Language::Korean, TextKey::ExplorerNewFolder) => "새 폴더",
        (Language::English, TextKey::ExplorerNewFolder) => "New Folder",
        (Language::Korean, TextKey::ExplorerNewFile) => "새 파일",
        (Language::English, TextKey::ExplorerNewFile) => "New File",
        (Language::Korean, TextKey::ExplorerColName) => "이름",
        (Language::English, TextKey::ExplorerColName) => "Name",
        (Language::Korean, TextKey::ExplorerColType) => "유형",
        (Language::English, TextKey::ExplorerColType) => "Type",
        (Language::Korean, TextKey::ExplorerColSize) => "크기",
        (Language::English, TextKey::ExplorerColSize) => "Size",
        (Language::Korean, TextKey::ExplorerTypeFolder) => "파일 폴더",
        (Language::English, TextKey::ExplorerTypeFolder) => "File Folder",
        (Language::Korean, TextKey::ExplorerTypeFile) => "파일",
        (Language::English, TextKey::ExplorerTypeFile) => "File",
        (Language::Korean, TextKey::ExplorerEmptyFolder) => "이 폴더는 비어 있습니다.",
        (Language::English, TextKey::ExplorerEmptyFolder) => "This folder is empty.",
        (Language::Korean, TextKey::ExplorerItemsCount) => "개 항목",
        (Language::English, TextKey::ExplorerItemsCount) => "items",

        // --- Terminal ---
        (Language::Korean, TextKey::AppTerminalTitle) => "Astralis 터미널",
        (Language::English, TextKey::AppTerminalTitle) => "Astralis Terminal",
        (Language::Korean, TextKey::TerminalWelcome) => {
            "Astralis Shell v1.0 — 'help'를 입력해 사용 가능한 명령어를 확인하세요."
        }
        (Language::English, TextKey::TerminalWelcome) => {
            "Astralis Shell v1.0 — Type 'help' to view available commands."
        }
        (Language::Korean, TextKey::TerminalPromptHint) => "명령어를 입력하세요...",
        (Language::English, TextKey::TerminalPromptHint) => "Type a command...",

        // --- Task Manager ---
        (Language::Korean, TextKey::AppTaskManagerTitle) => "작업 관리자",
        (Language::English, TextKey::AppTaskManagerTitle) => "Task Manager",
        (Language::Korean, TextKey::TaskMgrTabProcesses) => "프로세스",
        (Language::English, TextKey::TaskMgrTabProcesses) => "Processes",
        (Language::Korean, TextKey::TaskMgrTabPerformance) => "성능",
        (Language::English, TextKey::TaskMgrTabPerformance) => "Performance",
        (Language::Korean, TextKey::TaskMgrTabHardware) => "하드웨어",
        (Language::English, TextKey::TaskMgrTabHardware) => "Hardware",
        (Language::Korean, TextKey::TaskMgrCpuUsage) => "CPU 사용률",
        (Language::English, TextKey::TaskMgrCpuUsage) => "CPU Usage",
        (Language::Korean, TextKey::TaskMgrMemoryUsage) => "메모리 사용량",
        (Language::English, TextKey::TaskMgrMemoryUsage) => "Memory Usage",
        (Language::Korean, TextKey::TaskMgrUptime) => "시스템 가동 시간",
        (Language::English, TextKey::TaskMgrUptime) => "System Uptime",
        (Language::Korean, TextKey::TaskMgrColPid) => "PID",
        (Language::English, TextKey::TaskMgrColPid) => "PID",
        (Language::Korean, TextKey::TaskMgrColName) => "프로세스 이름",
        (Language::English, TextKey::TaskMgrColName) => "Process Name",
        (Language::Korean, TextKey::TaskMgrColState) => "상태",
        (Language::English, TextKey::TaskMgrColState) => "State",
        (Language::Korean, TextKey::TaskMgrColMemory) => "메모리",
        (Language::English, TextKey::TaskMgrColMemory) => "Memory",

        // --- Device Manager ---
        (Language::Korean, TextKey::AppDeviceManagerTitle) => "장치 관리자",
        (Language::English, TextKey::AppDeviceManagerTitle) => "Device Manager",
        (Language::Korean, TextKey::DevMgrCategoryCpu) => "프로세서",
        (Language::English, TextKey::DevMgrCategoryCpu) => "Processors",
        (Language::Korean, TextKey::DevMgrCategoryMemory) => "시스템 메모리 (DIMM)",
        (Language::English, TextKey::DevMgrCategoryMemory) => "System Memory (DIMM)",
        (Language::Korean, TextKey::DevMgrCategoryGpu) => "디스플레이 어댑터",
        (Language::English, TextKey::DevMgrCategoryGpu) => "Display Adapters",
        (Language::Korean, TextKey::DevMgrCategoryStorage) => "디스크 드라이브 및 스토리지",
        (Language::English, TextKey::DevMgrCategoryStorage) => "Disk Drives & Storage",
        (Language::Korean, TextKey::DevMgrCategoryNetwork) => "네트워크 어댑터",
        (Language::English, TextKey::DevMgrCategoryNetwork) => "Network Adapters",
        (Language::Korean, TextKey::DevMgrCategoryAudio) => "사운드 및 오디오 컨트롤러",
        (Language::English, TextKey::DevMgrCategoryAudio) => "Sound & Audio Controllers",
        (Language::Korean, TextKey::DevMgrCategoryPci) => "PCI / PCIe 시스템 장치",
        (Language::English, TextKey::DevMgrCategoryPci) => "PCI / PCIe System Devices",
        (Language::Korean, TextKey::DevMgrDriverStatusOk) => {
            "이 장치는 올바르게 작동하고 있습니다."
        }
        (Language::English, TextKey::DevMgrDriverStatusOk) => {
            "This device is working properly."
        }

        // --- Control Panel & Auto-Update ---
        (Language::Korean, TextKey::AppControlPanelTitle) => "제어판",
        (Language::English, TextKey::AppControlPanelTitle) => "Control Panel",
        (Language::Korean, TextKey::CtrlTabAppearance) => "개인 설정 (Aero)",
        (Language::English, TextKey::CtrlTabAppearance) => "Personalization (Aero)",
        (Language::Korean, TextKey::CtrlTabDisplay) => "디스플레이",
        (Language::English, TextKey::CtrlTabDisplay) => "Display",
        (Language::Korean, TextKey::CtrlTabLanguage) => "언어 및 입력",
        (Language::English, TextKey::CtrlTabLanguage) => "Language & Input",
        (Language::Korean, TextKey::CtrlTabUpdate) => "시스템 업데이트",
        (Language::English, TextKey::CtrlTabUpdate) => "System Update",
        (Language::Korean, TextKey::CtrlTabAbout) => "시스템 정보",
        (Language::English, TextKey::CtrlTabAbout) => "About Astralis",
        (Language::Korean, TextKey::CtrlAeroColor) => "Aero 유리 테마 색상",
        (Language::English, TextKey::CtrlAeroColor) => "Aero Glass Color",
        (Language::Korean, TextKey::CtrlAeroBlur) => "글래스 블러 강도",
        (Language::English, TextKey::CtrlAeroBlur) => "Glass Blur Strength",
        (Language::Korean, TextKey::CtrlAeroOpacity) => "창 유리 투명도",
        (Language::English, TextKey::CtrlAeroOpacity) => "Glass Transparency",
        (Language::Korean, TextKey::CtrlResolution) => "화면 해상도",
        (Language::English, TextKey::CtrlResolution) => "Screen Resolution",
        (Language::Korean, TextKey::CtrlLanguageSelect) => "표시 언어 (즉시 전환)",
        (Language::English, TextKey::CtrlLanguageSelect) => "Display Language (Instant Switch)",
        (Language::Korean, TextKey::UpdateTitle) => "Astralis 자동 업데이트 (A/B 슬롯)",
        (Language::English, TextKey::UpdateTitle) => "Astralis Auto-Update (A/B Slots)",
        (Language::Korean, TextKey::UpdateCurrentVersion) => "현재 설치된 버전",
        (Language::English, TextKey::UpdateCurrentVersion) => "Current Version",
        (Language::Korean, TextKey::UpdateActiveSlot) => "활성 부팅 슬롯",
        (Language::English, TextKey::UpdateActiveSlot) => "Active Boot Slot",
        (Language::Korean, TextKey::UpdateCheckBtn) => "업데이트 확인",
        (Language::English, TextKey::UpdateCheckBtn) => "Check for Updates",
        (Language::Korean, TextKey::UpdateApplyBtn) => "업데이트 설치 및 재시작",
        (Language::English, TextKey::UpdateApplyBtn) => "Install Update & Restart",
        (Language::Korean, TextKey::UpdateStatusIdle) => {
            "업데이트 확인을 눌러 최신 서명 릴리스를 검사하세요."
        }
        (Language::English, TextKey::UpdateStatusIdle) => {
            "Click Check for Updates to check for a signed release."
        }
        (Language::Korean, TextKey::UpdateStatusChecking) => {
            "업데이트 서버 및 로컬 패키지를 확인하는 중..."
        }
        (Language::English, TextKey::UpdateStatusChecking) => {
            "Checking update server and local bundles..."
        }
        (Language::Korean, TextKey::UpdateStatusUpToDate) => {
            "최신 버전의 Astralis OS를 사용 중입니다."
        }
        (Language::English, TextKey::UpdateStatusUpToDate) => {
            "Your Astralis OS installation is up to date."
        }
        (Language::Korean, TextKey::UpdateStatusAvailable) => {
            "Ed25519 서명이 검증된 새 업데이트를 사용할 수 있습니다!"
        }
        (Language::English, TextKey::UpdateStatusAvailable) => {
            "A new Ed25519-signed update is available!"
        }
        (Language::Korean, TextKey::UpdateStatusDownloading) => "업데이트 패키지 다운로드 중...",
        (Language::English, TextKey::UpdateStatusDownloading) => "Downloading update package...",
        (Language::Korean, TextKey::UpdateStatusVerifying) => {
            "SHA-256 해시 및 Ed25519 디지털 서명 검증 중..."
        }
        (Language::English, TextKey::UpdateStatusVerifying) => {
            "Verifying SHA-256 digest and Ed25519 signature..."
        }
        (Language::Korean, TextKey::UpdateStatusStaging) => {
            "비활성 A/B 슬롯에 새 커널을 안전하게 스테이징 중..."
        }
        (Language::English, TextKey::UpdateStatusStaging) => {
            "Safely staging new kernel to inactive A/B slot..."
        }
        (Language::Korean, TextKey::UpdateStatusReady) => {
            "업데이트 준비 완료! 다시 시작하면 새 버전으로 부팅됩니다."
        }
        (Language::English, TextKey::UpdateStatusReady) => {
            "Update ready! Restart to boot into the new version."
        }
        (Language::Korean, TextKey::UpdateStatusFailed) => "업데이트에 실패했습니다",
        (Language::English, TextKey::UpdateStatusFailed) => "Update failed",

        // --- Notepad & Calculator ---
        (Language::Korean, TextKey::AppNotepadTitle) => "메모장",
        (Language::English, TextKey::AppNotepadTitle) => "Notepad",
        (Language::Korean, TextKey::NotepadUntitled) => "제목 없음.txt",
        (Language::English, TextKey::NotepadUntitled) => "Untitled.txt",
        (Language::Korean, TextKey::NotepadPlaceholder) => {
            "여기에 내용을 입력하세요... (한/영 키로 한글 2벌식 전환)"
        }
        (Language::English, TextKey::NotepadPlaceholder) => {
            "Start typing... (Press Hangul key to toggle Korean 2-Beolsik)"
        }
        (Language::Korean, TextKey::NotepadSaved) => "파일이 안전하게 저장되었습니다.",
        (Language::English, TextKey::NotepadSaved) => "File saved successfully.",
        (Language::Korean, TextKey::AppCalculatorTitle) => "계산기",
        (Language::English, TextKey::AppCalculatorTitle) => "Calculator",
        (Language::Korean, TextKey::CalcClear) => "C",
        (Language::English, TextKey::CalcClear) => "C",
        (Language::Korean, TextKey::CalcErrorDivZero) => "0으로 나눌 수 없습니다",
        (Language::English, TextKey::CalcErrorDivZero) => "Cannot divide by zero",

        // --- System Dialogs ---
        (Language::Korean, TextKey::DialogConfirmShutdown) => {
            "Astralis OS를 종료하시겠습니까?"
        }
        (Language::English, TextKey::DialogConfirmShutdown) => {
            "Are you sure you want to shut down Astralis OS?"
        }
        (Language::Korean, TextKey::DialogConfirmRestart) => {
            "시스템을 다시 시작하시겠습니까?"
        }
        (Language::English, TextKey::DialogConfirmRestart) => {
            "Are you sure you want to restart the system?"
        }
        (Language::Korean, TextKey::DialogConfirmFormat) => {
            "선택한 디스크의 모든 기존 데이터가 삭제됩니다. 계속하시겠습니까?"
        }
        (Language::English, TextKey::DialogConfirmFormat) => {
            "All existing data on the selected disk will be erased. Continue?"
        }
        (Language::Korean, TextKey::DialogAboutText) => {
            "Astralis OS 1.0 — 100% Pure Rust x86-64 Windows Aero 스타일 데스크톱 운영체제"
        }
        (Language::English, TextKey::DialogAboutText) => {
            "Astralis OS 1.0 — 100% Pure Rust x86-64 Windows Aero-style Desktop Operating System"
        }
    }
}
