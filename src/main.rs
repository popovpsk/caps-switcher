#![windows_subsystem = "windows"]
#![deny(unsafe_op_in_unsafe_fn)]

use std::ffi::{OsStr, OsString};
use std::io;
use std::mem;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, HWND, LPARAM, LRESULT, MAX_PATH, WPARAM};
use windows::Win32::Graphics::Gdi::{GetSysColorBrush, COLOR_WINDOW};
use windows::Win32::System::Com::{
    CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Console::AllocConsole;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{
    RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ, RRF_RT_ANY,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ActivateKeyboardLayout, GetKeyState, GetKeyboardLayout, GetKeyboardLayoutList, SendInput,
    ACTIVATE_KEYBOARD_LAYOUT_FLAGS, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, KLF_REORDER, KLF_SETFORPROCESS, VK_CAPITAL,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetDlgItem,
    GetForegroundWindow, GetMessageW, GetWindowThreadProcessId, LoadCursorW, MessageBoxW,
    PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW, SendMessageW,
    SetWindowTextW, SetWindowsHookExW, ShowWindow, TranslateMessage, UnhookWindowsHookEx,
    BM_GETCHECK, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, HHOOK, HMENU, IDC_ARROW, KBDLLHOOKSTRUCT,
    LLKHF_INJECTED, LLKHF_UP, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG, SW_SHOW, SW_SHOWNORMAL,
    WH_KEYBOARD_LL, WINDOW_STYLE, WM_COMMAND, WM_CREATE, WM_DESTROY, WM_INPUTLANGCHANGEREQUEST,
    WM_USER, WNDCLASSW, WS_CHILD, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

// ═══════════════════════════════════════════════════════════════════════
// Constants
// ═══════════════════════════════════════════════════════════════════════

const APP_NAME: &str = "CapsSwitcher";
const APP_NAME_WIDE: PCWSTR = w!("CapsSwitcher");
const EXE_NAME: &str = "caps-switcher.exe";
const REG_RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const CREATE_NO_WINDOW: u32 = 0x08000000;

/// Thread message posted by the keyboard hook to the message loop
const WM_SWITCH_TRIGGER: u32 = WM_USER + 1;

// Control IDs
const ID_STATUS: u16 = 101;
const ID_INSTALL: u16 = 102;
const ID_UNINSTALL: u16 = 103;
const ID_EXIT: u16 = 104;
const ID_STATIC_STATUS: u16 = 105;
const ID_CHECK_ADMIN: u16 = 106;

const BS_AUTOCHECKBOX: u32 = 0x0003;
const BST_CHECKED: isize = 1;

// Window dimensions
const WND_WIDTH: i32 = 700;
const WND_HEIGHT: i32 = 240;

// ═══════════════════════════════════════════════════════════════════════
// Helpers
// ═══════════════════════════════════════════════════════════════════════

/// NUL-terminated UTF-16 copy of a string, suitable for `PCWSTR`
fn to_wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain(std::iter::once(0)).collect()
}

/// Canonical install path: %LOCALAPPDATA%\CapsSwitcher\caps-switcher.exe
fn canonical_install_path() -> Option<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")?;
    Some(PathBuf::from(local_app_data).join(APP_NAME).join(EXE_NAME))
}

fn current_exe() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| format!("Could not determine current executable path: {e}"))
}

/// Whether both paths exist and point to the same file
fn is_same_file(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// A killed process releases its executable asynchronously,
/// so file operations on it may need a few attempts.
fn retry_io<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..20 {
        if let Ok(value) = operation() {
            return Ok(value);
        }
        thread::sleep(Duration::from_millis(100));
    }
    operation()
}

/// A hidden-console command for a tool from System32.
///
/// A bare name like `schtasks` is looked up next to our executable first, so a
/// planted binary (e.g. in Downloads) could be run, possibly elevated.
fn system_command(tool: &str) -> Command {
    let mut buffer = [0u16; MAX_PATH as usize];
    // SAFETY: the API writes at most `buffer.len()` characters into the buffer.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    let system_dir = match buffer.get(..len) {
        Some(path) if !path.is_empty() => PathBuf::from(OsString::from_wide(path)),
        _ => PathBuf::from(r"C:\Windows\System32"),
    };
    let mut command = Command::new(system_dir.join(tool));
    command.creation_flags(CREATE_NO_WINDOW);
    command
}

