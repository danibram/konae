use std::{
    collections::{BTreeMap, HashSet},
    sync::{Arc, Mutex},
};

use axum::{body::Body, extract::Request};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use time::OffsetDateTime;

use crate::schedule::grammar::CronFields;
use crate::{
    AppState, Deployment, Operation,
    refusal::{Refusal, refuse},
    usage,
};

use super::{
    Function,
    http::{CronSkipped, ResponseCode, Trigger, invoke},
};

#[cfg(test)]
#[path = "cron_tests.rs"]
mod tests;

pub const MINUTE_MS: u64 = 60_000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Cron {
    pub cron: Expression,
    pub function: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(try_from = "String", into = "String")]
pub struct Expression(CronFields);

impl Expression {
    pub fn text(&self) -> &str {
        &self.0.text
    }

    pub fn matches(&self, time: OffsetDateTime) -> bool {
        let [minutes, hours, ..] = self.0.masks;
        self.matches_date(time.date())
            && hours & (1 << time.hour()) != 0
            && minutes & (1 << time.minute()) != 0
    }

    fn matches_date(&self, date: time::Date) -> bool {
        let [_, _, days, months, weekdays] = self.0.masks;
        let day = days & (1 << date.day()) != 0;
        let weekday = weekdays & (1 << date.weekday().number_days_from_sunday()) != 0;
        let calendar_day = if self.0.both_days_restricted { day || weekday } else { day && weekday };
        calendar_day && months & (1 << u8::from(date.month())) != 0
    }

    pub(crate) fn next_after(&self, time: OffsetDateTime) -> Option<OffsetDateTime> {
        let time = time.to_offset(time::UtcOffset::UTC);
        let [minutes, hours, ..] = self.0.masks;
        let mut date = time.date();
        // The longest gap between February 29 occurrences crosses a
        // non-leap century. All other valid day rules recur within a year.
        for _ in 0..=(8 * 366) {
            if self.matches_date(date) {
                let mut eligible_hours = hours;
                if date == time.date() {
                    eligible_hours &= u64::MAX << time.hour();
                }
                while eligible_hours != 0 {
                    let hour = eligible_hours.trailing_zeros() as u8;
                    let mut eligible_minutes = minutes;
                    if date == time.date() && hour == time.hour() {
                        eligible_minutes &= u64::MAX << (time.minute() + 1);
                    }
                    if eligible_minutes != 0 {
                        let minute = eligible_minutes.trailing_zeros() as u8;
                        return date.with_hms(hour, minute, 0).ok().map(|value| value.assume_utc());
                    }
                    eligible_hours &= eligible_hours - 1;
                }
            }
            date = date.next_day()?;
        }
        None
    }

}

impl TryFrom<String> for Expression {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        CronFields::parse(&text).map(Self).ok_or("Invalid five-field cron expression.")
    }
}

impl From<Expression> for String {
    fn from(value: Expression) -> Self {
        value.0.text
    }
}

type Declarations = BTreeMap<String, Cron>;

pub fn read(
    source: &str,
    functions: Option<&BTreeMap<String, Function>>,
) -> Result<Declarations, Refusal> {
    let invalid = || {
        refuse("cron.invalid", "crons.json must be a JSON object with version 1 and a crons object.") };
    let source: Value = serde_json::from_str(source).map_err(|_| invalid())?;
    let entries = source["crons"]
        .as_object()
        .filter(|_| {
            source["version"].as_f64() == Some(1.0)
                && source.as_object().is_some_and(|object| object.len() == 2) }).ok_or_else(invalid)?;
    if entries.len() > 32 {
        return Err(refuse("cron.count-over", "crons.json may declare at most 32 jobs."));
    }
    entries.iter().map(|(id, entry)| {
        if !super::identifier(id) {
            return Err(refuse("cron.id-invalid", format!("Cron {id} must have an ID of 1 to 64 ASCII letters, digits, underscores or hyphens, starting with a letter.")));
        }
        let Some((cron, function)) = entry["cron"].as_str().zip(entry["function"].as_str())
            .filter(|_| entry.as_object().is_some_and(|object| object.len() == 2))
        else {
            return Err(refuse("cron.definition-invalid", format!("Cron {id} must declare a cron string and a function name.")));
        };
        let cron = Expression::try_from(cron.to_owned()).map_err(|_| refuse("cron.expression-invalid", format!("Cron {id} must use a five-field UTC cron expression, such as \"0 8 * * 1-5\".")))?;
        let target = functions.and_then(|functions| functions.get(function));
        if target.is_none_or(|target| target.access != "scheduled") {
            return Err(refuse("cron.target-invalid", format!("Cron {id} must name a Function with access scheduled in functions.json. Check {function}.")));
        }
        if target.is_some_and(|target| !target.operations.is_empty()) {
            return Err(refuse("cron.target-invalid", format!("Cron {id} cannot invoke Function {function} because it declares Intake operations.")));
        }
        Ok((id.clone(), Cron { cron, function: function.to_owned() }))
    }).collect()
}

