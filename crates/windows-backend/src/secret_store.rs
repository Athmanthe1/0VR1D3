//! Provider API key storage (`0VR1D3/<provider>`).
//!
//! - On Windows: Win32 Credential Manager (`CredWriteW`, `CredReadW`, `CredDeleteW`).
//! - On non-Windows (Linux dev/CI): session-only in-memory store. Keys are never
//!   written to `.env`, JSON, `localStorage`, logs, or disk.

use std::fmt;
use zeroize::Zeroizing;

/// Target name prefix in Windows Credential Manager.
pub const SECRET_PREFIX: &str = "0VR1D3";

/// Build the canonical target key `0VR1D3/<provider>`.
pub fn target_name(provider: &str) -> String {
    format!("{SECRET_PREFIX}/{}", provider.trim().to_ascii_lowercase())
}

/// Abstract secret storage backend for provider API keys.
pub trait SecretStore: Send + Sync {
    /// Save or replace the API key for `provider`.
    fn save(&self, provider: &str, secret: &str) -> Result<(), String>;

    /// Read the API key for `provider`, returning `Ok(None)` when absent.
    fn get(&self, provider: &str) -> Result<Option<Zeroizing<String>>, String>;

    /// Check whether a key exists without returning its value.
    fn has(&self, provider: &str) -> Result<bool, String> {
        Ok(self.get(provider)?.is_some())
    }

    /// Delete the API key for `provider` (no-op if not present).
    fn delete(&self, provider: &str) -> Result<(), String>;

    /// Human-readable description of where keys are stored on this platform.
    fn backend_label(&self) -> &'static str;
}

/// Construct the platform-appropriate `SecretStore`.
pub fn default_store() -> Box<dyn SecretStore> {
    #[cfg(windows)]
    {
        Box::new(windows_cred::WindowsCredentialStore)
    }
    #[cfg(not(windows))]
    {
        Box::new(MemorySecretStore::new())
    }
}

/// Session-only in-memory store used on non-Windows platforms and tests.
#[derive(Default)]
pub struct MemorySecretStore {
    entries: std::sync::Mutex<std::collections::HashMap<String, Zeroizing<String>>>,
}

impl MemorySecretStore {
    pub fn new() -> Self {
        Self::default()
    }
}

impl fmt::Debug for MemorySecretStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MemorySecretStore([REDACTED])")
    }
}

impl SecretStore for MemorySecretStore {
    fn save(&self, provider: &str, secret: &str) -> Result<(), String> {
        let trimmed = secret.trim();
        if trimmed.is_empty() {
            return Err("API key cannot be empty".into());
        }
        let mut map = self
            .entries
            .lock()
            .map_err(|_| "secret store lock poisoned".to_string())?;
        map.insert(target_name(provider), Zeroizing::new(trimmed.to_string()));
        Ok(())
    }

    fn get(&self, provider: &str) -> Result<Option<Zeroizing<String>>, String> {
        let map = self
            .entries
            .lock()
            .map_err(|_| "secret store lock poisoned".to_string())?;
        Ok(map.get(&target_name(provider)).cloned())
    }

    fn delete(&self, provider: &str) -> Result<(), String> {
        let mut map = self
            .entries
            .lock()
            .map_err(|_| "secret store lock poisoned".to_string())?;
        map.remove(&target_name(provider));
        Ok(())
    }

    fn backend_label(&self) -> &'static str {
        "Session memory only (non-Windows dev)"
    }
}

#[cfg(windows)]
mod windows_cred {
    use super::{target_name, SecretStore};
    use std::ptr;
    use windows::core::{PCWSTR, PWSTR};
    use windows::Win32::Foundation::ERROR_NOT_FOUND;
    use windows::Win32::Security::Credentials::{
        CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_MAX_CREDENTIAL_BLOB_SIZE,
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
    };
    use zeroize::Zeroizing;

