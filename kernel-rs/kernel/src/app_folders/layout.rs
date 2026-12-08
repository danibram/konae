use std::path::{Path, PathBuf};

pub const SETTINGS_FILE: &str = "konae.json";
const APP_DATABASE: &str = "database.sqlite";
const IDENTITY_DATABASE: &str = "identity.sqlite";
pub const SECRETS_DATABASE: &str = "secrets.sqlite";
pub(crate) const DEPLOYMENT_DATABASES: [&str; 4] = [APP_DATABASE, IDENTITY_DATABASE, crate::usage::USAGE_DATABASE, SECRETS_DATABASE];

pub fn apps(root: &Path) -> PathBuf {
    root.join("apps")
}

pub fn folder(root: &Path, id: &str) -> PathBuf {
    apps(root).join(id)
}

macro_rules! paths_under {
    ($directory:ident { $($name:ident: $entry:expr),+ $(,)? }) => {
        $(
            pub fn $name(root: &Path, id: &str) -> PathBuf {
                $directory(root, id).join($entry)
            }
        )+
    };
}

paths_under!(folder {
    settings: SETTINGS_FILE,
    sources: "app",
    dist: "dist",
    data: "data",
    private: ".konae",
    server: "server",
});

paths_under!(data {
    database: APP_DATABASE,
    identity: IDENTITY_DATABASE,
    usage: crate::usage::USAGE_DATABASE,
    files: "files",
    secrets: SECRETS_DATABASE,
});

paths_under!(private {
    record: "deployment.json",
    backups: "backups",
    function_traces: "function-traces.jsonl",
});
