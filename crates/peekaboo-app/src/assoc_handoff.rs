//! Hands "set as default viewer" off to the operating system.
//!
//! Peekaboo never changes the OS default handler itself; the Settings button opens the
//! system UI or invokes the platform's default-app mechanism. Nothing here runs at
//! startup, so there are no association prompts or nagging dialogs.

use std::process::Command;

/// Windows Settings deep link to the per-user default apps page.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub const WINDOWS_DEFAULT_APPS_URI: &str = "ms-settings:defaultapps";

/// Open the OS surface where the user can explicitly pick Peekaboo as a default viewer.
pub fn open_default_apps_settings() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    {
        let status = Command::new("cmd.exe")
            .args(["/C", "start", "", WINDOWS_DEFAULT_APPS_URI])
            .status()
            .map_err(|e| crate::fmt!("无法打开 Windows 默认应用设置：{e}", e = e))?;
        if status.success() {
            Ok(())
        } else {
            Err(crate::i18n::tr("无法打开 Windows 默认应用设置").to_string())
        }
    }
    #[cfg(target_os = "macos")]
    {
        let primary = Command::new("open")
            .arg("x-apple.systempreferences:com.apple.ExtensionsPreferences")
            .status();
        if matches!(primary, Ok(status) if status.success()) {
            return Ok(());
        }
        let fallback = Command::new("open")
            .args(["-a", "System Settings"])
            .status()
            .map_err(|e| crate::fmt!("无法打开系统设置：{e}", e = e))?;
        if fallback.success() {
            Ok(())
        } else {
            Err(crate::i18n::tr("无法打开系统设置").to_string())
        }
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let status = Command::new("xdg-mime")
            .args(["default", "peekaboo.desktop", "image/jpeg", "image/png"])
            .status()
            .map_err(|e| crate::fmt!("无法设置默认查看器：{e}", e = e))?;
        if status.success() {
            Ok(())
        } else {
            Err(crate::i18n::tr("xdg-mime 无法设置默认查看器").to_string())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_default_apps_uri_points_at_user_defaults() {
        assert_eq!(WINDOWS_DEFAULT_APPS_URI, "ms-settings:defaultapps");
    }
}