// ═══════════════════════════════════════════════════════════════════════
// Autostart: Task Scheduler
// ═══════════════════════════════════════════════════════════════════════

fn schtasks(args: &[&OsStr]) -> Result<Output, String> {
    system_command("schtasks.exe")
        .args(args)
        .output()
        .map_err(|e| format!("Failed to run schtasks: {e}"))
}

fn check_schtasks_output(output: Output, action: &str) -> Result<(), String> {
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    Err(format!("Scheduled task {action} failed: {}", stderr.trim()))
}

fn scheduled_task_exists() -> Result<bool, String> {
    let output = schtasks(&["/query".as_ref(), "/tn".as_ref(), APP_NAME.as_ref()])?;
    Ok(output.status.success())
}

fn scheduled_task_install(exe: &Path) -> Result<(), String> {
    let command = autostart_command(exe);
    let output = schtasks(&[
        "/create".as_ref(),
        "/tn".as_ref(),
        APP_NAME.as_ref(),
        "/tr".as_ref(),
        &command,
        "/sc".as_ref(),
        "onlogon".as_ref(),
        "/rl".as_ref(),
        "highest".as_ref(),
        "/IT".as_ref(),
        "/f".as_ref(), // overwrites an existing task
    ])?;
    check_schtasks_output(output, "creation")
}

fn scheduled_task_uninstall() -> Result<(), String> {
    // schtasks error messages are localized, so check for existence instead of parsing them
    if !scheduled_task_exists()? {
        return Ok(());
    }
    let output = schtasks(&[
        "/delete".as_ref(),
        "/tn".as_ref(),
        APP_NAME.as_ref(),
        "/f".as_ref(),
    ])?;
    check_schtasks_output(output, "deletion")
}

// ═══════════════════════════════════════════════════════════════════════
// Autostart: registry (HKCU Run)
// ═══════════════════════════════════════════════════════════════════════

/// Command line stored in the autostart entry: `"<exe>" --run`
fn autostart_command(exe: &Path) -> OsString {
    let mut command = OsString::from("\"");
    command.push(exe);
    command.push("\" --run");
    command
}

fn is_registered() -> bool {
    // SAFETY: the key and value names are NUL-terminated, no output buffers are passed.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            REG_RUN_KEY,
            APP_NAME_WIDE,
            RRF_RT_ANY,
            None,
            None,
            None,
        )
    }
    .is_ok()
}

/// Register the executable in HKCU Run
fn registry_install(exe: &Path) -> Result<(), String> {
    // REG_SZ data must be NUL-terminated UTF-16, with the size given in bytes
    let data = to_wide(autostart_command(exe));
    let size = mem::size_of_val(data.as_slice()) as u32;
    // SAFETY: `data` is valid for `size` bytes and outlives the call.
    let result = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            REG_RUN_KEY,
            APP_NAME_WIDE,
            REG_SZ.0,
            Some(data.as_ptr().cast()),
            size,
        )
    };
    if result.is_ok() {
        Ok(())
    } else {
        Err(format!("Failed to set registry value: {result:?}"))
    }
}

fn registry_uninstall() -> Result<(), String> {
    // SAFETY: the key and value names are NUL-terminated.
    let result = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, REG_RUN_KEY, APP_NAME_WIDE) };
    if result.is_ok() || result == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format!("Failed to delete registry value: {result:?}"))
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Install / uninstall
// ═══════════════════════════════════════════════════════════════════════

/// Status of the installation
struct InstallStatus {
    /// Path of the installed executable, if the file is there
    installed_file: Option<PathBuf>,
    reg_exists: bool,
    task_exists: bool,
}

fn check_install_status() -> InstallStatus {
    InstallStatus {
        installed_file: canonical_install_path().filter(|path| path.exists()),
        reg_exists: is_registered(),
        task_exists: scheduled_task_exists().unwrap_or(false),
    }
}

