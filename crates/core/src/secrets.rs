//! Secret storage. Production uses Windows Credential Manager (via `keyring`);
//! nothing secret is ever written to SQLite or to a plain file.

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

/// The service name of another data folder (fix 1, review H2):
/// `<base>.<16 hex>` of a hash over the folder's normalized absolute path
/// ([`normalized_folder`]), so two spellings of one folder share one store,
/// two folders never do, and no folder but the normal one gets `<base>`.
pub fn service_for_folder(base: &str, dir: &Path) -> String {
    let d = Sha256::digest(normalized_folder(dir).as_bytes());
    let hex: String = d.iter().take(8).map(|b| format!("{b:02x}")).collect();
    format!("{base}.{hex}")
}

/// A folder's path as one string whatever way it was written: absolute,
/// `\` separators, no verbatim prefix (`\\?\`), no trailing separator,
/// lower case (Windows paths are case-insensitive). Nothing is touched on
/// disk and the folder need not exist.
pub fn normalized_folder(dir: &Path) -> String {
    let abs = std::path::absolute(dir).unwrap_or_else(|_| dir.to_path_buf());
    let s = abs.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix("\\\\?\\").unwrap_or(&s).to_string();
    let s = s.strip_prefix("UNC\\").map(|r| format!("\\\\{r}")).unwrap_or(s);
    let mut s = s.trim_end_matches('\\').to_string();
    if s.len() == 2 && s.ends_with(':') {
        s.push('\\');
    }
    s.to_lowercase()
}

/// The namespace of every explicit service name (fix 2, review 2 H2):
/// `ANIME_DESKTOP_SECRET_SERVICE` names a store under it, never outside.
pub const TEST_SERVICE_PREFIX: &str = "anime-desktop-test.";
/// The longest explicit name taken (after the prefix).
pub const MAX_EXPLICIT_SERVICE: usize = 64;

/// An explicit service name as the app takes it (fix 2, review 2 H2).
/// Windows compares a credential's target name without regard to case, so
/// the value is normalized first: trimmed, lower case; then only `a-z`,
/// `0-9`, `.` and `-` are allowed (anything else is refused, not mapped),
/// at most [`MAX_EXPLICIT_SERVICE`] characters; `base` itself (the normal
/// folder's name) is refused by name; and what is left always goes under
/// [`TEST_SERVICE_PREFIX`], so no value, however spelled, is `base` or a
/// name derived from a folder (`<base>.<hex>`). `Ok(None)`: blank, as unset.
pub fn explicit_service_name(base: &str, value: &str) -> Result<Option<String>> {
    let v = value.trim().to_ascii_lowercase();
    if v.is_empty() {
        return Ok(None);
    }
    if v == base.to_ascii_lowercase() {
        anyhow::bail!("ANIME_DESKTOP_SECRET_SERVICE 不能是正式資料夾的服務名稱「{base}」（大小寫怎麼寫都一樣）：明確指定的名稱一律放在「{TEST_SERVICE_PREFIX}」底下，和正式的認證項目分開；要用正式的項目就不要設這個變數（也不要設 ANIME_DESKTOP_DATA_DIR）");
    }
    if v.chars().count() > MAX_EXPLICIT_SERVICE {
        anyhow::bail!("ANIME_DESKTOP_SECRET_SERVICE 太長（最多 {MAX_EXPLICIT_SERVICE} 個字元）");
    }
    if let Some(bad) = v.chars().find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '.' || *c == '-')) {
        anyhow::bail!("ANIME_DESKTOP_SECRET_SERVICE 只能用小寫英文字母、數字、「.」和「-」（不接受「{}」）", bad.escape_default());
    }
    Ok(Some(format!("{TEST_SERVICE_PREFIX}{v}")))
}

pub trait SecretStore: Send + Sync {
    fn get(&self, key: &str) -> Result<Option<String>>;
    fn set(&self, key: &str, value: &str) -> Result<()>;
    fn delete(&self, key: &str) -> Result<()>;
    /// Every key this store holds (fix 4; since fix 5 nothing in the app removes them, docs/phase2a-fix5.md §1).
    fn keys(&self) -> Result<Vec<String>>;
}

/// Windows Credential Manager, one generic credential per key, target
/// `<key>.<service>` (keyring's Windows layout). Visible in Control Panel →
/// Credential Manager → Windows Credentials.
pub struct CredentialManager {
    service: String,
}