pub(crate) fn run_name(id: &str) -> String {
    format!("cron:{id}")
}

pub(crate) fn slot(at: u64) -> i64 {
    (at / MINUTE_MS) as i64
}

pub(crate) fn released_before_slot(deployment: &Deployment, at: u64) -> bool {
    slot(deployment.released_at) < slot(at)
}

pub(crate) fn declarations(deployment: &Deployment) -> Option<&Declarations> {
    deployment
        .server
        .as_ref()
        .map(|server| server.manifest.crons.as_ref())
        .filter(|crons| !crons.is_empty())
}

pub(crate) fn next_after(deployment: &Deployment, time: OffsetDateTime) -> Option<u64> {
    declarations(deployment)?.values().filter_map(|job| job.cron.next_after(time))
        .filter_map(|next| u64::try_from(next.unix_timestamp()).ok())
        .map(|seconds| seconds * 1_000)
        .min()
}

pub(crate) fn tick(
    state: &AppState,
    deployment: &Deployment,
    running: &Arc<Mutex<HashSet<String>>>,
    at: u64,
    time: OffsetDateTime,
) -> bool {
    let Some(crons) = declarations(deployment) else {
        return false;
    };
    if !released_before_slot(deployment, at) {
        return false;
    }
    let due = crons.iter().filter(|(_, job)| job.cron.matches(time)).map(|(id, _)| id.clone()).collect::<Vec<_>>();
    if due.is_empty() {
        return false;
    }
    if !running.lock().unwrap_or_else(|error| error.into_inner()).insert(deployment.id.clone()) {
        return true;
    }
    let (state, deployment, running) = (state.clone(), deployment.clone(), running.clone());
    tokio::spawn(async move {
        for id in due {
            if let Err(error) = run(&state, &deployment, &id, at, false).await {
                eprintln!("Cron {id} on Deployment {} failed. {error:#}", deployment.id);
            }
        }
        running.lock().unwrap_or_else(|error| error.into_inner()).remove(&deployment.id);
    });
    true
}

pub(crate) async fn run(
    state: &AppState,
    deployment: &Deployment,
    id: &str,
    at: u64,
    manual: bool,
) -> anyhow::Result<Value> {
    let _app_handle = state.open_app(&deployment.id).await?;
    state.app_recovery.allow_store_change(&deployment.id, "run cron function")?;
    let cron = declarations(deployment)
.and_then(|crons| crons.get(id)).ok_or_else(|| anyhow::anyhow!("Cron {id} is not declared."))?;
    let claimed_slot = (!manual).then(|| slot(at));
    let scheduled_at = if manual { at } else { at - at % MINUTE_MS };
    let key = if manual {
        format!("cron:{id}:test:{}", uuid::Uuid::new_v4()) } else { format!("cron:{id}:{}", slot(at)) };
    let mut request = Request::builder()
        .method("POST")
.uri(format!("/?cron={id}&scheduledAt={scheduled_at}")).header("idempotency-key", key).body(Body::empty())?;
    let operation = Operation(Arc::new(state.copies.operations.clone().read_owned().await));
    request.extensions_mut().insert(operation.clone());
    let response = invoke(
        &Arc::new(state.clone()),
        deployment,
        cron.function.clone(),
        request,
        Trigger::Cron { id, at, manual },
).await.map_err(|_| anyhow::anyhow!("Cron {id} could not select a Function."))?;
    if response.extensions().get::<CronSkipped>().is_some() {
        anyhow::ensure!(!manual, "Cron {id} could not run while the Deployment changed or was paused.");
        return Ok(json!({"ran": false}));
    }
    if response
        .extensions()
        .get::<ResponseCode>()
        .is_some_and(|code| code.0 == "cron.claim-failed")
    {
        anyhow::bail!("The Kernel could not record the cron attempt.");
    }
    let status = response.status().as_u16();
    let at = crate::now_ms();
    let folder = crate::layout::data(&state.data_root, &deployment.id);
    let name = run_name(id);
    let error = (status >= 400).then(|| match response.extensions().get::<ResponseCode>() {
        Some(code) => format!("Function failed with {} ({status}).", code.0),
        None => format!("Function returned status {status}."),
    });
    let recorded_error = error.clone();
    tokio::task::spawn_blocking(move || {
        let _operation = operation;
        usage::record_cron(
            &folder,
            &usage::Run {
                action: &name,
                at,
                changes: recorded_error.is_none().then_some(0),
                error: recorded_error,
            },
            claimed_slot,
) }).await??;
    if let Some(error) = error {
        anyhow::bail!("{error}");
    }
    Ok(
        json!({"ran": true, "cron": id, "function": cron.function, "scheduledAt": scheduled_at, "status": status, "at": at}),
    )
}
