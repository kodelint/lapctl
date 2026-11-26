//! Safe parser, serializer, and POSIX shell exporter for local `secrets.env` files.
//!
//! Secret values are held in `secrecy::SecretString` and are never included in error messages.

use std::collections::BTreeMap;
use std::path::Path;

use lapctl_config::ShellKind;
use lapctl_core::{CoreError, CoreResult, Fs};
use secrecy::{ExposeSecret, SecretString};
use zeroize::Zeroize;

/// Validate that a secret variable name matches `[A-Za-z_][A-Za-z0-9_]*`.
pub fn is_valid_secret_key(key: &str) -> bool {
    let mut chars = key.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == '_') {
        return false;
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Safely wrap a value in POSIX single quotes (`'...'`, escaping embedded `'` as `'\''`).
pub fn shell_single_quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

/// In-memory collection of secrets loaded from a local mode-`0600` file.
#[derive(Default)]
pub struct SecretStore {
    entries: BTreeMap<String, SecretString>,
}

impl std::fmt::Debug for SecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let keys: Vec<&String> = self.entries.keys().collect();
        f.debug_struct("SecretStore").field("keys", &keys).finish()
    }
}

impl SecretStore {
    /// Create an empty [`SecretStore`].
    pub fn new() -> Self {
        Self::default()
    }

    /// Load and parse a secrets file via [`Fs`]. Returns an empty store if the file does not exist.
    pub fn load(fs: &dyn Fs, path: &Path) -> CoreResult<Self> {
        if !fs.exists(path) {
            return Ok(Self::new());
        }
        let mut raw = fs.read_to_string(path)?;
        let parsed = parse_secrets_str(&raw);
        raw.zeroize();
        parsed
    }

    /// Persist all secrets in normalized `KEY=value` form and enforce Unix mode `0600`.
    pub fn save(&self, fs: &dyn Fs, path: &Path) -> CoreResult<()> {
        let mut content =
            String::from("# Managed by lapctl secrets. Keep mode 0600. Never commit.\n");
        for (key, secret) in &self.entries {
            content.push_str(key);
            content.push('=');
            content.push_str(&shell_single_quote(secret.expose_secret()));
            content.push('\n');
        }
        let write_res = fs.write(path, content.as_bytes());
        content.zeroize();
        write_res?;
        fs.set_permissions(path, 0o600)?;
        Ok(())
    }

    /// Insert or replace a secret key. Rejects invalid key names.
    pub fn set(&mut self, key: impl Into<String>, value: SecretString) -> CoreResult<()> {
        let key = key.into();
        if !is_valid_secret_key(&key) {
            return Err(CoreError::InvalidConfig(format!(
                "invalid secret key `{key}`; keys must match [A-Za-z_][A-Za-z0-9_]*"
            )));
        }
        self.entries.insert(key, value);
        Ok(())
    }

    /// Remove a secret key, returning true if it existed.
    pub fn unset(&mut self, key: &str) -> bool {
        self.entries.remove(key).is_some()
    }

    /// Merge all entries from `other` into `self`, overwriting duplicate keys.
    pub fn merge(&mut self, other: Self) {
        for (k, v) in other.entries {
            self.entries.insert(k, v);
        }
    }

    /// Return true if `key` is set to a non-empty value.
    pub fn contains(&self, key: &str) -> bool {
        self.entries
            .get(key)
            .is_some_and(|s| !s.expose_secret().is_empty())
    }

    /// Retrieve a clone of a secret value (wrapped in [`SecretString`]).
    pub fn get(&self, key: &str) -> Option<SecretString> {
        self.entries.get(key).cloned()
    }

    /// Return sorted secret key names (never values).
    pub fn keys(&self) -> Vec<String> {
        self.entries.keys().cloned().collect()
    }

    /// Render safely quoted shell `export KEY='...'` lines for `eval "$(lapctl secrets env)"`.
    pub fn render_shell_exports(&self, _shell: ShellKind) -> String {
        let mut out = String::new();
        for (key, secret) in &self.entries {
            out.push_str("export ");
            out.push_str(key);
            out.push('=');
            out.push_str(&shell_single_quote(secret.expose_secret()));
            out.push('\n');
        }
        out
    }
}

/// Parse secrets text supporting `KEY=value`, `export KEY=value`, `KEY: value`, quotes, and `#` comments.
///
/// Any malformed line returns an error naming the 1-based line number and never the secret value.
pub fn parse_secrets_str(input: &str) -> CoreResult<SecretStore> {
    let mut store = SecretStore::new();

    for (idx, raw_line) in input.lines().enumerate() {
        let line_no = idx + 1;
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }

        let body = line.strip_prefix("export ").map_or(line, str::trim_start);

        let (raw_key, raw_val) = split_key_value(body).ok_or_else(|| {
            CoreError::InvalidConfig(format!(
                "invalid secret entry at line {line_no}: expected KEY=value, export KEY=value, or KEY: value"
            ))
        })?;

        let key = raw_key.trim();
        if !is_valid_secret_key(key) {
            return Err(CoreError::InvalidConfig(format!(
                "invalid secret key `{key}` at line {line_no}: keys must match [A-Za-z_][A-Za-z0-9_]*"
            )));
        }

        let val = unquote_value(raw_val.trim(), line_no)?;
        store
            .entries
            .insert(key.to_string(), SecretString::from(val));
    }

    Ok(store)
}