/// Kill all caps-switcher processes except this one.
/// Failures are ignored here: they surface in the file operation that follows.
fn kill_other_instances() {
    let filter = format!("PID ne {}", std::process::id());
    let _ = system_command("taskkill.exe")
        .args(["/f", "/im", EXE_NAME, "/fi", &filter])
        .output();
}

/// Put a copy of `src` at `dest`, stopping running instances if they are in the way
fn copy_executable(src: &Path, dest: &Path) -> Result<(), String> {
    if is_same_file(src, dest) {
        // Nothing to copy, just don't leave a second hook running
        kill_other_instances();
        return Ok(());
    }
    if std::fs::copy(src, dest).is_ok() {
        return Ok(());
    }
    // Most likely the installed copy is running and keeps the file locked
    kill_other_instances();
    retry_io(|| std::fs::copy(src, dest))
        .map(drop)
        .map_err(|e| format!("Failed to copy executable: {e}"))
}

/// Copy ourselves to the canonical path, then register (registry or scheduled task)
fn do_install(admin: bool) -> Result<PathBuf, String> {
    let src = current_exe()?;
    let dest = canonical_install_path().ok_or("Could not determine LOCALAPPDATA path.")?;

    // The two autostart methods are mutually exclusive. Removing the task needs
    // admin rights, so do it before touching anything else.
    if !admin {
        scheduled_task_uninstall().map_err(|e| {
            format!("{e}\n\nCould not remove the admin autostart. Run Uninstall first.")
        })?;
    }

    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create directory: {e}"))?;
    }
    copy_executable(&src, &dest)?;

    if admin {
        registry_uninstall()?;
        scheduled_task_install(&dest)?;
    } else {
        registry_install(&dest)?;
    }

    // Start the hook immediately
    Command::new(&dest)
        .arg("--run")
        .spawn()
        .map_err(|e| format!("Autostart is set up, but starting the hook failed: {e}"))?;

    Ok(dest)
}

/// Remove registry entry and scheduled task, kill running instances, delete the file
fn do_uninstall() -> Result<(), String> {
    // Autostart goes first: if it can't be removed, leave the installation intact
    registry_uninstall()?;
    scheduled_task_uninstall()?;
    kill_other_instances();

    let Some(dest) = canonical_install_path() else {
        return Ok(());
    };
    if dest.exists() {
        if is_same_file(&current_exe()?, &dest) {
            return Err(format!(
                "Autostart was removed, but a running program can't delete itself.\n\
                 Close this window and delete the file manually:\n{}",
                dest.display()
            ));
        }
        retry_io(|| std::fs::remove_file(&dest))
            .map_err(|e| format!("Failed to delete installed file: {e}"))?;
    }
    if let Some(parent) = dest.parent() {
        // Fails if the user put other files there, which is fine
        let _ = std::fs::remove_dir(parent);
    }
    Ok(())
}

fn install_and_report(admin: bool) {
    let mode = if admin {
        "Admin (Task Scheduler)"
    } else {
        "User (Registry)"
    };
    match do_install(admin) {
        Ok(dest) => show_message_box(
            APP_NAME,
            &format!(
                "Successfully installed!\n\nMode: {mode}\nPath: {}\n\n\
                 CapsSwitcher will start automatically on next login.",
                dest.display()
            ),
            false,
        ),
        Err(e) => show_message_box("Install Error", &format!("Failed to install:\n\n{e}"), true),
    }
}

fn uninstall_and_report() {
    match do_uninstall() {
        Ok(()) => show_message_box(APP_NAME, "Successfully uninstalled.", false),
        Err(e) => show_message_box("Uninstall Error", &e, true),
    }
}

