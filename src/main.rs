#![windows_subsystem = "windows"]
#![allow(static_mut_refs)]

use std::mem;
use std::ptr;

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::GetSysColorBrush;
use windows::Win32::System::Console::AllocConsole;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ActivateKeyboardLayout, GetKeyState, GetKeyboardLayout, GetKeyboardLayoutList, SendInput,
    ACTIVATE_KEYBOARD_LAYOUT_FLAGS, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_KEYUP, KLF_REORDER, KLF_SETFORPROCESS, VK_CAPITAL,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetDlgItem,
    GetForegroundWindow, GetMessageW, GetWindowLongPtrW, GetWindowThreadProcessId, MessageBoxW,
    PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW, SendMessageW,
    SetWindowLongPtrW, SetWindowTextW, SetWindowsHookExW, ShowWindow, TranslateMessage,
    UnhookWindowsHookEx, BM_GETCHECK, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, GWLP_USERDATA, HHOOK,
    HMENU, KBDLLHOOKSTRUCT, LLKHF_INJECTED, LLKHF_UP, MB_ICONERROR, MB_ICONINFORMATION, MB_OK, MSG,
    SW_SHOW, WH_KEYBOARD_LL, WM_CLOSE, WM_COMMAND, WM_CREATE, WM_DESTROY,
    WM_INPUTLANGCHANGEREQUEST, WM_KEYDOWN, WM_SYSKEYDOWN, WM_USER, WNDCLASSW, WS_CHILD,
    WS_OVERLAPPEDWINDOW, WS_VISIBLE,
};

// ═══════════════════════════════════════════════════════════════════════
// Keyboard hook globals
// ═══════════════════════════════════════════════════════════════════════

static mut GLOBAL_HOOK: HHOOK = HHOOK(ptr::null_mut());
static mut CAPS_PRESSED: bool = false;
static mut LAYOUT_INDEX: usize = 0;
static mut LAYOUTS: Vec<HKL> = Vec::new();
const WM_SWITCH_TRIGGER: u32 = WM_USER + 1;

// ═══════════════════════════════════════════════════════════════════════
// Management window globals
// ═══════════════════════════════════════════════════════════════════════

const APP_NAME: &str = "CapsSwitcher";
const REG_RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

// Button IDs
const ID_STATUS: u16 = 101;
const ID_INSTALL: u16 = 102;
const ID_UNINSTALL: u16 = 103;
const ID_EXIT: u16 = 104;
const ID_STATIC_STATUS: u16 = 105;
const ID_CHECK_ADMIN: u16 = 106;

const BST_CHECKED: isize = 1;

// Window dimensions
const WND_WIDTH: i32 = 700;
const WND_HEIGHT: i32 = 240;

/// Canonical install path: %LOCALAPPDATA%\CapsSwitcher\caps-switcher.exe
fn canonical_install_path() -> Option<std::path::PathBuf> {
    let local_app_data = std::env::var("LOCALAPPDATA").ok()?;
    Some(
        std::path::PathBuf::from(local_app_data)
            .join("CapsSwitcher")
            .join("caps-switcher.exe"),
    )
}

fn get_exe_path() -> String {
    std::env::current_exe()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_default()
}

/// Status of the installation
struct InstallStatus {
    file_exists: bool,
    reg_exists: bool,
    task_exists: bool,
    path: Option<std::path::PathBuf>,
}

fn scheduled_task_exists() -> bool {
    use std::process::Command;
    Command::new("schtasks")
        .args(["/query", "/tn", APP_NAME])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn scheduled_task_install(exe_path: &str) -> Result<(), String> {
    use std::process::Command;

    // Remove old task if exists
    let _ = Command::new("powershell")
        .args([
            "-Command",
            "Unregister-ScheduledTask -TaskName 'CapsSwitcher' -Confirm:$false -ErrorAction SilentlyContinue",
        ])
        .output();

    let script = format!(
        r#"
$action = New-ScheduledTaskAction -Execute '{}' -Argument '--run'
$trigger = New-ScheduledTaskTrigger -AtLogon
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
$principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -RunLevel Highest -LogonType Interactive
Register-ScheduledTask -TaskName 'CapsSwitcher' -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force
"#,
        exe_path
    );

    let output = Command::new("powershell")
        .args(["-NoProfile", "-Command", &script])
        .output()
        .map_err(|e| format!("Failed to run PowerShell: {}", e))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("Scheduled task creation failed: {}", stderr.trim()))
    }
}

