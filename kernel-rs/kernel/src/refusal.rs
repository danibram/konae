use serde_json::{Map, Value, json};
use std::sync::OnceLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    pub code: &'static str,
    pub message: String,
}

pub fn refuse(code: &'static str, message: impl Into<String>) -> Refusal {
    Refusal {
        code,
        message: message.into(),
    }
}

pub fn check_setting_expected(
    expected: Option<&Value>,
    current: Value,
    can_read: bool,
) -> std::result::Result<(), Refusal> {
    if expected.is_some_and(|expected| expected != &current) {
        let message = if can_read {
            format!(
                "The setting changed since you read it. Its current value is {current}. Read it again before changing it."
            )
        } else {
            "The setting changed since you read it. Read it again before changing it.".to_owned()
        };
        return Err(refuse("setting.changed", message));
    }
    Ok(())
}

impl Refusal {
    pub fn join(refusals: impl IntoIterator<Item = Self>) -> Option<Self> {
        let mut refusals = refusals.into_iter();
        let mut first = refusals.next()?;
        for refusal in refusals {
            first.message.push(' ');
            first.message.push_str(&refusal.message);
        }
        Some(first)
    }

    pub fn hint(&self) -> Value {
        hint(self.code)
    }

    pub fn to_json(&self) -> Value {
        json!({"code": self.code, "message": self.message, "hint": self.hint()})
    }

    pub(crate) fn http_body(&self) -> Value {
        json!({"error": self.message, "code": self.code, "hint": self.hint()})
    }

