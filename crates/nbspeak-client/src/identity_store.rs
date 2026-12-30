//! 本机身份存储：凭证走 Windows 凭据管理器，资料走 `%LOCALAPPDATA%\nbspeak\profile.json`。

use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

pub const CREDENTIAL_TARGET: &str = "nbspeak/device-token";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredIdentity {
    pub user_id: String,
    pub nickname: String,
    pub token: String,
}

/// 应用数据目录：`%LOCALAPPDATA%\nbspeak`。
pub fn default_app_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir());
    base.join("nbspeak")
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct ProfileFile {
    user_id: String,
    nickname: String,
}

/// 凭证后端（Windows 凭据管理器 / 测试内存假实现）。
pub trait CredentialStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, String>;
    fn save(&self, token: &str) -> Result<(), String>;
    fn clear(&self) -> Result<(), String>;
}

/// 本机身份持久化抽象。
pub trait IdentityStore: Send + Sync {
    fn load(&self) -> Result<Option<StoredIdentity>, String>;
    fn save(&self, identity: &StoredIdentity) -> Result<(), String>;
    fn clear(&self) -> Result<(), String>;
}

/// `profile.json` + 凭证后端的本地实现。
pub struct LocalIdentityStore {
    root: PathBuf,
    credentials: Box<dyn CredentialStore>,
}

impl LocalIdentityStore {
    pub fn new(root: impl Into<PathBuf>, credentials: Box<dyn CredentialStore>) -> Self {
        LocalIdentityStore {
            root: root.into(),
            credentials,
        }
    }

    pub fn with_default_credentials(root: impl Into<PathBuf>) -> Self {
        Self::new(root, Box::new(PlatformCredentialStore::default()))
    }

    pub fn profile_path(&self) -> PathBuf {
        self.root.join("profile.json")
    }
}

impl IdentityStore for LocalIdentityStore {
    fn load(&self) -> Result<Option<StoredIdentity>, String> {
        let token = match self.credentials.load() {
            Ok(token) => token,
            Err(_) => return Err("读取本机凭证失败".to_string()),
        };
        let profile = match std::fs::read(self.profile_path()) {
            Ok(bytes) => serde_json::from_slice::<ProfileFile>(&bytes).ok(),
            Err(err) if err.kind() == ErrorKind::NotFound => None,
            Err(_) => {
                let _ = self.clear();
                return Ok(None);
            }
        };
        match (token, profile) {
            (Some(token), Some(profile))
                if !token.trim().is_empty()
                    && !profile.user_id.trim().is_empty()
                    && !profile.nickname.trim().is_empty() =>
            {
                Ok(Some(StoredIdentity {
                    user_id: profile.user_id,
                    nickname: profile.nickname,
                    token,
                }))
            }
            (None, None) => Ok(None),
            _ => {
                // 两者缺一或损坏：清理残留，按无身份处理。
                let _ = self.clear();
                Ok(None)
            }
        }
    }

    fn save(&self, identity: &StoredIdentity) -> Result<(), String> {
        std::fs::create_dir_all(&self.root).map_err(|_| "创建本机数据目录失败".to_string())?;
        let profile = ProfileFile {
            user_id: identity.user_id.clone(),
            nickname: identity.nickname.clone(),
        };
        let bytes = serde_json::to_vec(&profile).map_err(|_| "保存本机资料失败".to_string())?;
        let path = self.profile_path();
        let tmp = self.root.join("profile.json.tmp");
        std::fs::write(&tmp, &bytes).map_err(|_| "写入本机资料失败".to_string())?;
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::write(&path, &bytes);
        }
        // 先资料后凭证；凭证失败时回滚资料，避免半写状态。
        if self.credentials.save(&identity.token).is_err() {
            let _ = std::fs::remove_file(&path);
            return Err("保存本机凭证失败".to_string());
        }
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        let cred_err = self.credentials.clear().err().is_some();
        let file_err = match std::fs::remove_file(self.profile_path()) {
            Ok(()) => false,
            Err(err) if err.kind() == ErrorKind::NotFound => false,
            Err(_) => true,
        };
        if cred_err || file_err {
            Err("清除本机身份失败".to_string())
        } else {
            Ok(())
        }
    }
}