impl CredentialManager {
    pub fn new(service: &str) -> Self {
        CredentialManager { service: service.to_string() }
    }
    fn entry(&self, key: &str) -> Result<keyring::Entry> {
        keyring::Entry::new(&self.service, key).context("open credential")
    }
}

impl SecretStore for CredentialManager {
    fn get(&self, key: &str) -> Result<Option<String>> {
        match self.entry(key)?.get_password() {
            Ok(v) => Ok(Some(v)),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(anyhow::anyhow!("read credential {key}: {e}")),
        }
    }
    fn set(&self, key: &str, value: &str) -> Result<()> {
        self.entry(key)?.set_password(value).map_err(|e| anyhow::anyhow!("write credential {key}: {e}"))
    }
    fn delete(&self, key: &str) -> Result<()> {
        match self.entry(key)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(anyhow::anyhow!("delete credential {key}: {e}")),
        }
    }
    /// The generic credentials whose target is `<key>.<service>`.
    fn keys(&self) -> Result<Vec<String>> {
        #[cfg(windows)]
        return cred::generic_targets().map(|ts| {
            let suffix = format!(".{}", self.service);
            ts.into_iter().filter_map(|t| t.strip_suffix(&suffix).filter(|k| !k.is_empty()).map(String::from)).collect()
        });
        #[cfg(not(windows))]
        Ok(vec![])
    }
}

#[cfg(windows)]
mod cred {
    use anyhow::Result;
    use windows_sys::Win32::Foundation::{GetLastError, ERROR_NOT_FOUND};
    use windows_sys::Win32::Security::Credentials::{CredEnumerateW, CredFree, CREDENTIALW, CRED_TYPE_GENERIC};

    /// The target names of this user's generic credentials.
    pub fn generic_targets() -> Result<Vec<String>> {
        let mut count = 0u32;
        let mut list: *mut *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: CredEnumerateW fills `list` with `count` pointers it owns;
        // they are read here and the whole block is given back with CredFree
        unsafe {
            if CredEnumerateW(std::ptr::null(), 0, &mut count, &mut list) == 0 {
                let e = GetLastError();
                if e == ERROR_NOT_FOUND {
                    return Ok(vec![]);
                }
                anyhow::bail!("讀不了 Windows 認證管理員：{}", std::io::Error::from_raw_os_error(e as i32));
            }
            let mut out = vec![];
            for i in 0..count as usize {
                let c = &**list.add(i);
                if c.Type != CRED_TYPE_GENERIC || c.TargetName.is_null() {
                    continue;
                }
                let mut n = 0;
                while *c.TargetName.add(n) != 0 {
                    n += 1;
                }
                out.push(String::from_utf16_lossy(std::slice::from_raw_parts(c.TargetName, n)));
            }
            CredFree(list as *const _);
            Ok(out)
        }
    }
}

#[derive(Default)]
pub struct MemoryStore {
    map: Mutex<HashMap<String, String>>,
}

