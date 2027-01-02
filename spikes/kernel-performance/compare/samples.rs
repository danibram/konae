#[cfg(test)]
fn perf_samples(case: &str, metric: &str, values: &[u128]) {
    eprintln!("KONAE_SAMPLE {}", serde_json::json!([case, metric, values]));
}