    fn to_wide_null(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    struct CredGuard(*mut CREDENTIALW);

    impl Drop for CredGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CredFree(self.0.cast());
                }
            }
        }
    }

    /// Real Win32 Credential Manager backend.
    pub struct WindowsCredentialStore;

    impl SecretStore for WindowsCredentialStore {
        fn save(&self, provider: &str, secret: &str) -> Result<(), String> {
            let trimmed = secret.trim();
            if trimmed.is_empty() {
                return Err("API key cannot be empty".into());
            }
            let mut blob = Zeroizing::new(trimmed.as_bytes().to_vec());
            if blob.len() > CRED_MAX_CREDENTIAL_BLOB_SIZE as usize {
                return Err(format!(
                    "API key exceeds Windows Credential Manager limit ({CRED_MAX_CREDENTIAL_BLOB_SIZE} bytes)"
                ));
            }
            let mut target_w = to_wide_null(&target_name(provider));
            let mut user_w = to_wide_null("0VR1D3");

            let cred = CREDENTIALW {
                Type: CRED_TYPE_GENERIC,
                TargetName: PWSTR(target_w.as_mut_ptr()),
                CredentialBlobSize: blob.len() as u32,
                CredentialBlob: blob.as_mut_ptr(),
                Persist: CRED_PERSIST_LOCAL_MACHINE,
                UserName: PWSTR(user_w.as_mut_ptr()),
                ..Default::default()
            };

            unsafe { CredWriteW(&cred, 0) }
                .map_err(|e| format!("Credential Manager write failed: {e}"))
        }

        fn get(&self, provider: &str) -> Result<Option<Zeroizing<String>>, String> {
            let target_w = to_wide_null(&target_name(provider));
            let mut cred_ptr: *mut CREDENTIALW = ptr::null_mut();

            let res = unsafe {
                CredReadW(
                    PCWSTR(target_w.as_ptr()),
                    CRED_TYPE_GENERIC,
                    None,
                    &mut cred_ptr,
                )
            };
            if let Err(err) = res {
                if err.code() == ERROR_NOT_FOUND.to_hresult() {
                    return Ok(None);
                }
                return Err(format!("Credential Manager read failed: {err}"));
            }
            if cred_ptr.is_null() {
                return Ok(None);
            }
            let _guard = CredGuard(cred_ptr);

            let bytes = unsafe {
                let cred = &*cred_ptr;
                if cred.CredentialBlobSize == 0 || cred.CredentialBlob.is_null() {
                    Zeroizing::new(Vec::new())
                } else {
                    Zeroizing::new(
                        std::slice::from_raw_parts(
                            cred.CredentialBlob,
                            cred.CredentialBlobSize as usize,
                        )
                        .to_vec(),
                    )
                }
            };
            let text = std::str::from_utf8(&bytes)
                .map_err(|_| "stored credential is not valid UTF-8".to_string())?;
            Ok(Some(Zeroizing::new(text.to_string())))
        }

        fn delete(&self, provider: &str) -> Result<(), String> {
            let target_w = to_wide_null(&target_name(provider));
            match unsafe { CredDeleteW(PCWSTR(target_w.as_ptr()), CRED_TYPE_GENERIC, None) } {
                Ok(()) => Ok(()),
                Err(err) if err.code() == ERROR_NOT_FOUND.to_hresult() => Ok(()),
                Err(err) => Err(format!("Credential Manager delete failed: {err}")),
            }
        }

        fn backend_label(&self) -> &'static str {
            "Windows Credential Manager"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip_and_redacted_debug() {
        let store = MemorySecretStore::new();
        assert!(!store.has("gemini").unwrap());
        assert!(store.save("gemini", "   ").is_err());

        store.save("Gemini", "  secret-value-123  ").unwrap();
        assert!(store.has("gemini").unwrap());
        assert_eq!(
            store.get("gemini").unwrap().unwrap().as_str(),
            "secret-value-123"
        );
        assert!(!format!("{store:?}").contains("secret-value-123"));

        store.delete("gemini").unwrap();
        assert!(!store.has("gemini").unwrap());
        store.delete("gemini").unwrap(); // idempotent
    }

    #[test]
    fn target_name_uses_required_prefix() {
        assert_eq!(target_name("Gemini"), "0VR1D3/gemini");
        assert_eq!(target_name("groq"), "0VR1D3/groq");
    }
}