/// 内存凭证后端（单元测试，不触碰真实系统凭据）。
#[derive(Default)]
pub struct MemoryCredentialStore {
    token: Mutex<Option<String>>,
}

impl MemoryCredentialStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl CredentialStore for MemoryCredentialStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(self.token.lock().unwrap_or_else(|p| p.into_inner()).clone())
    }

    fn save(&self, token: &str) -> Result<(), String> {
        *self.token.lock().unwrap_or_else(|p| p.into_inner()) = Some(token.to_string());
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        *self.token.lock().unwrap_or_else(|p| p.into_inner()) = None;
        Ok(())
    }
}

/// 纯内存身份存储（单测/场景使用）。
#[derive(Default)]
pub struct MemoryIdentityStore {
    identity: Mutex<Option<StoredIdentity>>,
}

impl MemoryIdentityStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn snapshot(&self) -> Option<StoredIdentity> {
        self.identity.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }
}

impl IdentityStore for MemoryIdentityStore {
    fn load(&self) -> Result<Option<StoredIdentity>, String> {
        Ok(self.snapshot())
    }

    fn save(&self, identity: &StoredIdentity) -> Result<(), String> {
        *self.identity.lock().unwrap_or_else(|p| p.into_inner()) = Some(identity.clone());
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        *self.identity.lock().unwrap_or_else(|p| p.into_inner()) = None;
        Ok(())
    }
}

#[cfg(windows)]
pub struct PlatformCredentialStore;

#[cfg(windows)]
impl Default for PlatformCredentialStore {
    fn default() -> Self {
        PlatformCredentialStore
    }
}

#[cfg(windows)]
impl PlatformCredentialStore {
    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }
}

#[cfg(windows)]
impl CredentialStore for PlatformCredentialStore {
    fn load(&self) -> Result<Option<String>, String> {
        use windows_sys::Win32::Security::Credentials::{
            CRED_TYPE_GENERIC, CREDENTIALW, CredFree, CredReadW,
        };
        let target = Self::wide(CREDENTIAL_TARGET);
        let mut cred_ptr: *mut CREDENTIALW = std::ptr::null_mut();
        let ok = unsafe {
            CredReadW(
                target.as_ptr(),
                CRED_TYPE_GENERIC,
                0,
                &mut cred_ptr as *mut *mut CREDENTIALW,
            )
        };
        if ok == 0 {
            return Ok(None);
        }
        if cred_ptr.is_null() {
            return Ok(None);
        }
        let result = unsafe {
            let cred = &*cred_ptr;
            let len = cred.CredentialBlobSize as usize;
            if cred.CredentialBlob.is_null() || len == 0 {
                Ok(None)
            } else {
                let slice = std::slice::from_raw_parts(cred.CredentialBlob, len);
                String::from_utf8(slice.to_vec())
                    .map(Some)
                    .map_err(|_| "本机凭证格式无效".to_string())
            }
        };
        unsafe { CredFree(cred_ptr as *const core::ffi::c_void) };
        result
    }

    fn save(&self, token: &str) -> Result<(), String> {
        use windows_sys::Win32::Security::Credentials::{
            CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredWriteW,
        };
        let mut target = Self::wide(CREDENTIAL_TARGET);
        let mut username = Self::wide("nbspeak");
        let mut blob = token.as_bytes().to_vec();
        let cred = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: target.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            CredentialBlob: blob.as_mut_ptr(),
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            UserName: username.as_mut_ptr(),
            ..Default::default()
        };
        let ok = unsafe { CredWriteW(&cred, 0) };
        if ok == 0 {
            Err("写入本机凭证失败".to_string())
        } else {
            Ok(())
        }
    }

    fn clear(&self) -> Result<(), String> {
        use windows_sys::Win32::Security::Credentials::{CRED_TYPE_GENERIC, CredDeleteW};
        let target = Self::wide(CREDENTIAL_TARGET);
        let ok = unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) };
        // 不存在也视为成功
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() == Some(1168) {
                return Ok(());
            }
        }
        Ok(())
    }
}