fn scheduled_task_uninstall() -> Result<(), String> {
    use std::process::Command;

    let output = Command::new("powershell")
        .args([
            "-Command",
            "Unregister-ScheduledTask -TaskName 'CapsSwitcher' -Confirm:$false -ErrorAction SilentlyContinue",
        ])
        .output()
        .map_err(|e| format!("Failed to run PowerShell: {}", e))?;

    if output.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("Scheduled task deletion failed: {}", stderr.trim()))
    }
}

fn check_install_status() -> InstallStatus {
    let path = canonical_install_path();
    let file_exists = path.as_ref().map(|p| p.exists()).unwrap_or(false);
    let reg_exists = is_registered();
    let task_exists = scheduled_task_exists();
    InstallStatus {
        file_exists,
        reg_exists,
        task_exists,
        path,
    }
}

fn is_registered() -> bool {
    unsafe {
        use windows::Win32::System::Registry::{
            RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE,
        };
        let key_name = to_wide(REG_RUN_KEY);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_name.as_ptr()),
            0,
            KEY_QUERY_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let val_name = to_wide(APP_NAME);
        let mut data_type = 0u32;
        let mut data_size = 0u32;
        let exists = RegQueryValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            None,
            Some(&mut data_type as *mut u32 as _),
            None,
            Some(&mut data_size),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        exists
    }
}

/// Register the given value in HKCU Run
fn registry_install(value: &str) -> Result<(), String> {
    unsafe {
        use windows::Win32::System::Registry::{
            RegCloseKey, RegCreateKeyW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, REG_SZ,
        };
        let key_name = to_wide(REG_RUN_KEY);
        let mut hkey = HKEY::default();
        if RegCreateKeyW(HKEY_CURRENT_USER, PCWSTR(key_name.as_ptr()), &mut hkey).is_err() {
            return Err("Failed to open/create registry key.".into());
        }

        let val_name = to_wide(APP_NAME);
        let data: Vec<u8> = value.as_bytes().to_vec();
        if RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), 0, REG_SZ, Some(&data)).is_err() {
            let _ = RegCloseKey(hkey);
            return Err("Failed to set registry value.".into());
        }

        let _ = RegCloseKey(hkey);
        Ok(())
    }
}

fn registry_uninstall() -> Result<(), String> {
    unsafe {
        use windows::Win32::System::Registry::{
            RegCloseKey, RegDeleteValueW, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
        };
        let key_name = to_wide(REG_RUN_KEY);
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(key_name.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return Ok(()); // Key doesn't exist — already gone
        }
        let val_name = to_wide(APP_NAME);
        let result = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
        let _ = RegCloseKey(hkey);

        if result.is_ok() || result == windows::Win32::Foundation::ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("Failed to delete registry value: {:?}", result))
        }
    }
}

/// Copy ourselves to the canonical path, then register (registry or scheduled task)
fn do_install(admin: bool) -> Result<String, String> {
    let src = get_exe_path();
    if src.is_empty() {
        return Err("Could not determine current executable path.".into());
    }

    let dest = canonical_install_path().ok_or("Could not determine LOCALAPPDATA path.")?;
    let dest_str = dest.to_string_lossy().to_string();

    // Create parent directory
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create directory: {}", e))?;
    }

    // Copy file
    std::fs::copy(&src, &dest).map_err(|e| format!("Failed to copy executable: {}", e))?;

    if admin {
        // First remove any registry entry (mutually exclusive with task)
        let _ = registry_uninstall();
        scheduled_task_install(&dest_str)?;
    } else {
        // First remove any scheduled task (mutually exclusive with registry)
        let _ = scheduled_task_uninstall();
        let reg_value = format!("\"{}\" --run", dest_str);
        registry_install(&reg_value)?;
    }

    // Spawn the process immediately
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    let _ = Command::new(&dest_str)
        .arg("--run")
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();

    Ok(dest_str)
}

