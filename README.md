# Caps-Switcher

Remaps **Caps Lock → keyboard layout switch**. Caps Lock is fully disabled.

~230 KB single binary, no config, no dependencies.

## Build

```powershell
cargo build --release
```

## Usage

| How | What |
|-----|------|
| **Double-click** | Installer GUI (Status / Install / Uninstall / Exit) |
| `caps-switcher.exe --run` | Silent hook (autostart mode) |
| `caps-switcher.exe --console` | Hook with debug output |

## Installer

- **Install** — copies to `%LOCALAPPDATA%\CapsSwitcher\`, registers autostart, spawns immediately.
- **☑ Run as administrator** — uses Task Scheduler (`/rl highest`) instead of registry. Elevates via UAC prompt once, then starts silently on every login with admin rights.
- **Uninstall** — kills running instances, removes file, registry, and scheduled task.

## Elevated windows

Non-elevated hooks can't switch layout in Task Manager, regedit, admin terminals etc. (UIPI restriction). Check **Run as administrator** during install to fix this.

## Manual autostart

```powershell
# Registry (user-level):
reg add "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v CapsSwitcher /t REG_SZ /d "\"C:\path\to\caps-switcher.exe\" --run" /f

# Task Scheduler (admin):
schtasks /create /tn CapsSwitcher /tr "\"C:\path\to\caps-switcher.exe\" --run" /sc onlogon /rl highest /f
```