#[cfg(not(windows))]
#[derive(Default)]
pub struct PlatformCredentialStore;

#[cfg(not(windows))]
impl CredentialStore for PlatformCredentialStore {
    fn load(&self) -> Result<Option<String>, String> {
        Ok(None)
    }
    fn save(&self, _token: &str) -> Result<(), String> {
        Err("当前平台不支持系统凭证存储".to_string())
    }
    fn clear(&self) -> Result<(), String> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_root(tag: &str) -> PathBuf {
        let n = COUNTER.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!(
            "nbspeak-identity-{tag}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn save_load_clear_roundtrip_with_memory_credentials() {
        let root = temp_root("roundtrip");
        let store = LocalIdentityStore::new(&root, Box::new(MemoryCredentialStore::new()));
        assert_eq!(store.load().unwrap(), None);
        let identity = StoredIdentity {
            user_id: "u1".into(),
            nickname: "小明".into(),
            token: "raw-token-value".into(),
        };
        store.save(&identity).unwrap();
        assert_eq!(store.load().unwrap(), Some(identity.clone()));
        // 凭证明文不落在 profile.json
        let profile = std::fs::read_to_string(store.profile_path()).unwrap();
        assert!(!profile.contains("raw-token-value"));
        assert!(profile.contains("小明"));
        store.clear().unwrap();
        assert_eq!(store.load().unwrap(), None);
        assert!(!store.profile_path().exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_or_corrupt_half_cleans_residue() {
        let root = temp_root("residue");
        let store = LocalIdentityStore::new(&root, Box::new(MemoryCredentialStore::new()));
        // 只有资料没有凭证
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(
            store.profile_path(),
            r#"{"user_id":"u1","nickname":"小明"}"#.as_bytes(),
        )
        .unwrap();
        assert_eq!(store.load().unwrap(), None);
        assert!(!store.profile_path().exists(), "残留资料应被清理");

        // 只有凭证没有资料
        let creds = MemoryCredentialStore::new();
        creds.save("token-only").unwrap();
        let store = LocalIdentityStore::new(&root, Box::new(creds));
        assert_eq!(store.load().unwrap(), None);
        // 清理后凭证也被清空
        assert!(store.credentials.load().unwrap().is_none());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn credential_failure_rolls_back_profile() {
        struct FailingCreds;
        impl CredentialStore for FailingCreds {
            fn load(&self) -> Result<Option<String>, String> {
                Ok(None)
            }
            fn save(&self, _: &str) -> Result<(), String> {
                Err("fail".into())
            }
            fn clear(&self) -> Result<(), String> {
                Ok(())
            }
        }
        let root = temp_root("rollback");
        let store = LocalIdentityStore::new(&root, Box::new(FailingCreds));
        let identity = StoredIdentity {
            user_id: "u1".into(),
            nickname: "小明".into(),
            token: "t".into(),
        };
        assert!(store.save(&identity).is_err());
        assert!(!store.profile_path().exists(), "凭证失败应回滚资料");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn memory_identity_store_is_isolated() {
        let store = MemoryIdentityStore::new();
        assert_eq!(store.load().unwrap(), None);
        let id = StoredIdentity {
            user_id: "u".into(),
            nickname: "n".into(),
            token: "t".into(),
        };
        store.save(&id).unwrap();
        assert_eq!(store.snapshot(), Some(id));
        store.clear().unwrap();
        assert_eq!(store.snapshot(), None);
    }
}