/// Kill all caps-switcher processes except this one
fn kill_other_instances() {
    let current_pid = std::process::id();
    use std::process::Command;
    let filter = format!("PID ne {}", current_pid);
    let _ = Command::new("taskkill")
        .args(["/f", "/im", "caps-switcher.exe", "/fi", &filter])
        .output();
}

/// Remove registry entry, scheduled task, delete file, kill running instances
fn do_uninstall() -> Result<(), String> {
    kill_other_instances();

    // Remove both possible autostart methods
    let _ = registry_uninstall();
    let _ = scheduled_task_uninstall();

    // Delete the installed file
    if let Some(dest) = canonical_install_path() {
        if dest.exists() {
            std::fs::remove_file(&dest)
                .map_err(|e| format!("Failed to delete installed file: {}", e))?;
        }
        if let Some(parent) = dest.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }

    Ok(())
}

// ═══════════════════════════════════════════════════════════════════════
// GUI — Management Window
// ═══════════════════════════════════════════════════════════════════════

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Parse a 16-bit integer from a WPARAM value
fn loword(w: WPARAM) -> u16 {
    (w.0 & 0xFFFF) as u16
}

unsafe fn update_status_label(hwnd: HWND) {
    let status = check_install_status();
    let installed = status.file_exists && (status.reg_exists || status.task_exists);
    let mode = if status.task_exists {
        "Admin (Task Scheduler)"
    } else if status.reg_exists {
        "User (Registry)"
    } else {
        ""
    };

    let text = if installed {
        format!(
            "Status: INSTALLED ({})\r\nPath: {}",
            mode,
            status
                .path
                .as_ref()
                .map(|p| p.to_string_lossy().to_string())
                .unwrap_or_default()
        )
    } else if status.file_exists && !status.reg_exists && !status.task_exists {
        "Status: File exists but NOT registered".to_string()
    } else if !status.file_exists && (status.reg_exists || status.task_exists) {
        "Status: Autostart exists but file MISSING".to_string()
    } else {
        "Status: NOT INSTALLED".to_string()
    };

    let wide = to_wide(&text);
    let static_hwnd = HWND(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as _);
    let _ = SetWindowTextW(static_hwnd, PCWSTR(wide.as_ptr()));
}

fn is_admin_checked(hwnd: HWND) -> bool {
    unsafe {
        let checkbox_res = GetDlgItem(hwnd, ID_CHECK_ADMIN as _);
        if let Ok(checkbox) = checkbox_res {
            SendMessageW(checkbox, BM_GETCHECK, WPARAM(0), LPARAM(0)).0 == BST_CHECKED
        } else {
            false
        }
    }
}

/// Re-launch ourselves with admin privileges for Task Scheduler operations
fn relaunch_as_admin(flag: &str) {
    let exe = get_exe_path();
    use std::process::Command;
    let _ = Command::new("powershell")
        .args([
            "-Command",
            &format!(
                "Start-Process '{}' -ArgumentList '{}' -Verb RunAs",
                exe, flag
            ),
        ])
        .spawn();
}

unsafe fn on_status_click(hwnd: HWND) {
    update_status_label(hwnd);
}

unsafe fn on_install_click(hwnd: HWND) {
    let admin = is_admin_checked(hwnd);

    if admin {
        relaunch_as_admin("--do-admin-install");
        return;
    }

    match do_install(false) {
        Ok(dest) => {
            show_message_box(
                "CapsSwitcher",
                &format!(
                    "Successfully installed!\n\nMode: User (Registry)\nPath: {}\n\nCapsSwitcher will start automatically on next login.",
                    dest
                ),
                false,
            );
            update_status_label(hwnd);
        }
        Err(e) => {
            show_message_box(
                "Install Error",
                &format!("Failed to install:\n\n{}", e),
                true,
            );
        }
    }
}

unsafe fn on_uninstall_click(hwnd: HWND) {
    // If installed via Task Scheduler, need admin rights to delete it
    if scheduled_task_exists() {
        relaunch_as_admin("--do-admin-uninstall");
        return;
    }

    match do_uninstall() {
        Ok(()) => {
            show_message_box("CapsSwitcher", "Successfully uninstalled.", false);
            update_status_label(hwnd);
        }
        Err(e) => {
            show_message_box("Uninstall Error", &e, true);
        }
    }
}

