use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use windows::core::PCWSTR;
use windows::Win32::Foundation::ERROR_FILE_NOT_FOUND;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW,
    HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

const RUN_SUBKEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const VALUE_NAME: &str = "RimeVoice";

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(Some(0)).collect()
}

struct RegKeyGuard(HKEY);

impl Drop for RegKeyGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}

pub fn is_enabled() -> bool {
    let subkey = to_wide(RUN_SUBKEY);
    let name = to_wide(VALUE_NAME);
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let _guard = RegKeyGuard(hkey);
        let mut size: u32 = 0;
        let exists = RegQueryValueExW(
            hkey,
            PCWSTR(name.as_ptr()),
            None,
            None,
            None,
            Some(&mut size),
        )
        .is_ok();
        exists && size > 0
    }
}

pub fn set_enabled(enable: bool) -> Result<(), String> {
    let subkey = to_wide(RUN_SUBKEY);
    let name = to_wide(VALUE_NAME);
    unsafe {
        let mut hkey = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut hkey,
            None,
        )
        .ok()
        .map_err(|e| format!("打开或创建开机启动注册表失败: {e}"))?;
        let _guard = RegKeyGuard(hkey);

        if enable {
            let exe = std::env::current_exe().map_err(|e| format!("获取当前程序路径失败: {e}"))?;
            let quoted = format!("\"{}\"", exe.display());
            let wide = to_wide(&quoted);
            let bytes = std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, PCWSTR(name.as_ptr()), Some(0), REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("写入开机启动项失败: {e}"))
        } else {
            let err = RegDeleteValueW(hkey, PCWSTR(name.as_ptr()));
            if err.is_ok() || err == ERROR_FILE_NOT_FOUND {
                Ok(())
            } else {
                err.ok().map_err(|e| format!("移除开机启动项失败: {e}"))
            }
        }
    }
}
