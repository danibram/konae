use crate::{ActionDefinition, ActionProgram};
use serde_json::Value;
use std::collections::HashSet;

pub fn validate_action(name: &str, action: &ActionDefinition) -> Result<(), crate::refusal::Refusal> {
    let Some(page) = action.page.as_ref() else { return Ok(()) };
    if action.kind != "query" || action.access != "anonymous" {
        return Err(crate::refusal::refuse(
            "page.query",
            format!("Action {name} declares a page path, so it must be an anonymous query."),
        ));
    }
    if action.http.is_some() {
        return Err(crate::refusal::refuse(
            "page.route-conflict",
            format!("Action {name} declares both http and page. Declare one."),
        ));
    }
    if selected_columns(&action.statement).is_some_and(|columns| !columns.contains("title")) {
        return Err(crate::refusal::refuse(
            "page.title",
            format!("Action {name} has a page query that does not return a title column."),
        ));
    }
    let invalid = || crate::refusal::refuse("page.invalid", format!("Action {name} has an invalid page binding."));
    let Some(record) = page.as_object() else { return Err(invalid()) };
    if record.keys().any(|key| !["path", "file", "list"].contains(&key.as_str())) {
        return Err(invalid());
    }
    let Some(path) = record.get("path").and_then(Value::as_str) else { return Err(invalid()) };
    let Some(file) = record.get("file").and_then(Value::as_str) else { return Err(invalid()) };
    if !super::valid_action_path(path, true) {
        return Err(crate::refusal::refuse(
            "page.path-invalid",
            format!(
                "Action {name} has an invalid page path. Use a leading \"/\" and segments of letters, digits, \".\", \"_\", \"~\" or \"-\", with parameters such as \":slug\" after the first segment."
            ),
        ));
    }
    let parts = path[1..].split('/');
    if super::is_reserved_action_segment(parts.clone().next().unwrap_or("")) {
        return Err(crate::refusal::refuse(
            "page.path-reserved",
            format!(
                "Action {name} binds the reserved path {path}. Paths under /_konae, /oauth, /.well-known and /mcp belong to the Kernel."
            ),
        ));
    }
    let params = parts.filter_map(|part| part.strip_prefix(':')).collect::<Vec<_>>();
    let inputs = action.input_keys().collect::<Vec<_>>();
    if params.iter().collect::<HashSet<_>>().len() != params.len()
        || params.len() != inputs.len()
        || params.iter().any(|param| !inputs.contains(param))
    {
        return Err(crate::refusal::refuse(
            "page.bindings",
            format!("Action {name} declares page parameters that do not match its input bindings."),
        ));
    }
    if !crate::safe_relative_path(file) {
        return Err(invalid());
    }
    if let Some(list) = record.get("list") {
        if !list.as_str().is_some_and(crate::action_shape::dotted_name) {
            return Err(crate::refusal::refuse(
                "page.list-invalid",
                format!("Action {name} has an invalid page list. Name an anonymous query with no input bindings."),
            ));
        }
    }
    Ok(())
}

pub fn check_program(program: &ActionProgram) -> Result<(), crate::refusal::Refusal> {
    let mut paths: Vec<(&str, &str)> = Vec::new();
    let mut files = std::collections::HashMap::<&str, (&str, usize)>::new();
    let mut names = program.actions.keys().collect::<Vec<_>>();
    names.sort();
    for name in &names {
        let Some(page) = program.actions[*name].page.as_ref() else { continue };
        let Some(path) = page.get("path").and_then(Value::as_str) else { continue };
        let Some(file) = page.get("file").and_then(Value::as_str) else { continue };
        if file == "index.html" {
            return Err(crate::refusal::refuse(
                "page.file-invalid",
                format!("Action {name} names index.html as a page file, but index.html is the app entry page."),
            ));
        }
        let depth = path.split('/').filter(|segment| !segment.is_empty()).count();
        if let Some((earlier, earlier_depth)) = files.get(file) {
            if *earlier_depth != depth {
                return Err(crate::refusal::refuse(
                    "page.file-depth",
                    format!("Actions {earlier} and {name} name the same page file at different path depths."),
                ));
            }
        } else {
            files.insert(file, (name.as_str(), depth));
        }
        if let Some((earlier, _)) = paths.iter().find(|(_, prior)| page_paths_overlap(prior, path)) {
            return Err(crate::refusal::refuse(
                "page.duplicate",
                format!("Actions {earlier} and {name} both bind page path {path}."),
            ));
        }
        paths.push((name.as_str(), path));
    }
    for (name, action) in &program.actions {
        let Some(list) = action.page.as_ref().and_then(|page| page.get("list")).and_then(Value::as_str) else {
            continue;
        };
        let Some(target) = program.actions.get(list) else {
            return Err(crate::refusal::refuse(
                "page.list-undeclared",
                format!("Action {name} names {list} as its page list, which is not declared."),
            ));
        };
        if target.kind != "query" || target.access != "anonymous" || target.inputs().next().is_some() {
            return Err(crate::refusal::refuse(
                "page.list-invalid",
                format!("Action {name} has an invalid page list. Name an anonymous query with no input bindings."),
            ));
        }
        let Some(columns) = selected_columns(&target.statement) else { continue };
        let path = action.page.as_ref().and_then(|page| page.get("path")).and_then(Value::as_str).unwrap_or("");
        let mut expected = path
            .trim_start_matches('/')
            .split('/')
            .filter_map(|segment| segment.strip_prefix(':'))
            .map(str::to_owned)
            .collect::<HashSet<_>>();
        if columns.contains("updated") {
            expected.insert("updated".into());
        }
        if columns != expected {
            return Err(crate::refusal::refuse(
                "page.list-columns",
                format!(
                    "Action {name} names {list} as its page list, whose columns must match the page parameters and optional updated."
                ),
            ));
        }
    }
    Ok(())
}