fn split_key_value(body: &str) -> Option<(&str, &str)> {
    let eq_pos = body.find('=');
    let colon_pos = body.find(':');
    match (eq_pos, colon_pos) {
        (Some(e), Some(c)) => {
            if e < c {
                Some((&body[..e], &body[e + 1..]))
            } else {
                Some((&body[..c], &body[c + 1..]))
            }
        }
        (Some(e), None) => Some((&body[..e], &body[e + 1..])),
        (None, Some(c)) => Some((&body[..c], &body[c + 1..])),
        (None, None) => None,
    }
}

fn unquote_value(raw: &str, line_no: usize) -> CoreResult<String> {
    if let Some(rest) = raw.strip_prefix('\'') {
        if let Some(inner) = rest.strip_suffix('\'') {
            return Ok(inner.replace("'\\''", "'"));
        }
        return Err(CoreError::InvalidConfig(format!(
            "unterminated single-quoted secret value at line {line_no}"
        )));
    }

    if let Some(rest) = raw.strip_prefix('"') {
        if let Some(inner) = rest.strip_suffix('"') {
            let mut out = String::with_capacity(inner.len());
            let mut chars = inner.chars();
            while let Some(ch) = chars.next() {
                if ch == '\\' {
                    match chars.next() {
                        Some('n') => out.push('\n'),
                        Some('t') => out.push('\t'),
                        Some('"') => out.push('"'),
                        Some('\\') => out.push('\\'),
                        Some(other) => {
                            out.push('\\');
                            out.push(other);
                        }
                        None => {
                            return Err(CoreError::InvalidConfig(format!(
                                "dangling escape in secret value at line {line_no}"
                            )));
                        }
                    }
                } else {
                    out.push(ch);
                }
            }
            return Ok(out);
        }
        return Err(CoreError::InvalidConfig(format!(
            "unterminated double-quoted secret value at line {line_no}"
        )));
    }

    // Strip trailing inline comments for unquoted values (preceded by whitespace).
    let cleaned = match raw.find(" #") {
        Some(idx) => raw[..idx].trim_end(),
        None => raw,
    };
    Ok(cleaned.to_string())
}

#[cfg(test)]
mod tests {
    use lapctl_core::LocalFs;

    use super::*;

    #[test]
    fn parses_all_three_formats_and_quotes_shell_safely() {
        let input = r#"
# Comment line
GITHUB_TOKEN=LAPCTL_CANARY_9f2c
export ANTHROPIC_API_KEY="val with $() and `backticks`"
NPM_TOKEN: 'single'\''quote'
"#;
        let store = parse_secrets_str(input).unwrap();
        assert_eq!(
            store.keys(),
            vec!["ANTHROPIC_API_KEY", "GITHUB_TOKEN", "NPM_TOKEN"]
        );
        assert_eq!(
            store.get("GITHUB_TOKEN").unwrap().expose_secret(),
            "LAPCTL_CANARY_9f2c"
        );
        assert_eq!(
            store.get("NPM_TOKEN").unwrap().expose_secret(),
            "single'quote"
        );

        let exports = store.render_shell_exports(ShellKind::Zsh);
        assert!(exports.contains("export ANTHROPIC_API_KEY='val with $() and `backticks`'"));
        assert!(exports.contains("export NPM_TOKEN='single'\\''quote'"));
    }

    #[test]
    fn malformed_line_error_names_line_number_and_never_value() {
        let canary = "LAPCTL_CANARY_9f2c";
        let bad = format!("GOOD=1\n123BAD={canary}\n");
        let err = parse_secrets_str(&bad).unwrap_err().to_string();
        assert!(err.contains("line 2"));
        assert!(!err.contains(canary));
    }

    #[test]
    fn save_enforces_mode_0600() {
        let tmp = tempfile::tempdir().unwrap();
        let fs = LocalFs::new(tmp.path());
        let path = tmp.path().join(".config/lapctl/secrets.env");

        let mut store = SecretStore::new();
        store
            .set("GITHUB_TOKEN", SecretString::from("LAPCTL_CANARY_9f2c"))
            .unwrap();
        store.save(&fs, &path).unwrap();

        assert_eq!(fs.permissions(&path).unwrap(), 0o600);
        let reloaded = SecretStore::load(&fs, &path).unwrap();
        assert!(reloaded.contains("GITHUB_TOKEN"));
    }
}