impl SecretStore for MemoryStore {
    fn get(&self, key: &str) -> Result<Option<String>> {
        Ok(self.map.lock().unwrap().get(key).cloned())
    }
    fn set(&self, key: &str, value: &str) -> Result<()> {
        self.map.lock().unwrap().insert(key.into(), value.into());
        Ok(())
    }
    fn delete(&self, key: &str) -> Result<()> {
        self.map.lock().unwrap().remove(key);
        Ok(())
    }
    fn keys(&self) -> Result<Vec<String>> {
        let mut k: Vec<String> = self.map.lock().unwrap().keys().cloned().collect();
        k.sort();
        Ok(k)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fix 1, H2: one folder, however written, is one service name; another
    /// folder is another; none is the plain base.
    #[test]
    fn fix1_h2_a_folders_service_name_is_stable_and_never_the_plain_base() {
        let a = service_for_folder("anime-desktop", Path::new(r"C:\Users\x\Test Data"));
        assert!(a.starts_with("anime-desktop.") && a.len() == "anime-desktop.".len() + 16, "{a}");
        assert_ne!(a, "anime-desktop");
        for same in [r"c:\users\X\test data\", r"C:/Users/x/Test Data", r"\\?\C:\Users\x\Test Data", r"C:\Users\x\.\Test Data"] {
            assert_eq!(service_for_folder("anime-desktop", Path::new(same)), a, "{same}");
        }
        assert_ne!(service_for_folder("anime-desktop", Path::new(r"C:\Users\x\Test Data 2")), a);
        assert_ne!(service_for_folder("anime-desktop", Path::new(r"D:\Users\x\Test Data")), a);
        assert_eq!(normalized_folder(Path::new(r"C:\")), r"c:\");
        assert_eq!(normalized_folder(Path::new(r"\\?\UNC\server\share\d\")), r"\\server\share\d");
        let rel = service_for_folder("anime-desktop", Path::new("rel"));
        assert_eq!(rel, service_for_folder("anime-desktop", &std::env::current_dir().unwrap().join("rel")), "a relative folder is this process's");
    }

    /// Fix 2, review 2 H2: an explicit service name is normalized (trimmed,
    /// lower case: Windows compares target names without case), restricted
    /// to `a-z 0-9 . -`, and always under the test namespace, so no spelling
    /// of the normal folder's name (or of a folder's derived name) reaches
    /// the owner's entries.
    #[test]
    fn fix2_h2_an_explicit_service_name_is_normalized_and_always_under_the_test_namespace() {
        let base = "anime-desktop";
        assert_eq!(explicit_service_name(base, "").unwrap(), None);
        assert_eq!(explicit_service_name(base, "   ").unwrap(), None, "blank: as unset");
        assert_eq!(explicit_service_name(base, "my-test").unwrap().as_deref(), Some("anime-desktop-test.my-test"));
        assert_eq!(explicit_service_name(base, " My-Test ").unwrap().as_deref(), Some("anime-desktop-test.my-test"), "trimmed, lower case");
        // every spelling of the normal name is refused by name
        for same in ["anime-desktop", "ANIME-DESKTOP", "Anime-Desktop", " anime-desktop ", "aNIME-dESKTOP"] {
            let e = explicit_service_name(base, same).unwrap_err().to_string();
            assert!(e.contains("正式資料夾"), "{same}: {e}");
        }
        // a name that looks like a derived one, or like the normal one with a suffix, lands under the test namespace
        for near in ["anime-desktop.", "anime-desktop.1a2b3c4d5e6f7a8b", "anime-desktop-", "ANIME-DESKTOP.selftest"] {
            let got = explicit_service_name(base, near).unwrap().unwrap();
            assert!(got.starts_with(TEST_SERVICE_PREFIX), "{near}: {got}");
            assert!(!got.eq_ignore_ascii_case(base) && !got.to_ascii_lowercase().starts_with("anime-desktop."), "{near}: {got}");
        }
        // outside the character set: refused, never mapped onto something else
        for bad in ["anime desktop", "anime_desktop", "anime-desktop\\x", "ａnime-desktop", "anime-desktop\u{0}", "a/b", "ä", "anime-desktop\u{200b}"] {
            let e = explicit_service_name(base, bad).unwrap_err().to_string();
            assert!(e.contains("只能用"), "{bad:?}: {e}");
        }
        assert!(explicit_service_name(base, &"a".repeat(65)).is_err());
        assert!(explicit_service_name(base, &"a".repeat(64)).is_ok());
    }

    /// Touches the real Credential Manager under a throw-away service name.
    #[test]
    #[cfg(windows)]
    fn credential_manager_round_trip() {
        let store = CredentialManager::new("anime-desktop.selftest");
        let key = format!("probe-{}", std::process::id());
        store.set(&key, "value-1").unwrap();
        assert_eq!(store.get(&key).unwrap().as_deref(), Some("value-1"));
        store.delete(&key).unwrap();
        assert_eq!(store.get(&key).unwrap(), None);
        store.delete(&key).unwrap(); // deleting twice is fine
    }

    /// Fix 4: the keys of one service are listed, none of another
    /// service's. Under a throw-away service name.
    #[test]
    #[cfg(windows)]
    fn fix4_the_keys_of_this_service_are_listed() {
        let tag = std::process::id();
        let store = CredentialManager::new(&format!("anime-desktop.selftest-{tag}"));
        let other = CredentialManager::new(&format!("anime-desktop.selftest-other-{tag}"));
        let keys = ["trakt-token", "site_device_token@https://yohaneowo.com:443", "site_test_token@http://127.0.0.1:3000"];
        for k in keys {
            store.set(k, "v").unwrap();
        }
        other.set("trakt-token", "x").unwrap();
        let mut found = store.keys().unwrap();
        found.sort();
        let mut want: Vec<String> = keys.iter().map(|k| k.to_string()).collect();
        want.sort();
        assert_eq!(found, want);
        for k in keys {
            store.delete(k).unwrap();
        }
        assert!(store.keys().unwrap().is_empty());
        assert_eq!(other.keys().unwrap(), vec!["trakt-token".to_string()]);
        other.delete("trakt-token").unwrap();
    }
}
