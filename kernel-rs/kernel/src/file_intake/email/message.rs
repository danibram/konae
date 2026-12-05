use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::{
    Attachment, HELPER, Stage,
    event::{EmailMetadata, Envelope, PackedHeader},
    helper_output, python,
};
use crate::{
    AppState, Deployment,
    file_intake::accept::{AcceptOutcome, IntakeSource, accept, declared_source},
};

const MIME_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_ATTACHMENTS: usize = 8;

pub(super) async fn deployment_for_source(
    state: &AppState,
    app_id: &str,
    source: &str,
) -> Result<(Deployment, bool)> {
    let deployment = state
        .deployments
        .read()
        .await
        .values()
        .find(|app| app.id == app_id)
        .cloned()
        .context("The email intake binding has no published app.")?;
    let (definition, _) = declared_source(&deployment, source)?;
    state.app_recovery.ensure_available(app_id)?;
    ensure!(
        crate::maintenance::pause(&state.data_root, app_id).is_none(),
        "Email intake is paused while the app is in maintenance."
    );
    Ok((deployment, definition.email.is_some()))
}

#[derive(Deserialize)]
struct ParsedEmail {
    attachments: Option<Vec<Attachment>>,
    email: Option<EmailMetadata>,
}

pub(super) struct StagedMessage {
    stage: Stage,
    digest: String,
    attachments: Vec<Attachment>,
    email: Option<EmailMetadata>,
}

impl StagedMessage {
    pub(super) async fn parse(
        state: &AppState,
        raw: &[u8],
        max_bytes: usize,
        email: bool,
    ) -> Result<Option<Self>> {
        let stage = Stage::create(&state.data_root.join("transfers"))?;
        let mut command = python();
        command
            .arg(HELPER)
            .arg(if email { "--email-event" } else { "--message" })
            .arg(state.files.limits.max_file_bytes.to_string())
            .arg(max_bytes.to_string())
            .arg(MAX_ATTACHMENTS.to_string())
            .current_dir(&stage.0);
        let parsed: ParsedEmail =
            serde_json::from_slice(&helper_output(command, raw, MIME_TIMEOUT).await?)
                .context("The email intake helper returned an invalid message.")?;
        let Some(attachments) = parsed.attachments else {
            return Ok(None);
        };
        ensure!(
            attachments.len() <= MAX_ATTACHMENTS,
            "The email intake helper returned too many attachments."
        );
        for attachment in &attachments {
            attachment.name()?;
        }
        Ok(Some(Self {
            stage,
            digest: hex::encode(Sha256::digest(raw)),
            attachments,
            email: parsed.email,
        }))
    }

    pub(super) fn prepare_email(
        &self,
        envelope: &Envelope<'_>,
        limits: &crate::file_store::FileLimits,
    ) -> Result<PreparedEmail<'_>> {
        let metadata = self
            .email
            .clone()
            .context("Email event metadata is missing.")?;
        let header = PackedHeader::prepare(envelope, metadata, &self.attachments, limits)?;
        let digest = hex::encode(Sha256::digest(serde_json::to_vec(&[
            &self.digest,
            envelope.from,
            envelope.to,
        ])?));
        Ok(PreparedEmail {
            message: self,
            header,
            digest,
        })
    }

    pub(super) async fn accept_attachments(
        &self,
        state: &AppState,
        deployment: &Deployment,
        source: IntakeSource<'_>,
    ) -> Result<Vec<AcceptOutcome>> {
        let mut results = Vec::with_capacity(self.attachments.len());
        for (offset, attachment) in self.attachments.iter().enumerate() {
            let part = offset + 1;
            let file = self.stage.0.join(format!("1.{part}"));
            let path = format!("email/webhook/{}/{part}-{}", self.digest, attachment.name);
            let key = format!("email-webhook-v1:{}:{part}", self.digest);
            results.push(
                accept(state, deployment, source, &file, &path, Some(&key), || {
                    Ok(())
                })
                .await?,
            );
        }
        Ok(results)
    }
}

pub(super) struct PreparedEmail<'a> {
    message: &'a StagedMessage,
    header: PackedHeader,
    digest: String,
}

impl PreparedEmail<'_> {
    pub(super) async fn accept(
        self,
        state: &AppState,
        deployment: &Deployment,
        source: &str,
        operation: Option<&crate::server::Operation>,
    ) -> Result<AcceptOutcome> {
        let path = self
            .header
            .write(&self.message.stage, &self.message.attachments)
            .await?;
        accept(
            state,
            deployment,
            IntakeSource::Email(source, operation),
            &path,
            &format!("email/messages/{}", self.digest),
            Some(&format!("email-event-v1:{}", self.digest)),
            || Ok(()),
        )
        .await
    }
}
