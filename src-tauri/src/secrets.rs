//! Generic per-platform secret store in the OS keychain. Mirrors `trello.rs`'s
//! keyring usage: service `crate::uitest::KEYRING_SERVICE` (the real app's
//! `com.bugsquad.mezkaa`; a `uitest` build has its own), account =
//! `"{platform}:{field}"`.
//! Keychain I/O is not unit-tested (it hits the real OS keychain) — same posture
//! as `trello.rs`; the pure account-key mapping is tested here.

/// Keychain account name for one platform field, e.g. `("figma","token")` → `"figma:token"`.
pub fn account(platform: &str, field: &str) -> String {
    format!("{platform}:{field}")
}

fn entry(account_name: &str) -> Result<keyring::Entry, String> {
    keyring::Entry::new(crate::uitest::KEYRING_SERVICE, account_name).map_err(|e| format!("keychain error: {e}"))
}

/// Store one secret field for a platform.
pub fn set_secret(platform: &str, field: &str, value: &str) -> Result<(), String> {
    entry(&account(platform, field))?
        .set_password(value)
        .map_err(|e| format!("keychain write failed: {e}"))
}

/// Read one secret field, or `None` if it was never set.
pub fn get_secret(platform: &str, field: &str) -> Result<Option<String>, String> {
    match entry(&account(platform, field))?.get_password() {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("keychain read failed: {e}")),
    }
}

/// Whether a secret field is currently set.
pub fn has_secret(platform: &str, field: &str) -> Result<bool, String> {
    Ok(get_secret(platform, field)?.is_some())
}

/// Delete the given fields for a platform. Missing entries are not an error.
pub fn clear_platform(platform: &str, fields: &[&str]) -> Result<(), String> {
    for field in fields {
        match entry(&account(platform, field))?.delete_password() {
            Ok(()) | Err(keyring::Error::NoEntry) => {}
            Err(e) => return Err(format!("keychain delete failed: {e}")),
        }
    }
    Ok(())
}

/// The keychain "platform" that holds one component's test-account credentials.
/// Computed in Rust so the config-screen writer and the exploration loop's
/// reader can never drift on the key, and prefixed so it cannot collide with an
/// integration platform (e.g. "figma").
pub fn test_account_platform(component_root: &str) -> String {
    format!("testaccount:{}", component_root.trim())
}

/// Read one test-account field for a component. `Ok(None)` when unset.
pub fn test_account_secret(component_root: &str, field: &str) -> Result<Option<String>, String> {
    get_secret(&test_account_platform(component_root), field)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_joins_platform_and_field() {
        assert_eq!(account("figma", "token"), "figma:token");
        assert_eq!(account("jira", "api_token"), "jira:api_token");
        assert_eq!(account("clickup", "token"), "clickup:token");
    }

    #[test]
    fn test_account_platform_is_component_scoped_and_stable() {
        assert_eq!(test_account_platform("/repo/cmp"), "testaccount:/repo/cmp");
        assert_eq!(test_account_platform("  /repo/cmp  "), "testaccount:/repo/cmp", "trimmed");
        assert_ne!(
            test_account_platform("/repo/a"),
            test_account_platform("/repo/b"),
            "different components never share a credential scope"
        );
    }

    #[test]
    fn test_account_platform_is_distinct_from_integration_platforms() {
        // Must not collide with an integration platform key like "figma".
        assert_ne!(test_account_platform("figma"), "figma");
        assert!(test_account_platform("/repo/cmp").starts_with("testaccount:"));
    }
}
