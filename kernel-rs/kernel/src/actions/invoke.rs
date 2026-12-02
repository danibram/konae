use std::future::Future;

use serde_json::{Value, json};

use crate::{
    AppState, Deployment, Ran, action_lock, calls, copies, enter, guard, http, is_private, modules,
    notify, now_ms, resolve_bindings, run_action_in_slot, usage,
};

use super::{ActionFailure, group_commit::BatchAdmission};

type ActionResult = Result<Value, ActionFailure>;

pub(crate) struct ActionReply {
    pub result: ActionResult,
    pub database_read: bool,
}

pub(super) struct Invocation<'a> {
    pub state: &'a AppState,
    pub deployment: &'a Deployment,
    pub app_mcp: bool,
    pub deferred: bool,
    pub batch: Option<BatchAdmission>,
    pub traceparent: Option<&'a str>,
}

impl Invocation<'_> {
    pub async fn run(
        self,
        name: String,
        input: Value,
        session: impl Future<Output = Result<Option<crate::auth::AuthUser>, ActionFailure>>,
    ) -> ActionReply {
        let mut database_read = false;
        let result = invoke(self, name, input, session, &mut database_read).await;
        ActionReply {
            result,
            database_read,
        }
    }
}

fn pinned_mcp_query(action: &crate::actions::ActionDefinition) -> bool {
    action.kind == "query"
        && action.access == "authenticated"
        && action.extra.get("mcp").is_some_and(|value| {
            value["description"]
                .as_str()
                .is_some_and(|description| !description.trim().is_empty())
        })
}

