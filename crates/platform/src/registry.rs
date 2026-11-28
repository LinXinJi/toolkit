//! 极简注册表读取（只在 Windows 上编译）。
//!
//! 为什么自己写 FFI 而不用 `winreg`/`windows` crate：
//! 只需要 5 个函数（Open/Enum/Query/Close/ExpandEnv），自己声明最省心，
//! 也不用为几十字节的功能引入一个会跟着 Windows SDK 版本漂移的大依赖。

use std::ptr;

#[cfg(windows)]
mod imp {
    use super::ptr;
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    type Hkey = isize;
    type Lstatus = i32;

    const HKEY_CURRENT_USER: Hkey = 0x8000_0001u32 as isize;
    const HKEY_LOCAL_MACHINE: Hkey = 0x8000_0002u32 as isize;
    const KEY_READ: u32 = 0x2_0019;
    const REG_SZ: u32 = 1;
    const REG_EXPAND_SZ: u32 = 2;
    const REG_MULTI_SZ: u32 = 7;
    /// ERROR_NO_MORE_ITEMS
    const NO_MORE_ITEMS: Lstatus = 259;

    #[link(name = "advapi32")]
    unsafe extern "system" {
        fn RegOpenKeyExW(
            key: Hkey,
            sub_key: *const u16,
            options: u32,
            desired: u32,
            result: *mut Hkey,
        ) -> Lstatus;
        fn RegEnumKeyExW(
            key: Hkey,
            index: u32,
            name: *mut u16,
            name_len: *mut u32,
            reserved: *mut u32,
            class: *mut u16,
            class_len: *mut u32,
            last_write: *mut u64,
        ) -> Lstatus;
        fn RegQueryValueExW(
            key: Hkey,
            value_name: *const u16,
            reserved: *mut u32,
            ty: *mut u32,
            data: *mut u8,
            data_len: *mut u32,
        ) -> Lstatus;
        fn RegCloseKey(key: Hkey) -> Lstatus;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn ExpandEnvironmentStringsW(src: *const u16, dst: *mut u16, len: u32) -> u32;
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[derive(Debug, Clone, Copy)]
    pub enum Root {
        Hklm,
        Hkcu,
    }

    pub struct RegKey {
        h: Hkey,
    }

    impl RegKey {
        pub fn open(root: Root, path: &str) -> Option<RegKey> {
            let root_h = match root {
                Root::Hklm => HKEY_LOCAL_MACHINE,
                Root::Hkcu => HKEY_CURRENT_USER,
            };
            let w = wide(path);
            let mut h: Hkey = 0;
            let rc = unsafe { RegOpenKeyExW(root_h, w.as_ptr(), 0, KEY_READ, &mut h) };
            if rc == 0 {
                Some(RegKey { h })
            } else {
                None
            }
        }

        /// 枚举所有子键名。遇到权限问题就停（返回已拿到的部分）。
        pub fn subkeys(&self) -> Vec<String> {
            let mut out = Vec::new();
            let mut buf = vec![0u16; 1024];
            for i in 0.. {
                if i > 10_000 {
                    break; // 防御性上限
                }
                let mut len = buf.len() as u32;
                let rc = unsafe {
                    RegEnumKeyExW(
                        self.h,
                        i,
                        buf.as_mut_ptr(),
                        &mut len,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                    )
                };
                if rc == NO_MORE_ITEMS {
                    break;
                }
                if rc != 0 {
                    break;
                }
                let name = OsString::from_wide(&buf[..len as usize]);
                if let Some(s) = name.to_str() {
                    out.push(s.to_string());
                }
            }
            out
        }

        /// 读一次原始值：(类型, 字节 buffer)
        fn query_raw(&self, name: &str) -> Option<(u32, Vec<u8>)> {
            let w = wide(name);
            let mut ty: u32 = 0;
            let mut len: u32 = 0;
            let rc = unsafe {
                RegQueryValueExW(
                    self.h,
                    w.as_ptr(),
                    ptr::null_mut(),
                    &mut ty,
                    ptr::null_mut(),
                    &mut len,
                )
            };
            if rc != 0 || len == 0 {
                return None;
            }
            let mut buf = vec![0u8; len as usize + 2];
            let mut len2 = buf.len() as u32;
            let rc = unsafe {
                RegQueryValueExW(
                    self.h,
                    w.as_ptr(),
                    ptr::null_mut(),
                    &mut ty,
                    buf.as_mut_ptr(),
                    &mut len2,
                )
            };
            if rc != 0 {
                return None;
            }
            buf.truncate(len2 as usize);
            Some((ty, buf))
        }

        pub fn string(&self, name: &str) -> Option<String> {
            let (ty, buf) = self.query_raw(name)?;
            if ty != REG_SZ && ty != REG_EXPAND_SZ {
                return None;
            }
            // 去掉尾部若干 0，再按 UTF-16 解码
            let mut units: Vec<u16> = buf
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            while units.last() == Some(&0) {
                units.pop();
            }
            let s = OsString::from_wide(&units).to_string_lossy().to_string();
            let s = s.trim().to_string();
            if s.is_empty() {
                return None;
            }
            if ty == REG_EXPAND_SZ {
                Some(expand_env(&s))
            } else {
                Some(s)
            }
        }

        /// 默认值（未命名值）
        pub fn default_string(&self) -> Option<String> {
            self.string("")
        }

        pub fn multi_string(&self, name: &str) -> Vec<String> {
            let Some((ty, buf)) = self.query_raw(name) else {
                return Vec::new();
            };
            if ty != REG_MULTI_SZ {
                return Vec::new();
            }
            let units: Vec<u16> = buf
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect();
            let mut out = Vec::new();
            let mut cur: Vec<u16> = Vec::new();
            for u in units {
                if u == 0 {
                    if cur.is_empty() {
                        break;
                    }
                    out.push(OsString::from_wide(&cur).to_string_lossy().to_string());
                    cur.clear();
                } else {
                    cur.push(u);
                }
            }
            out
        }

        pub fn u32(&self, name: &str) -> Option<u32> {
            let (ty, buf) = self.query_raw(name)?;
            if ty != 4 || buf.len() < 4 {
                return None;
            }
            Some(u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]))
        }
    }

    impl Drop for RegKey {
        fn drop(&mut self) {
            unsafe {
                RegCloseKey(self.h);
            }
        }
    }

    fn expand_env(s: &str) -> String {
        let w = wide(s);
        let mut buf = vec![0u16; 4096];
        let n =
            unsafe { ExpandEnvironmentStringsW(w.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if n == 0 || n as usize > buf.len() {
            return s.to_string();
        }
        OsString::from_wide(&buf[..n as usize - 1])
            .to_string_lossy()
            .to_string()
    }
}

#[cfg(windows)]
pub use imp::{RegKey, Root};

/// 非 Windows 平台给一个空实现，保证跨平台编译（扫描器会跳过注册表部分）
#[cfg(not(windows))]
mod imp {
    #[derive(Debug, Clone, Copy)]
    pub enum Root {
        Hklm,
        Hkcu,
    }

    pub struct RegKey;
    impl RegKey {
        pub fn open(_root: Root, _path: &str) -> Option<RegKey> {
            None
        }
        pub fn subkeys(&self) -> Vec<String> {
            Vec::new()
        }
        pub fn string(&self, _name: &str) -> Option<String> {
            None
        }
        pub fn default_string(&self) -> Option<String> {
            None
        }
        pub fn multi_string(&self, _name: &str) -> Vec<String> {
            Vec::new()
        }
        pub fn u32(&self, _name: &str) -> Option<u32> {
            None
        }
    }
}

#[cfg(not(windows))]
pub use imp::{RegKey, Root};

/// 是否支持读注册表
pub const SUPPORTED: bool = cfg!(windows);