    pub(crate) fn from_http_body(body: &Value) -> Option<Self> {
        let received_code = body.get("code")?.as_str()?;
        let (code, _) = table().get_key_value(received_code)?;
        Some(refuse(code.as_str(), body.get("error")?.as_str()?))
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Refusal {}

pub fn table() -> &'static Map<String, Value> {
    static TABLE: OnceLock<Map<String, Value>> = OnceLock::new();
    TABLE.get_or_init(|| {
        serde_json::from_str(include_str!("refusal-codes.json"))
            .expect("refusal-codes.json is a JSON object")
    })
}

pub fn hint(code: &str) -> Value {
    table().get(code).cloned().unwrap_or(Value::Null)
}

pub fn of(error: &anyhow::Error) -> Option<&Refusal> {
    error.downcast_ref::<Refusal>()
}

#[cfg(any(test, feature = "testing"))]
pub fn assert_case<T>(case: &Value, outcome: Result<T, Refusal>) {
    let name = &case["case"];
    match (case["error"].as_str(), outcome) {
        (None, Ok(_)) => {}
        (None, Err(refusal)) => panic!("{name}: refused with {refusal:?}"),
        (Some(message), Ok(_)) => panic!("{name}: passed, but the case expects {message}"),
        (Some(message), Err(refusal)) => {
            let code = case["code"]
                .as_str()
                .unwrap_or_else(|| panic!("{name}: a refusal case names no code"));
            assert_eq!(refusal.message, message, "{name}");
            assert_eq!(refusal.code, code, "{name}");
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::Value;

    const GROUPS: &[&str] = &[
        "action",
        "build",
        "call",
        "connects",
        "domain",
        "guard",
        "hostname",
        "mutation",
        "notify",
        "page",
        "path",
        "query",
        "release",
        "route",
        "schedule",
        "schema",
        "schema-transform",
        "secret",
        "setting",
        "signal",
        "signature",
        "signin",
        "sources",
        "statement",
        "module",
        "function",
        "cron",
        "documents",
        "files",
        "ftps",
        "search",
    ];

    fn refusal_cases() -> Vec<(String, String, Option<String>)> {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with("-cases.json"))
            .collect();
        files.sort();
        let mut cases = Vec::new();
        for file in files {
            let value: Value =
                serde_json::from_str(&std::fs::read_to_string(dir.join(&file)).unwrap()).unwrap();
            let list = value.get("cases").cloned().unwrap_or(value);
            for case in list.as_array().unwrap() {
                if case["error"].is_string()
                    || case["code"].is_string() && case["message"].is_string()
                {
                    let name = case["case"]
                        .as_str()
                        .or_else(|| case["name"].as_str())
                        .unwrap_or("");
                    cases.push((
                        file.clone(),
                        name.to_owned(),
                        case["code"].as_str().map(str::to_owned),
                    ));
                }
            }
        }
        cases
    }

    #[test]
    fn every_code_is_a_dotted_name_in_a_known_group_with_a_fix_and_a_one_line_remedy() {
        for (code, row) in super::table() {
            let (group, rule) = code
                .split_once('.')
                .unwrap_or_else(|| panic!("{code} has no group"));
            assert!(GROUPS.contains(&group), "{code} is not in a known group");
            assert!(
                !rule.is_empty()
                    && rule.chars().all(|c| c.is_ascii_lowercase()
                        || c.is_ascii_digit()
                        || c == '-'
                        || c == '.'),
                "{code} is not lowercase dotted"
            );
            assert!(
                matches!(row["fix"].as_str(), Some("capsule" | "owner" | "operator")),
                "{code} has no fix"
            );
            let remedy = row["remedy"].as_str().unwrap_or("");
            assert!(
                !remedy.is_empty() && !remedy.contains('\n'),
                "{code} has no one-line remedy"
            );
        }
    }

    #[test]
    fn every_refusal_case_names_a_code_from_the_table() {
        let cases = refusal_cases();
        assert!(cases.len() > 300);
        for (file, case, code) in cases {
            let code =
                code.unwrap_or_else(|| panic!("{file}: the refusal case \"{case}\" names no code"));
            assert!(
                super::table().contains_key(&code),
                "{file}: \"{case}\" names {code}, which refusal-codes.json does not hold"
            );
        }
    }

    #[test]
    fn every_code_in_the_table_has_a_case() {
        let used: std::collections::HashSet<String> = refusal_cases()
            .into_iter()
            .filter_map(|(_, _, code)| code)
            .collect();
        let unused: Vec<&String> = super::table()
            .keys()
            .filter(|code| !used.contains(*code))
            .collect();
        assert!(unused.is_empty(), "no refusal case uses {unused:?}");
    }

    #[test]
    fn every_code_the_kernel_names_is_in_the_table() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut named = 0;
        let mut dirs = vec![dir];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else if path.extension().is_some_and(|extension| extension == "rs") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    for part in source.split("refuse(\"").skip(1) {
                        let code = &part[..part.find('"').unwrap()];
                        named += 1;
                        assert!(
                            super::table().contains_key(code),
                            "{} names {code}, which refusal-codes.json does not hold",
                            path.display()
                        );
                    }
                }
            }
        }
        assert!(named > 100);
    }

    #[test]
    fn expected_setting_conflicts_match_the_shared_cases() {
        let cases: Value = serde_json::from_str(include_str!("setting-cases.json")).unwrap();
        for case in cases["cases"].as_array().unwrap() {
            let expected = case["expected"].clone();
            let refused =
                super::check_setting_expected(Some(&expected), case["current"].clone(), true)
                    .unwrap_err();
            assert_eq!(refused.code, case["code"].as_str().unwrap());
            assert_eq!(refused.message, case["error"].as_str().unwrap());
        }
    }

    #[test]
    fn a_joined_refusal_keeps_the_first_code_and_every_sentence() {
        let joined = super::Refusal::join(vec![
            super::refuse(
                "signature.header-invalid",
                "Action a.b has an invalid signature header.",
            ),
            super::refuse(
                "signature.secret-invalid",
                "Action a.b names an invalid signature secret.",
            ),
        ])
        .unwrap();
        assert_eq!(joined.code, "signature.header-invalid");
        assert_eq!(
            joined.to_string(),
            "Action a.b has an invalid signature header. Action a.b names an invalid signature secret."
        );
        assert_eq!(joined.to_json()["hint"]["fix"], "capsule");
    }

    #[test]
    fn no_refusals_do_not_produce_a_code_or_message() {
        assert!(super::Refusal::join([]).is_none());
    }

    #[test]
    fn only_a_registered_code_with_an_http_error_message_recovers_a_refusal() {
        use super::{Refusal, refuse};
        use serde_json::json;

        let refusal = refuse("guard.invalid", "Action notes.save has an invalid guard.");
        let mut body = refusal.http_body();
        assert_eq!(Refusal::from_http_body(&body).unwrap(), refusal);
        body["hint"] = json!({"fix": "operator"});
        assert_eq!(
            Refusal::from_http_body(&body).unwrap().to_json(),
            refusal.to_json()
        );

        for body in [
            json!({"error": "A runtime failure.", "code": "deadline_exceeded"}),
            json!({"error": "A plain error."}),
            json!({"code": "guard.invalid", "message": "A structured message."}),
            json!({"code": "guard.invalid", "error": 500}),
        ] {
            assert!(Refusal::from_http_body(&body).is_none(), "{body}");
        }
    }

    #[tokio::test]
    async fn a_code_outside_the_catalog_stays_typed_only_inside_the_kernel() {
        use super::{Refusal, of};
        use axum::response::IntoResponse;

        let future = Refusal {
            code: "fixture.future-check",
            message: "This app needs a newer check.".to_owned(),
        };
        let error = crate::runtime::response_value(crate::refusal_error(&future))
            .await
            .unwrap_err();
        assert_eq!(of(&error), Some(&future));
        assert!(of(&error).unwrap().to_json()["hint"].is_null());

        let response = crate::refusal_error(&future);
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), 1024)
            .await
            .unwrap();
        let error = crate::runtime::response_value((status, body).into_response())
            .await
            .unwrap_err();
        assert!(of(&error).is_none());
        assert_eq!(error.to_string(), future.message);
    }
}