fn page_paths_overlap(left: &str, right: &str) -> bool {
    let mut left = left.split('/').skip(1);
    let mut right = right.split('/').skip(1);
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) if a == b || a.starts_with(':') || b.starts_with(':') => {}
            (None, None) => return true,
            _ => return false,
        }
    }
}

fn selected_columns(statement: &str) -> Option<HashSet<String>> {
    let tokens = crate::sql_tokens(statement);
    Some(crate::actions::sql::page_column_tokens(&tokens)?.map(|token| token.text.to_ascii_lowercase()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn pages(paths: &[String]) -> ActionProgram {
        let actions = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let name = format!("posts.get{index:03}");
                let action = serde_json::from_value(json!({
                    "kind":"query", "access":"anonymous", "statement":"SELECT ?1 AS title LIMIT 1",
                    "bindings":[{"source":"input","key":"slug","type":"string"}],
                    "page":{"path":path, "file":"post.html"}
                }))
                .unwrap();
                (name, action)
            })
            .collect();
        ActionProgram { version: 1, actions }
    }

    #[test]
    fn overlap_requires_equal_depth_and_accepts_a_parameter_on_either_side() {
        for (left, right, expected) in [
            ("/posts/:slug", "/posts/a", true),
            ("/posts/:slug", "/posts/:id", true),
            ("/posts/:slug", "/posts", false),
            ("/posts", "/posts/more", false),
            ("/posts/:slug/raw", "/posts/one/print", false),
            ("/posts/:slug/raw", "/posts/one/:view", true),
            ("/posts/:slug", "/Posts/:slug", false),
            ("/posts", "/posts", true),
        ] {
            assert_eq!(page_paths_overlap(left, right), expected);
            assert_eq!(page_paths_overlap(right, left), expected);
        }
    }

    #[test]
    fn overlap_reports_the_first_conflicting_action_in_name_order() {
        let program = pages(&["/a/x/:slug".into(), "/a/y/:slug".into(), "/a/:slug/z".into()]);
        let error = check_program(&program).unwrap_err();
        assert_eq!(error.code, "page.duplicate");
        assert_eq!(error.message, "Actions posts.get000 and posts.get002 both bind page path /a/:slug/z.");
    }

    #[test]
    #[ignore]
    fn bench_round7_pagecheck() {
        for (case, count) in [("single", 1), ("ten", 10), ("distinct", 100), ("shared", 100), ("conflict", 100)] {
            let mut paths: Vec<_> = (0..count)
                .map(|i| match case {
                    "shared" => format!("/posts/category/{i}/:slug"),
                    _ => format!("/posts{i}/:slug"),
                })
                .collect();
            if case == "conflict" {
                paths[99] = paths[98].clone();
            }
            let program = pages(&paths);
            let mut samples = Vec::new();
            for run in 0..36 {
                let start = std::time::Instant::now();
                let result = check_program(std::hint::black_box(&program));
                let elapsed = start.elapsed().as_nanos();
                if case == "conflict" {
                    assert_eq!(result.unwrap_err().code, "page.duplicate");
                } else {
                    result.unwrap();
                }
                if run >= 5 {
                    samples.push(elapsed);
                }
            }
            samples.sort_unstable();
            eprintln!("pagecheck case={case} n=31 p50={} p95={} ns", samples[15], samples[29]);
        }
    }
}
