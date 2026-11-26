//! Future-proof secret provider trait for external vaults (1Password, Keychain).

use secrecy::SecretString;

use crate::ctx::Ctx;
use crate::error::CoreResult;

/// Backend trait for pulling secret values from an external vault into the local secrets file.
///
/// In v1, secrets are managed directly in the local mode-`0600` env file. Vault backends
/// implement this trait later without changing downstream shell hooks or resources.
pub trait SecretProvider: Send + Sync {
    /// Human-readable backend name (for example `"1password"` or `"keychain"`).
    fn name(&self) -> &str;

    /// Fetch a single secret value by key name.
    fn fetch(&self, key: &str, ctx: &Ctx) -> CoreResult<Option<SecretString>>;

    /// List available secret key names without exposing values.
    fn list_keys(&self, ctx: &Ctx) -> CoreResult<Vec<String>>;
}
