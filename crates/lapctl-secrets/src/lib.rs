//! Local secrets file parsing, shell loader hook, secret check resources, deny-list, and repo scanner.

pub mod hook;
pub mod parser;
pub mod scanner;

pub use hook::{
    SecretFileResource, SecretKeyResource, ShellHookResource, render_shell_block,
    upsert_shell_block,
};
pub use parser::{SecretStore, is_valid_secret_key, parse_secrets_str, shell_single_quote};
pub use scanner::{
    ScanFinding, build_deny_list, install_pre_commit_hook, scan_repo, scan_staged_files,
    update_gitignore_for_secrets,
};