async fn invoke(
    invocation: Invocation<'_>,
    name: String,
    input: Value,
    session: impl Future<Output = Result<Option<crate::auth::AuthUser>, ActionFailure>>,
    database_read: &mut bool,
) -> ActionResult {
    let state = invocation.state;
    let deployment = invocation.deployment;
    if let Err(refused) = modules::require_on(&deployment.modules, "actions") {
        return Err(ActionFailure::Refused(refused));
    }
    let program = match super::program_cache::get(&state.data_root, &deployment) {
        Ok(value) => value,
        Err(_) => {
            return Err(ActionFailure::Internal(
                "Stored action program is invalid.".to_owned(),
            ));
        }
    };
    let action = match program.program.actions.get(&name) {
        Some(value) => value,
        None => {
            return Err(ActionFailure::Missing(
                "Server action not declared.".to_owned(),
            ));
        }
    };
    let deferred = invocation.deferred;
    let verify_read_response = deferred && action.kind == "query";
    if deferred
        && !verify_read_response
        && let Err(failure) = state.app_recovery.verify_available(&deployment.id).await
    {
        return Err(ActionFailure::Unavailable(failure.to_string()));
    }
    if invocation.app_mcp && !pinned_mcp_query(action) {
        return Err(ActionFailure::Forbidden(
            "Action is not a published authenticated MCP query.".to_owned(),
        ));
    }
    if action.access == "scheduled" {
        return Err(ActionFailure::Forbidden(format!(
            "Action {name} runs only inside a scheduled Function."
        )));
    }
    // An action whose route does not answer anyone answers only there.
    if let Some(route) = http::route_only(&name, action, is_private(&deployment)) {
        return Err(ActionFailure::Forbidden(format!(
            "Action {name} answers only on its HTTP route, {route}."
        )));
    }
    // A call's then mutation records what the call's answer said, so no one
    // else may write it.
    if let Some(call) = calls::then_of(&program.program, &name) {
        return Err(ActionFailure::Forbidden(format!(
            "Action {name} runs only after the call {call} answers."
        )));
    }
    // A scheduled mutation with no route belongs to the Kernel's timer

    if action.schedule.is_some() && action.http.is_none() {
        return Err(ActionFailure::Forbidden(format!(
            "Action {name} runs only on its schedule."
        )));
    }
    let actor = session.await?;
    if action.access == "granted" {
        return Err(ActionFailure::Forbidden("action-grant-required".to_owned()));
    }

    let execution = crate::execution::Context::new(
        deployment.id.clone(),
        deployment.artifact_version.clone(),
        actor
            .as_ref()
            .map(|user| crate::execution::Actor::Human(user.user_id.clone()))
            .unwrap_or(crate::execution::Actor::Anonymous),
        [name.clone()],
    );
    let authorized = match execution.authorize_action(&name, &action.access) {
        Ok(authorized) => authorized,
        Err(crate::execution::AuthorizationError::AuthenticationRequired) => {
            return Err(ActionFailure::Unauthorized(
                "authentication-required".to_owned(),
            ));
        }
        Err(_) => {
            return Err(ActionFailure::Forbidden(
                "action-actor-not-allowed".to_owned(),
            ));
        }
    };

    if (action.access != "anonymous" || is_private(&deployment)) && actor.is_none() {
        return Err(ActionFailure::Unauthorized(
            "authentication-required".to_owned(),
        ));
    }
    let params = match resolve_bindings(action, &input, authorized.binding_id()) {
        Ok(value) => value,
        Err(message) => return Err(ActionFailure::Invalid(message)),
    };

    if action.kind == "call" {
        let _guard = action_lock(state, &deployment.id, "call").await;
        let response = calls::enqueue_with_traceparent(
            state,
            deployment,
            &name,
            &input,
            invocation.traceparent,
        )
        .await;
        if response.is_ok() && !enter::entered(actor.as_ref()) {
            if let Some(user) = actor.as_ref() {
                usage::count_account(
                    &state.data_root,
                    &deployment.id,
                    &user.user_id,
                    usage::AccountKind::Action,
                );
            }
        }
        return response;
    }
    let db_path = crate::layout::database(&state.data_root, &deployment.id);

    let result = copies::operation::confirm_action(state, &deployment.id, &name, action, async {
        let result = if action.kind == "signal" {
            Ok(Ran {
                answer: json!({"recorded": true}),
                rows: Vec::new(),
                notify_intent: None,
                sqlite: std::time::Duration::ZERO,
            })
        } else if let Some(request) = invocation
            .batch
            .filter(|_| super::group_commit::supports_batch(state, deployment, action))
        {
            match super::group_commit::submit(state, deployment, action, params, request).await {
                Ok(result) => result,
                Err(failure) => return Err(failure),
            }
        } else {
            let _guard = action_lock(state, &deployment.id, &action.kind).await;
            match state.guards.statement_permit(&deployment.id).await {
                Ok(permit) if verify_read_response => {
                    super::execution::run_query_for_response(db_path, action, params, permit).await
                }
                Ok(permit) if action.notify.is_some() || action.issue.is_some() => {
                    crate::run_action_in_slot_with_notify(
                        db_path,
                        action,
                        params,
                        permit,
                        notify::MutationContext {
                            app: deployment.id.clone(),
                            release: deployment.artifact_version.clone(),
                            action: name.clone(),
                            input: input.clone(),
                            account: authorized.account_id().map(str::to_owned),
                            actor_id: authorized.binding_id().map(str::to_owned),
                            at: now_ms(),
                            documents_rule: action.issue.as_ref().and_then(|issue| {
                                serde_json::to_string(program.raw["actions"].get(&issue.download)?)
                                    .ok()
                            }),
                        },
                    )
                    .await
                }
                Ok(permit) => run_action_in_slot(db_path, action, params, permit).await,
                Err(wait) => return Err(ActionFailure::Busy(wait)),
            }
        };
        let actor_id = authorized.binding_id();

        let counted = !enter::entered(actor.as_ref());
        match result {
            Ok(ran) => match guard::outcome(&name, action, &ran.answer) {
                guard::Outcome::Refused(message) => {
                    if counted {
                        usage::execution(
                            &state.data_root,
                            &deployment.id,
                            &name,
                            "runtime",
                            "refused",
                        );
                        usage::count(
                            &state.data_root,
                            &deployment.id,
                            usage::Operation::Refused(name.clone()),
                        );
                    }
                    Err(ActionFailure::Forbidden(message))
                }
                changed => {
                    if counted {
                        usage::execution(&state.data_root, &deployment.id, &name, "runtime", "ok");
                        usage::count(
                            &state.data_root,
                            &deployment.id,
                            usage::Operation::Action(name.clone()),
                        );
                        if let Some(account) = actor_id {
                            usage::count_account(
                                &state.data_root,
                                &deployment.id,
                                account,
                                usage::AccountKind::Action,
                            );
                        }
                    }
                    if matches!(changed, guard::Outcome::Changed) {
                        if counted {
                            usage::signal(
                                &state.data_root,
                                &deployment.id,
                                &name,
                                action,
                                &input,
                                actor_id,
                            );
                        }
                        if let Some(id) = ran.notify_intent.as_deref() {
                            notify::record_intent(state, deployment, id).await;
                        }
                        if action.issue.is_some()
                            && ran.answer["changes"].as_u64().unwrap_or_default() > 0
                        {
                            crate::documents::record_issue(state, deployment).await;
                        }
                    }
                    Ok(ran.answer)
                }
            },
            Err(error_value) => {
                if counted {
                    usage::execution(&state.data_root, &deployment.id, &name, "runtime", "failed");
                }
                Err(ActionFailure::Invalid(error_value.to_string()))
            }
        }
    })
    .await;
    *database_read = verify_read_response;
    result.unwrap_or_else(|failure| Err(ActionFailure::Internal(failure.to_string())))
}

#[cfg(test)]
mod pinned_tests {
    use super::pinned_mcp_query;

    #[test]
    fn pinned_execution_refuses_a_replaced_non_mcp_action() {
        let published: crate::actions::ActionDefinition = serde_json::from_value(serde_json::json!({
            "kind":"query","access":"authenticated","statement":"SELECT 1 LIMIT 1","bindings":[],
            "mcp":{"description":"Read published rows."}
        })).unwrap();
        let replacement: crate::actions::ActionDefinition = serde_json::from_value(serde_json::json!({
            "kind":"mutation","access":"authenticated","statement":"DELETE FROM notes","bindings":[]
        })).unwrap();
        assert!(pinned_mcp_query(&published));
        assert!(!pinned_mcp_query(&replacement));
    }
}
