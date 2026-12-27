use std::collections::HashMap;

use anyhow::Result;
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{ReleasedSettings, SignInMethod, SignupPolicy, functions, package, sources};

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployInput {
    pub project: ProjectInput,
    pub visibility: String,
    pub artifact: BuildArtifact,
    #[serde(skip)]
    pub assets: Option<crate::app_folders::assets::Upload>,
    #[serde(default)]
    pub server_artifact: Option<functions::ServerArtifact>,
    #[serde(default)]
    pub initial_released: Option<ReleasedSettings>,
    #[serde(default)]
    pub initial_signup_policy: Option<SignupPolicy>,
    #[serde(default)]
    pub initial_sign_in_methods: Option<Vec<SignInMethod>>,
    #[serde(default)]
    pub initial_modules: Option<std::collections::BTreeMap<String, Value>>,

    #[serde(default)]
    pub initial_package: Option<package::InitialPackage>,

    #[serde(default)]
    pub contact_email: Option<String>,


    #[serde(default)]
    pub schema_confirmation: Option<String>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectInput {
    pub id: String,
    pub name: String,
    pub slug: String,



    #[serde(default)]
    pub files: HashMap<String, String>,
    #[serde(default)]
    pub encodings: HashMap<String, String>,
    #[serde(default)]
    pub directories: Vec<String>,
    pub manifest: Value,
}

impl ProjectInput {
    pub fn sources(&self) -> Result<sources::Files, String> {
        sources::decode(&self.files, &self.encodings)
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub struct BuildArtifact {
    pub version: u8,
    pub entrypoint: String,
    pub files: HashMap<String, String>,

    #[serde(default)]
    pub encodings: HashMap<String, String>,
}

impl BuildArtifact {
    pub(crate) fn new(files: HashMap<String, String>, encodings: HashMap<String, String>) -> Self {
        Self { version: 1, entrypoint: "index.html".into(), files, encodings }
    }

    pub(crate) fn from_dist(dist: HashMap<String, Vec<u8>>) -> Self {
        let encodings = dist.keys().map(|path| (path.clone(), "base64".to_owned())).collect();
        let files = dist.into_iter().map(|(path, bytes)| (path, STANDARD.encode(bytes))).collect();
        Self::new(files, encodings)
    }
}