/// Re-launch ourselves with admin privileges for Task Scheduler operations.
///
/// Goes through `ShellExecuteW` directly: building a PowerShell command line
/// would let a quote in the executable path break out of the string.
fn relaunch_as_admin(flag: PCWSTR) {
    let result = current_exe().and_then(|exe| {
        let exe = to_wide(exe);
        // SAFETY: all strings are NUL-terminated and outlive the call.
        let instance = unsafe {
            ShellExecuteW(
                HWND::default(),
                w!("runas"),
                PCWSTR(exe.as_ptr()),
                flag,
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // ShellExecuteW reports success with a value greater than 32
        if instance.0 as usize > 32 {
            Ok(())
        } else {
            Err("Elevation was cancelled or failed.".to_string())
        }
    });
    if let Err(e) = result {
        show_message_box("Elevation Error", &e, true);
    }
}

// ═══════════════════════════════════════════════════════════════════════
// GUI — Management Window
// ═══════════════════════════════════════════════════════════════════════

/// Parse a 16-bit integer from a WPARAM value
fn loword(w: WPARAM) -> u16 {
    (w.0 & 0xFFFF) as u16
}

fn show_message_box(title: &str, text: &str, is_error: bool) {
    let title = to_wide(title);
    let text = to_wide(text);
    let icon = if is_error {
        MB_ICONERROR
    } else {
        MB_ICONINFORMATION
    };
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            HWND::default(),
            PCWSTR(text.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | icon,
        );
    }
}

fn status_text(status: &InstallStatus) -> String {
    let mode = if status.task_exists {
        Some("Admin (Task Scheduler)")
    } else if status.reg_exists {
        Some("User (Registry)")
    } else {
        None
    };
    match (&status.installed_file, mode) {
        (Some(path), Some(mode)) => {
            format!("Status: INSTALLED ({mode})\r\nPath: {}", path.display())
        }
        (Some(_), None) => "Status: File exists but NOT registered".into(),
        (None, Some(_)) => "Status: Autostart exists but file MISSING".into(),
        (None, None) => "Status: NOT INSTALLED".into(),
    }
}

fn update_status_label(hwnd: HWND) {
    let text = to_wide(status_text(&check_install_status()));
    // SAFETY: `text` is NUL-terminated and outlives the call.
    unsafe {
        if let Ok(label) = GetDlgItem(hwnd, i32::from(ID_STATIC_STATUS)) {
            let _ = SetWindowTextW(label, PCWSTR(text.as_ptr()));
        }
    }
}

fn is_admin_checked(hwnd: HWND) -> bool {
    // SAFETY: BM_GETCHECK takes no pointers.
    unsafe {
        GetDlgItem(hwnd, i32::from(ID_CHECK_ADMIN)).is_ok_and(|checkbox| {
            SendMessageW(checkbox, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED
        })
    }
}

fn on_install_click(hwnd: HWND) {
    if is_admin_checked(hwnd) {
        relaunch_as_admin(w!("--do-admin-install"));
        return;
    }
    install_and_report(false);
    update_status_label(hwnd);
}

fn on_uninstall_click(hwnd: HWND) {
    // If installed via Task Scheduler, need admin rights to delete it
    if scheduled_task_exists().unwrap_or(false) {
        relaunch_as_admin(w!("--do-admin-uninstall"));
        return;
    }
    uninstall_and_report();
    update_status_label(hwnd);
}

/// A child control of the management window
struct Control {
    class: PCWSTR,
    text: PCWSTR,
    id: u16,
    style: u32,
    /// x, y, width, height
    rect: [i32; 4],
}

fn create_controls(parent: HWND) {
    const FULL_WIDTH: i32 = WND_WIDTH - 45;
    let control = |class, text, id, style, rect| Control {
        class,
        text,
        id,
        style,
        rect,
    };
    let (label, button) = (w!("STATIC"), w!("BUTTON"));

    #[rustfmt::skip]
    let controls = [
        control(label, w!("Status: checking..."), ID_STATIC_STATUS, 0, [15, 15, FULL_WIDTH, 50]),
        control(button, w!("Status / Refresh"), ID_STATUS, 0, [15, 75, 150, 30]),
        control(button, w!("Install"), ID_INSTALL, 0, [195, 75, 150, 30]),
        control(button, w!("Uninstall"), ID_UNINSTALL, 0, [15, 115, 150, 30]),
        control(button, w!("Exit"), ID_EXIT, 0, [195, 115, 150, 30]),
        control(button, w!("Run as administrator (Task Scheduler)"), ID_CHECK_ADMIN, BS_AUTOCHECKBOX, [15, 155, FULL_WIDTH, 30]),
    ];

    // SAFETY: class names and texts are static NUL-terminated strings, `parent` is
    // the window being created. For child windows the HMENU argument is the control ID.
    unsafe {
        let instance = GetModuleHandleW(PCWSTR::null()).unwrap_or_default();
        for c in controls {
            let [x, y, width, height] = c.rect;
            let _ = CreateWindowExW(
                Default::default(),
                c.class,
                c.text,
                WINDOW_STYLE(c.style) | WS_CHILD | WS_VISIBLE,
                x,
                y,
                width,
                height,
                parent,
                HMENU(usize::from(c.id) as _),
                instance,
                None,
            );
        }
    }
}

unsafe extern "system" fn manage_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CREATE => {
            create_controls(hwnd);
            update_status_label(hwnd);
            LRESULT(0)
        }
        WM_COMMAND => {
            match loword(wparam) {
                ID_STATUS => update_status_label(hwnd),
                ID_INSTALL => on_install_click(hwnd),
                ID_UNINSTALL => on_uninstall_click(hwnd),
                // SAFETY: `hwnd` is the window currently handling the message.
                ID_EXIT => unsafe {
                    let _ = DestroyWindow(hwnd);
                },
                _ => {}
            }
            LRESULT(0)
        }
        // WM_CLOSE is handled by DefWindowProcW, which destroys the window
        WM_DESTROY => {
            // SAFETY: no preconditions.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: forwarding the arguments we were called with.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Wait for the next message. Returns `false` on WM_QUIT and on failure:
/// `GetMessageW` returns -1 on error, which `as_bool()` would treat as success.
fn next_message(msg: &mut MSG) -> bool {
    // SAFETY: `msg` is a valid, writable MSG.
    unsafe { GetMessageW(msg, HWND::default(), 0, 0).0 > 0 }
}

fn dispatch_message(msg: &MSG) {
    // SAFETY: `msg` was filled in by GetMessageW.
    unsafe {
        let _ = TranslateMessage(msg);
        DispatchMessageW(msg);
    }
}

fn run_manage_window() -> windows::core::Result<()> {
    let class_name = w!("CapsSwitcherManager");

    // SAFETY: the class name and title are static strings, and `manage_wndproc`
    // has the signature required of a window procedure.
    unsafe {
        let instance = GetModuleHandleW(PCWSTR::null())?;
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(manage_wndproc),
            hInstance: instance.into(),
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hbrBackground: GetSysColorBrush(COLOR_WINDOW),
            lpszClassName: class_name,
            ..Default::default()
        };

        // A failed registration makes CreateWindowExW fail, which is reported
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            Default::default(),
            class_name,
            w!("CapsSwitcher Manager"),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            WND_WIDTH,
            WND_HEIGHT,
            HWND::default(),
            HMENU::default(),
            instance,
            None,
        )?;
        let _ = ShowWindow(hwnd, SW_SHOW);
    }

    let mut msg = MSG::default();
    while next_message(&mut msg) {
        dispatch_message(&msg);
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════
// Keyboard hook
// ═══════════════════════════════════════════════════════════════════════

/// Whether Caps Lock is currently held down, used to ignore key auto-repeat
static CAPS_PRESSED: AtomicBool = AtomicBool::new(false);

unsafe extern "system" fn keyboard_hook(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    if n_code >= 0 {
        // SAFETY: for non-negative codes Windows passes a pointer to a
        // KBDLLHOOKSTRUCT that is valid for the duration of the call.
        let event = unsafe { &*(l_param.0 as *const KBDLLHOOKSTRUCT) };

        let injected = event.flags.contains(LLKHF_INJECTED);
        if !injected && event.vkCode == u32::from(VK_CAPITAL.0) {
            if event.flags.contains(LLKHF_UP) {
                CAPS_PRESSED.store(false, Ordering::Relaxed);
            } else if !CAPS_PRESSED.swap(true, Ordering::Relaxed) {
                // The hook runs on the thread that installed it, so this reaches
                // our message loop and keeps the hook itself fast.
                // SAFETY: thread messages without pointer arguments.
                unsafe {
                    let _ = PostThreadMessageW(
                        GetCurrentThreadId(),
                        WM_SWITCH_TRIGGER,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            // Swallow the key so Caps Lock never toggles
            return LRESULT(1);
        }
    }

    // SAFETY: forwarding the arguments we were called with. The hook handle
    // argument is ignored by Windows.
    unsafe { CallNextHookEx(HHOOK::default(), n_code, w_param, l_param) }
}

/// An installed low-level keyboard hook, removed on drop
struct KeyboardHook(HHOOK);

impl KeyboardHook {
    fn install() -> windows::core::Result<Self> {
        // SAFETY: `keyboard_hook` has the signature of a hook procedure and
        // lives as long as the module.
        unsafe {
            let module = GetModuleHandleW(PCWSTR::null())?;
            SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), module, 0).map(Self)
        }
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        // SAFETY: the handle came from SetWindowsHookExW and is released only here.
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}

fn get_keyboard_layouts() -> Vec<HKL> {
    // SAFETY: without a buffer the call only returns the number of layouts.
    let count = unsafe { GetKeyboardLayoutList(None) };
    let mut layouts = vec![HKL::default(); usize::try_from(count).unwrap_or(0)];
    if !layouts.is_empty() {
        // SAFETY: the binding passes the slice length, so the API can't overrun it.
        let written = unsafe { GetKeyboardLayoutList(Some(&mut layouts)) };
        layouts.truncate(usize::try_from(written).unwrap_or(0));
    }
    layouts
}

/// Cycles through the keyboard layouts
struct LayoutSwitcher {
    /// Cycle order. Kept here because activating a layout (`KLF_REORDER`) may reorder
    /// the system list, and following that would bounce between two layouts.
    layouts: Vec<HKL>,
    /// The layout we consider active
    current: HKL,
}

impl LayoutSwitcher {
    /// Start from the layout of the foreground window, or the first one if unknown
    fn new() -> Self {
        let layouts = get_keyboard_layouts();
        // SAFETY: both calls accept any handle or thread ID, including zero.
        let foreground =
            unsafe { GetKeyboardLayout(GetWindowThreadProcessId(GetForegroundWindow(), None)) };
        let current = if layouts.contains(&foreground) {
            foreground
        } else {
            layouts.first().copied().unwrap_or_default()
        };
        Self { layouts, current }
    }

    /// Pick up layouts added or removed while we run, preserving the cycle order
    fn refresh(&mut self) {
        let system = get_keyboard_layouts();
        if system.is_empty() {
            return;
        }
        self.layouts.retain(|layout| system.contains(layout));
        for layout in system {
            if !self.layouts.contains(&layout) {
                self.layouts.push(layout);
            }
        }
    }

    fn switch_to_next(&mut self) {
        // SAFETY: no preconditions.
        let hwnd = unsafe { GetForegroundWindow() };
        // PostMessageW with a null window would post to our own queue
        if hwnd.0.is_null() {
            return;
        }
        self.refresh();
        let index = self
            .layouts
            .iter()
            .position(|&layout| layout == self.current)
            .map_or(0, |i| i + 1);
        // Wraps around to the first layout; `None` only if there are no layouts
        let Some(&next) = self.layouts.iter().cycle().nth(index) else {
            return;
        };
        self.current = next;

        let lparam = LPARAM(next.0 as isize);
        // SAFETY: the messages carry a layout handle by value, no pointers.
        unsafe {
            let _ = PostMessageW(hwnd, WM_INPUTLANGCHANGEREQUEST, WPARAM(0), lparam);
            let thread_id = GetWindowThreadProcessId(hwnd, None);
            let _ = PostThreadMessageW(thread_id, WM_INPUTLANGCHANGEREQUEST, WPARAM(0), lparam);
            let _ = ActivateKeyboardLayout(
                next,
                ACTIVATE_KEYBOARD_LAYOUT_FLAGS(KLF_REORDER.0 | KLF_SETFORPROCESS.0),
            );
        }
        let count = self.layouts.len();
        println!("Switched to layout #{}/{count}", index % count + 1);
    }
}

fn caps_lock_event(flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VK_CAPITAL,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

fn ensure_caps_lock_off() {
    // SAFETY: no preconditions.
    let state = unsafe { GetKeyState(i32::from(VK_CAPITAL.0)) };
    if state & 1 == 0 {
        return;
    }
    let inputs = [
        caps_lock_event(KEYBD_EVENT_FLAGS::default()),
        caps_lock_event(KEYEVENTF_KEYUP),
    ];
    // SAFETY: the size argument matches the element type of the slice.
    let sent = unsafe { SendInput(&inputs, mem::size_of::<INPUT>() as i32) };
    if sent as usize != inputs.len() {
        println!("Warning: failed to turn Caps Lock off.");
    }
}

fn print_layouts(layouts: &[HKL]) {
    if layouts.is_empty() {
        println!("No keyboard layouts found.");
        return;
    }
    println!("Available keyboard layouts ({}):", layouts.len());
    for (i, layout) in layouts.iter().enumerate() {
        println!("  {}: {:?}", i + 1, layout);
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Hook runner
// ═══════════════════════════════════════════════════════════════════════

fn print_banner(layouts: &[HKL]) {
    println!("Caps-Switcher: Remapping Caps Lock to keyboard layout switch");
    println!("============================================================");
    println!();
    println!("This application will:");
    println!("  1. Disable Caps Lock functionality");
    println!("  2. Switch keyboard layout (cycling) when Caps Lock is pressed");
    println!("  3. Ensure Caps Lock is always OFF");
    println!();
    print_layouts(layouts);
    println!();
    println!("Press Ctrl+C or close the terminal to exit.");
    println!();
    println!("Keyboard hook installed successfully!");
    println!("Caps Lock is now remapped to switch keyboard layout.");
    println!();
}

/// Install the hook and serve it until the message loop ends.
/// `verbose` is for --console, autostart (--run) stays silent.
fn run_hook(verbose: bool) -> windows::core::Result<()> {
    let mut switcher = LayoutSwitcher::new();
    ensure_caps_lock_off();
    let hook = KeyboardHook::install()?;
    if verbose {
        print_banner(&switcher.layouts);
    }

    let mut msg = MSG::default();
    while next_message(&mut msg) {
        if msg.message == WM_SWITCH_TRIGGER {
            switcher.switch_to_next();
        } else {
            dispatch_message(&msg);
        }
    }

    drop(hook);
    if verbose {
        println!("Keyboard hook removed.");
    }
    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════
// Entry point
// ═══════════════════════════════════════════════════════════════════════

fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let has = |flag: &str| args.iter().any(|arg| arg == flag);

    // ── Admin install / uninstall (re-launched with elevation) ──
    if has("--do-admin-install") {
        install_and_report(true);
    } else if has("--do-admin-uninstall") {
        uninstall_and_report();
    }
    // ── Silent hook mode (autostart via --run) ──
    else if has("--run") {
        if let Err(e) = run_hook(false) {
            report_hook_error(&e);
        }
    }
    // ── Debug hook mode ──
    else if has("--console") || has("-c") || has("--debug") {
        // SAFETY: no preconditions. Fails harmlessly if a console already exists.
        unsafe {
            let _ = AllocConsole();
        }
        if let Err(e) = run_hook(true) {
            report_hook_error(&e);
        }
    }
    // ── Management GUI (default double-click) ──
    else {
        // COM is recommended for ShellExecuteW, used to request elevation
        // SAFETY: called once on the main thread before any COM use.
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        }
        if let Err(e) = run_manage_window() {
            show_message_box("Error", &format!("Failed to create window: {e}"), true);
        }
    }
}

fn report_hook_error(error: &windows::core::Error) {
    show_message_box(
        APP_NAME,
        &format!("Failed to install keyboard hook: {error}\n\nTry running as administrator."),
        true,
    );
}
