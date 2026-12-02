use std::path::{Path, PathBuf};

pub fn apps(root: &Path) -> PathBuf {
    root.join("apps")
}

pub fn folder(root: &Path, id: &str) -> PathBuf {
    apps(root).join(id)
}

pub fn settings(root: &Path, id: &str) -> PathBuf {
    folder(root, id).join(SETTINGS_FILE)
}

pub const SETTINGS_FILE: &str = "konae.json";

pub fn sources(root: &Path, id: &str) -> PathBuf {
    folder(root, id).join("app")
}

pub fn dist(root: &Path, id: &str) -> PathBuf {
    folder(root, id).join("dist")
}

pub fn data(root: &Path, id: &str) -> PathBuf {
    folder(root, id).join("data")
}

pub fn database(root: &Path, id: &str) -> PathBuf {
    data(root, id).join("database.sqlite")
}

pub fn identity(root: &Path, id: &str) -> PathBuf {
    data(root, id).join("identity.sqlite")
}

pub fn usage(root: &Path, id: &str) -> PathBuf {
    data(root, id).join(crate::usage::USAGE_DATABASE)
}

pub fn files(root: &Path, id: &str) -> PathBuf {
    data(root, id).join("files")
}

pub fn secrets(root: &Path, id: &str) -> PathBuf {
    data(root, id).join(SECRETS_DATABASE)
}

pub const SECRETS_DATABASE: &str = "secrets.sqlite";

pub fn private(root: &Path, id: &str) -> PathBuf {
    folder(root, id).join(".konae")
}

pub fn record(root: &Path, id: &str) -> PathBuf {
    private(root, id).join("deployment.json")
}

pub fn backups(root: &Path, id: &str) -> PathBuf {
    private(root, id).join("backups")
}

pub fn function_traces(root: &Path, id: &str) -> PathBuf {
    private(root, id).join("function-traces.jsonl")
}

pub fn server(root: &Path, id: &str) -> PathBuf {
    folder(root, id).join("server")
}
