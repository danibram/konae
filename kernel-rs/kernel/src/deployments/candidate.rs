use std::{collections::HashMap, path::Path};

use anyhow::Result;
use serde_json::Value;
use uuid::Uuid;

use super::{
    failure::{FailureKind, ReleaseFailure, failed, refused},
    records::persist_release_at,
    validation::ValidatedRelease,
};
use crate::{
    ActionProgram, DeployInput, Deployment, ProjectInput, Settings, SignupPolicy,
    default_sign_in_methods, folder, is_private, now_ms, refusal, runtime,
    sign_in_methods_from_input, sources,
};

pub(super) struct Candidate {
    pub input: DeployInput,
    pub deployment: Deployment,
    pub release_sources: sources::Files,
    pub artifact_files: HashMap<String, Vec<u8>>,
    pub program: ActionProgram,
    pub search: crate::app_data::search::Search,
    draft: Option<(ProjectInput, String)>,
}

pub(super) fn prepare_candidate(
    input: DeployInput,
    validated: ValidatedRelease,
    existing: Option<&Deployment>,
    hostname: String,
    url: String,
    require_published_sources: bool,
) -> std::result::Result<Candidate, ReleaseFailure> {
    let release_sources = match input.project.sources() {
        Ok(files) => files,
        Err(message) => return failed(FailureKind::Invalid, &message),
    };
    let digest_sources = || {
        sources::digest(
            release_sources
                .iter()
                .map(|(path, bytes)| (path.as_str(), bytes.as_slice())),
        )
    };
    if require_published_sources
        && input.initial_released.as_ref().is_some_and(|released| {
            released.source_digest.as_deref() != Some(digest_sources().as_str())
        })
    {
        return failed(
            FailureKind::Conflict,
            "The imported folder has a draft that differs from its published sources. Supply the published sources before importing this release into S3 storage.",
        );
    }
    let draft = input
        .initial_released
        .as_ref()
        .map(|_| (input.project.clone(), input.visibility.clone()));
    let imported_snapshot = input.initial_released.as_ref();
    let input = match input.restored() {
        Ok(input) => input,
        Err(e) => return failed(FailureKind::Invalid, &e.to_string()),
    };
    let actions = input
        .project
        .files
        .get("actions.json")
        .cloned()
        .unwrap_or_else(|| r#"{"version":1,"actions":{}}"#.to_owned());
    let program = validated.program;
    for (name, action) in &program.actions {
        let Some(file) = action
            .page
            .as_ref()
            .and_then(|page| page.get("file"))
            .and_then(Value::as_str)
        else {
            continue;
        };
        if !input.artifact.files.contains_key(file) {
            return refused(&refusal::refuse(
                "page.file-missing",
                format!(
                    "Action {name} names {file} as its page file, but the Build Artifact does not contain it."
                ),
            ));
        }
    }
    if !runtime::valid_app_id(&input.project.id) {
        return failed(FailureKind::Invalid, "Invalid project ID.");
    }
    let artifact_files = validated.artifact_files;
    if existing.is_some()
        && (input.initial_signup_policy.is_some()
            || input.initial_sign_in_methods.is_some()
            || input.initial_modules.is_some()
            || input.initial_package.is_some())
    {
        return failed(
            FailureKind::Conflict,
            "Portable state can only be imported on the first deployment.",
        );
    }
    let package_policy = input
        .initial_package
        .as_ref()
        .and_then(|package| package.manifest.signup_policy.as_ref());
    let initial_signup_policy = match input.initial_signup_policy.as_ref().or(package_policy) {
        Some(policy) => match SignupPolicy::from_input(policy.mode, &policy.allowlist) {
            Ok(policy) => Some(policy),
            Err(message) => return failed(FailureKind::Invalid, &message),
        },
        None => None,
    };

    let package_methods = input
        .initial_package
        .as_ref()
        .and_then(|package| package.manifest.sign_in_methods.as_ref());
    let initial_sign_in_methods = match input.initial_sign_in_methods.as_ref().or(package_methods) {
        Some(methods) => match sign_in_methods_from_input(methods) {
            Ok(methods) => Some(methods),
            Err(message) => return failed(FailureKind::Invalid, &message),
        },
        None => None,
    };

    let id = input.project.id.clone();
    let released_schema = input
        .project
        .files
        .get("schema.sql")
        .cloned()
        .unwrap_or_default();
    let mut manifest = input.project.manifest.clone();
    manifest["visibility"] = Value::String(input.visibility.clone());
    let intake = input
        .project
        .files
        .get(crate::file_intake::DECLARATION_FILE)
        .map(String::as_str);
    if let Err(error_value) = crate::file_intake::pin_declaration(&mut manifest, intake) {
        return failed(FailureKind::Invalid, &error_value.to_string());
    }
    if let Err(error) = crate::app_data::search::pin(&mut manifest, input.project.files.get(crate::app_data::search::FILE).map(String::as_str)) {
        return failed(FailureKind::Invalid, &error.to_string());
    }
    let ftps = input
        .project
        .files
        .get(crate::ftps_declaration::DECLARATION_FILE)
        .map(String::as_str);
    if let Err(error_value) = crate::ftps_declaration::pin_declaration(&mut manifest, ftps) {
        return failed(FailureKind::Invalid, &error_value.to_string());
    }
    let files = input.project.files.get(crate::files::DECLARATION_FILE).map(String::as_str);
    if let Err(error_value) = crate::files::pin_destinations(&mut manifest, files, &program) {
        return refused(&error_value);
    }
    let artifact_version = format!("v{}", Uuid::new_v4().simple());
    let deployment = Deployment {
        id: id.clone(),
        project_id: input.project.id.clone(),
        project_name: input.project.name.clone(),
        slug: input.project.slug.clone(),
        url,
        created_at: existing.map(|item| item.created_at).unwrap_or_else(now_ms),
        released_at: now_ms(),
        source_digest: Some(imported_snapshot
            .and_then(|snapshot| snapshot.source_digest.clone())
            .unwrap_or_else(digest_sources)),
        manifest,
        hostname,
        actions,
        artifact_version,
        signup_policy: match existing {
            Some(item) => item
                .signup_policy
                .for_republish(is_private(item), &input.visibility),
            None => {
                initial_signup_policy.unwrap_or_else(|| SignupPolicy::initial(&input.visibility))
            }
        },
        sign_in_methods: match existing {
            Some(item) => item.sign_in_methods.clone(),
            None => initial_sign_in_methods.unwrap_or_else(default_sign_in_methods),
        },
        modules: validated.modules,
        contact_email: input.contact_email.clone(),
        released_schema,
        server: validated.server,
    };
    Ok(Candidate {
        input,
        deployment,
        release_sources,
        artifact_files,
        program,
        search: validated.search,
        draft,
    })
}

impl Candidate {
    pub async fn stage_sources(&self, root: &Path) -> Result<sources::StagedRelease> {
        sources::stage_release(
            root,
            &self.deployment.id,
            &self.release_sources,
            self.input.project.directories.iter().map(String::as_str),
        )
        .await
    }

    pub async fn record(&self, root: &Path) -> Result<()> {
        let deployment = &self.deployment;
        let project = self.draft.as_ref().map(|(draft, _)| draft).unwrap_or(&self.input.project);
        let encodings = project.encodings.keys().map(|path| (path.clone(), sources::SourceEncoding::Base64)).collect();
        persist_release_at(
            root,
            deployment,
            &folder::version_of(&self.artifact_files),
            &project.directories,
            &encodings,
            self.transforms(),
            Some(&deployment.modules),
        )
        .await?;
        if let Some((draft, visibility)) = &self.draft {
            let mut settings = Settings::read(root, &deployment.id)?;
            settings.name.clone_from(&draft.name);
            settings.slug.clone_from(&draft.slug);
            settings.manifest = sources::manifest_without_runtime(&draft.manifest);
            settings.visibility.clone_from(visibility);
            settings.write(root).await?;
        }
        Ok(())
    }

    pub fn target_schema(&self) -> crate::schema_change::TargetSchema<'_> {
        crate::schema_change::TargetSchema {
            definition: &self.deployment.released_schema,
            actions: &self.program,
            transforms: self.transforms(),
            search: &self.search,
        }
    }

    pub fn transforms(&self) -> Option<&str> {
        self.input
            .project
            .files
            .get("schema-transforms.json")
            .map(String::as_str)
    }
}
