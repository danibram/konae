
use std::path::Path;

#[derive(Clone, Debug)]
pub struct RootDatabase {
    pub file: &'static str,
    /// The tables a restore empties, so no session, credential or open link
    /// revoked after the copy comes back.
    pub sign_out: &'static [&'static str],
}

/// An account database at the data root, outside every app folder.
#[derive(Clone, Debug)]
pub struct AccountDatabase {
    /// The scope its challenges carry in the email queue.
    pub scope: &'static str,
    /// The kind its suspensions take in the revocation record.
    pub kind: &'static str,
    pub file: &'static str,
    pub revocation: RevocationStore,
}

#[derive(Clone, Copy, Debug)]
pub struct RevocationStore {
    pub applied: fn(&rusqlite::Connection, &str) -> anyhow::Result<bool>,
    pub apply: fn(&rusqlite::Connection, &str) -> anyhow::Result<usize>,
}

impl RevocationStore {
    pub const PASSWORD: Self = Self {
        applied: crate::auth::is_suspended,
        apply: crate::auth::restore_suspension,
    };

    pub(super) const API_KEY: Self = Self {
        applied: crate::http::is_revoked,
        apply: crate::http::restore_revocation,
    };
}

#[derive(Clone, Debug)]
pub struct Installation {
    pub databases: Vec<RootDatabase>,
    pub accounts: Vec<AccountDatabase>,
    pub check_catalog: fn(&Path) -> anyhow::Result<()>,
    pub check_cut: fn(&Path) -> anyhow::Result<()>,
    pub confirm_release: fn(&rusqlite::Transaction<'_>, &str, &crate::deployments::ProjectRelease, &serde_json::Value) -> anyhow::Result<()>,
    pub confirm_import: fn(&rusqlite::Transaction<'_>, &str, &str, u64, &serde_json::Value) -> anyhow::Result<()>,
    pub retire_work: fn(&rusqlite::Transaction<'_>) -> anyhow::Result<()>,
    /// Who answers for an app's daily email allowance, by project ID. `None`
    /// counts the app under the installation.
    pub mail_group: fn(&Path, &str) -> Option<String>,
}

impl Installation {
    /// The Kernel's own stores: the email queue, the call outbox and the
    /// unfinished transfers.
    pub fn kernel() -> Self {
        Self {
            databases: vec![
                RootDatabase { file: super::database::FILE, sign_out: &["transfers", "app_oauth_codes", "app_oauth_tokens"] },
                RootDatabase { file: crate::calls::CALLS_DATABASE, sign_out: &[] },
            ],
            accounts: Vec::new(),
            check_catalog: |_| Ok(()),
            check_cut: |_| Ok(()),
            confirm_release: |_, _, _, _| anyhow::bail!("This installation cannot complete a project release."),
            confirm_import: |_, _, _, _, _| anyhow::bail!("This installation cannot complete a project import."),
            retire_work: |_| Ok(()),
            mail_group: |_, _| None,
        }
    }

    #[cfg(any(test, feature = "testing"))]
    pub fn for_test() -> Self {
        let mut installation = Self::kernel();
        installation.databases.push(RootDatabase { file: "accounts.sqlite", sign_out: &["app_sessions", "account_challenges"] });
        installation.accounts.push(AccountDatabase {
            scope: "installation", kind: "installation-account", file: "accounts.sqlite",
            revocation: RevocationStore::PASSWORD,
        });
        installation.mail_group = |_, _| Some("group-1".into());
        installation
    }

    pub fn holds(&self, file: &str) -> bool {
        self.databases.iter().any(|database| database.file == file)
    }

    /// The account database whose record entries name `kind`.
    pub fn account_for_kind(&self, kind: &str) -> Option<&AccountDatabase> {
        self.accounts.iter().find(|account| account.kind == kind)
    }
}
