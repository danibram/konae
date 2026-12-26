#[test]
#[ignore]
fn profile_mixed_programs() {
    use std::sync::{Arc, Weak};

    let scenario = std::env::var("CACHE_CASE").unwrap();
    let (large, repeats) = match scenario.as_str() {
        "small" => (0, 1),
        "one" => (1, 1),
        "fit" => (3, 1),
        "pressure" | "interleaved" => (4, 1),
        "overflow" => (5, 1),
        "frequent" => (5, 4),
        _ => panic!("unknown cache case"),
    };
    let ids = (0..1000)
        .map(|id| id.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let program = |count: usize| {
        let mut actions = serde_json::Map::new();
        for index in 0..count {
            actions.insert(
                format!("report.row{index}"),
                json!({
                    "kind":"query", "access":"anonymous", "bindings":[],
                    "statement":format!("SELECT id FROM items WHERE id IN ({ids}) LIMIT 1")
                }),
            );
        }
        let source = json!({"version":1,"actions":actions}).to_string();
        super::super::shape::read(&source).unwrap();
        source
    };
    let big = program(62);
    let small = program(4);
    assert!((65537..=262144).contains(&big.len()) && small.len() < 65536);
    let apps = (0..large + 12)
        .map(|i| {
            deployment(
                &format!("app{i}"),
                "r1",
                if i < large {
                    big.clone()
                } else {
                    small.clone()
                },
            )
        })
        .collect::<Vec<_>>();
    let mut order = Vec::new();
    if scenario == "interleaved" {
        for i in 0..large {
            order.push(i);
            order.extend(large + 3 * i..large + 3 * i + 3);
        }
    } else {
        order.extend(0..large);
        for _ in 0..repeats {
            order.extend(large..apps.len());
        }
    }
    let mut last = vec![Weak::new(); apps.len()];
    let mut cycles = Vec::new();
    let mut latency = Vec::new();
    let mut reloads = Vec::new();
    let mut first = 0;
    for pass in 0..65 {
        let mut misses = 0;
        let mut observations = Vec::with_capacity(12 * repeats);
        let start = Instant::now();
        for &i in &order {
            let one = Instant::now();
            let current = get(Path::new("/mixed"), &apps[i]).unwrap();
            let elapsed = one.elapsed().as_nanos();
            assert_eq!(
                current.program.actions.len(),
                if i < large { 62 } else { 4 }
            );
            let reference = Arc::downgrade(&current);
            if i >= large {
                observations.push(elapsed);
                misses += u128::from(!reference.ptr_eq(&last[i]));
            }
            last[i] = reference;
        }
        let elapsed = start.elapsed().as_nanos();
        if pass == 0 {
            first = elapsed;
        }
        if pass >= 5 {
            cycles.push(elapsed);
            latency.extend(observations);
            reloads.push(misses);
        }
    }
    let name = format!("cache/{scenario}");
    crate::perf_samples(&name, "first_ns", &[first]);
    crate::perf_samples(&name, "round_ns", &cycles);
    crate::perf_samples(&name, "small_ns", &latency);
    crate::perf_samples(&name, "small_reloads", &reloads);
}
