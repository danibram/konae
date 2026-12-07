use std::path::{Path, PathBuf};

pub const SETTINGS_FILE: &str = "konae.json";
pub const SECRETS_DATABASE: &str = "secrets.sqlite";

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
    database: "database.sqlite",
    identity: "identity.sqlite",
    usage: crate::usage::USAGE_DATABASE,
    files: "files",
    secrets: SECRETS_DATABASE,
});

paths_under!(private {
    record: "deployment.json",
    backups: "backups",
    function_traces: "function-traces.jsonl",
});