fn show_message_box(title: &str, text: &str, is_error: bool) {
    unsafe {
        let title_wide = to_wide(title);
        let text_wide = to_wide(text);
        let icon = if is_error {
            MB_ICONERROR
        } else {
            MB_ICONINFORMATION
        };
        MessageBoxW(
            HWND(ptr::null_mut()),
            PCWSTR(text_wide.as_ptr()),
            PCWSTR(title_wide.as_ptr()),
            MB_OK | icon,
        );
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
            // Title
            let title = to_wide("CapsSwitcher Manager");
            let _ = SetWindowTextW(hwnd, PCWSTR(title.as_ptr()));

            let h_instance = GetModuleHandleW(PCWSTR::null()).unwrap();

            // Status label
            let static_hwnd = CreateWindowExW(
                Default::default(),
                PCWSTR(to_wide("STATIC").as_ptr()),
                PCWSTR(to_wide("Status: checking...").as_ptr()),
                WS_CHILD | WS_VISIBLE,
                15,
                15,
                WND_WIDTH - 45,
                50,
                hwnd,
                HMENU(ID_STATIC_STATUS as _),
                h_instance,
                None,
            );
            if let Ok(sh) = static_hwnd {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, sh.0 as _);
            }

            // Buttons
            let btn_style = WS_CHILD | WS_VISIBLE;
            let btn_w = 150;
            let btn_h = 30;
            let left_col = 15;
            let right_col = 195;
            let mut y = 75;

            let _ = CreateWindowExW(
                Default::default(),
                PCWSTR(to_wide("BUTTON").as_ptr()),
                PCWSTR(to_wide("Status / Refresh").as_ptr()),
                btn_style,
                left_col,
                y,
                btn_w,
                btn_h,
                hwnd,
                HMENU(ID_STATUS as _),
                h_instance,
                None,
            );

            let _ = CreateWindowExW(
                Default::default(),
                PCWSTR(to_wide("BUTTON").as_ptr()),
                PCWSTR(to_wide("Install").as_ptr()),
                btn_style,
                right_col,
                y,
                btn_w,
                btn_h,
                hwnd,
                HMENU(ID_INSTALL as _),
                h_instance,
                None,
            );

            y += 40;
            let _ = CreateWindowExW(
                Default::default(),
                PCWSTR(to_wide("BUTTON").as_ptr()),
                PCWSTR(to_wide("Uninstall").as_ptr()),
                btn_style,
                left_col,
                y,
                btn_w,
                btn_h,
                hwnd,
                HMENU(ID_UNINSTALL as _),
                h_instance,
                None,
            );

            let _ = CreateWindowExW(
                Default::default(),
                PCWSTR(to_wide("BUTTON").as_ptr()),
                PCWSTR(to_wide("Exit").as_ptr()),
                btn_style,
                right_col,
                y,
                btn_w,
                btn_h,
                hwnd,
                HMENU(ID_EXIT as _),
                h_instance,
                None,
            );

            // "Run as administrator" checkbox
            y += 40;
            const BS_AUTOCHECKBOX_VAL: u32 = 0x0003;
            let chk_style = windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                BS_AUTOCHECKBOX_VAL | (WS_CHILD | WS_VISIBLE).0,
            );
            let _ = CreateWindowExW(
                Default::default(),
                PCWSTR(to_wide("BUTTON").as_ptr()),
                PCWSTR(to_wide("Run as administrator (Task Scheduler)").as_ptr()),
                chk_style,
                left_col,
                y,
                WND_WIDTH - 45,
                btn_h,
                hwnd,
                HMENU(ID_CHECK_ADMIN as _),
                h_instance,
                None,
            );

            update_status_label(hwnd);
            LRESULT(0)
        }
        WM_COMMAND => {
            match loword(wparam) {
                ID_STATUS => on_status_click(hwnd),
                ID_INSTALL => on_install_click(hwnd),
                ID_UNINSTALL => on_uninstall_click(hwnd),
                ID_EXIT => {
                    PostQuitMessage(0);
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

unsafe fn run_manage_window() {
    let h_instance = GetModuleHandleW(PCWSTR::null()).unwrap();

    let class_name = to_wide("CapsSwitcherManager");

    let wc = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(manage_wndproc),
        hInstance: h_instance.into(),
        hCursor: windows::Win32::UI::WindowsAndMessaging::LoadCursorW(
            None,
            windows::Win32::UI::WindowsAndMessaging::IDC_ARROW,
        )
        .unwrap(),
        hbrBackground: GetSysColorBrush(windows::Win32::Graphics::Gdi::COLOR_WINDOW),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };

    RegisterClassW(&wc);

    let title = to_wide("CapsSwitcher Manager");

    let hwnd_res = CreateWindowExW(
        Default::default(),
        PCWSTR(class_name.as_ptr()),
        PCWSTR(title.as_ptr()),
        WS_OVERLAPPEDWINDOW,
        CW_USEDEFAULT,
        CW_USEDEFAULT,
        WND_WIDTH,
        WND_HEIGHT,
        HWND(ptr::null_mut()),
        HMENU(ptr::null_mut()),
        h_instance,
        None,
    );

    let hwnd = match hwnd_res {
        Ok(h) if !h.0.is_null() => h,
        _ => {
            show_message_box("Error", "Failed to create window.", true);
            return;
        }
    };

    let _ = ShowWindow(hwnd, SW_SHOW);

    let mut msg: MSG = MSG::default();
    while GetMessageW(&mut msg, HWND(ptr::null_mut()), 0, 0).as_bool() {
        let _ = TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Keyboard hook
// ═══════════════════════════════════════════════════════════════════════

unsafe extern "system" fn keyboard_hook(n_code: i32, w_param: WPARAM, l_param: LPARAM) -> LRESULT {
    if n_code >= 0 {
        let kb_struct = &*(l_param.0 as *const KBDLLHOOKSTRUCT);

        if kb_struct.flags & LLKHF_INJECTED == LLKHF_INJECTED {
            return CallNextHookEx(GLOBAL_HOOK, n_code, w_param, l_param);
        }

        if kb_struct.vkCode == VK_CAPITAL.0 as u32 {
            let is_key_up = kb_struct.flags & LLKHF_UP == LLKHF_UP;
            let is_key_down =
                w_param.0 == (WM_KEYDOWN as usize) || w_param.0 == (WM_SYSKEYDOWN as usize);

            if is_key_down && !is_key_up && !CAPS_PRESSED {
                CAPS_PRESSED = true;
                let thread_id = GetCurrentThreadId();
                PostThreadMessageW(thread_id, WM_SWITCH_TRIGGER, WPARAM(0), LPARAM(0)).ok();
            } else if is_key_up {
                CAPS_PRESSED = false;
            }

            return LRESULT(1);
        }
    }

    CallNextHookEx(GLOBAL_HOOK, n_code, w_param, l_param)
}

fn get_keyboard_layouts() -> Vec<HKL> {
    unsafe {
        let count = GetKeyboardLayoutList(None);
        if count <= 0 {
            return vec![];
        }
        let mut layouts = vec![HKL::default(); count as usize];
        let actual_count = GetKeyboardLayoutList(Some(&mut layouts));
        if actual_count <= 0 {
            return vec![];
        }
        layouts.truncate(actual_count as usize);
        layouts
    }
}

unsafe fn switch_to_next_layout() {
    if LAYOUTS.is_empty() {
        return;
    }
    let count = LAYOUTS.len();
    LAYOUT_INDEX = (LAYOUT_INDEX + 1) % count;
    let next_hkl = LAYOUTS[LAYOUT_INDEX];

    let hwnd = GetForegroundWindow();
    let _ = PostMessageW(
        hwnd,
        WM_INPUTLANGCHANGEREQUEST,
        WPARAM(0),
        LPARAM(next_hkl.0 as isize),
    );
    let thread_id = GetWindowThreadProcessId(hwnd, None);
    let _ = PostThreadMessageW(
        thread_id,
        WM_INPUTLANGCHANGEREQUEST,
        WPARAM(0),
        LPARAM(next_hkl.0 as _),
    );
    let _ = ActivateKeyboardLayout(
        next_hkl,
        ACTIVATE_KEYBOARD_LAYOUT_FLAGS(KLF_REORDER.0 | KLF_SETFORPROCESS.0),
    );
    println!("Switched to layout #{}/{}", LAYOUT_INDEX + 1, count);
}

fn ensure_caps_lock_off() {
    unsafe {
        let state = GetKeyState(VK_CAPITAL.0 as i32);
        if state & 1 == 1 {
            let mut inputs: [INPUT; 2] = [
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VK_CAPITAL,
                            wScan: 0,
                            dwFlags: Default::default(),
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                },
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VK_CAPITAL,
                            wScan: 0,
                            dwFlags: KEYEVENTF_KEYUP,
                            time: 0,
                            dwExtraInfo: 0,
                        },
                    },
                },
            ];
            SendInput(&mut inputs, mem::size_of::<INPUT>() as i32);
        }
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
// Hook runners
// ═══════════════════════════════════════════════════════════════════════

unsafe fn init_hook_state() {
    LAYOUTS = get_keyboard_layouts();
    let foreground_thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
    let current = GetKeyboardLayout(foreground_thread);
    if let Some(idx) = LAYOUTS.iter().position(|&l| l == current) {
        LAYOUT_INDEX = idx;
    }
}

unsafe fn run_hook_loop() {
    ensure_caps_lock_off();

    let h_module = GetModuleHandleW(PCWSTR::null()).expect("Failed to get module handle");

    GLOBAL_HOOK = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_hook), h_module, 0)
        .expect("Failed to install keyboard hook. Try running as administrator.");

    let mut msg: MSG = MSG::default();
    while GetMessageW(&mut msg, HWND(ptr::null_mut()), 0, 0).as_bool() {
        match msg.message {
            WM_SWITCH_TRIGGER => {
                switch_to_next_layout();
            }
            _ => {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }

    let _ = UnhookWindowsHookEx(GLOBAL_HOOK);
}

/// Silent hook mode — no console output (used for autostart via --run)
unsafe fn run_hook_silent() {
    init_hook_state();
    run_hook_loop();
}

/// Verbose hook mode — with console output (used for --console)
unsafe fn run_hook_verbose() {
    init_hook_state();

    println!("Caps-Switcher: Remapping Caps Lock to keyboard layout switch");
    println!("============================================================");
    println!();
    println!("This application will:");
    println!("  1. Disable Caps Lock functionality");
    println!("  2. Switch keyboard layout (cycling) when Caps Lock is pressed");
    println!("  3. Ensure Caps Lock is always OFF");
    println!();

    print_layouts(&LAYOUTS);
    println!();
    println!("Press Ctrl+C or close the terminal to exit.");
    println!();
    println!("Keyboard hook installed successfully!");
    println!("Caps Lock is now remapped to switch keyboard layout.");
    println!();

    run_hook_loop();
    println!("Keyboard hook removed.");
}

// ═══════════════════════════════════════════════════════════════════════
// Entry point
// ═══════════════════════════════════════════════════════════════════════

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let run_mode = args.iter().any(|a| a == "--run");
    let debug_mode = args
        .iter()
        .any(|a| a == "--console" || a == "-c" || a == "--debug");
    let install_admin_mode = args.iter().any(|a| a == "--do-admin-install");
    let uninstall_admin_mode = args.iter().any(|a| a == "--do-admin-uninstall");

    // ── Admin install (re-launched with elevation) ──
    if install_admin_mode {
        match do_install(true) {
            Ok(dest) => {
                show_message_box(
                    "CapsSwitcher",
                    &format!("Successfully installed as Administrator!\n\nMode: Admin (Task Scheduler)\nPath: {}\n\nWill start automatically on next login.", dest),
                    false,
                );
            }
            Err(e) => {
                show_message_box("Install Error", &format!("Failed to install: {}", e), true);
            }
        }
        return;
    }

    // ── Admin uninstall (re-launched with elevation) ──
    if uninstall_admin_mode {
        match do_uninstall() {
            Ok(()) => {
                show_message_box("CapsSwitcher", "Successfully uninstalled.", false);
            }
            Err(e) => {
                show_message_box("Uninstall Error", &e, true);
            }
        }
        return;
    }

    // ── Silent hook mode (autostart via --run) ──
    if run_mode {
        unsafe {
            run_hook_silent();
        }
        return;
    }

    // ── Debug hook mode ──
    if debug_mode {
        unsafe {
            let _ = AllocConsole();
            run_hook_verbose();
        }
        return;
    }

    // ── Management GUI (default double-click) ──
    unsafe {
        run_manage_window();
    }
}
