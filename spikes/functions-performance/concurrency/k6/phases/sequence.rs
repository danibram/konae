use konae_functions_executor::{
    Budget, MemoryPolicy, Worker,
    protocol::{Input, WorkerLimits},
};
use serde_json::json;
use std::{fs, time::Duration};

fn cpu(pid: u32) -> u64 {
    fs::read_dir(format!("/proc/{pid}/task"))
        .unwrap()
        .map(|task| {
            let path = task.unwrap().path().join("schedstat");
            fs::read_to_string(path)
                .unwrap()
                .split_whitespace()
                .next()
                .unwrap()
                .parse::<u64>()
                .unwrap()
        })
        .sum()
}

fn main() {
    let timeout = Duration::from_secs(8);
    let entries = ["public", "member"];
    let mut group = ["shared", "split"].map(|layout| {
        let files = entries.map(|name| {
            let code = if layout == "shared" { "shared" } else { name };
            (
                name.to_owned(),
                fs::File::open(format!("/tmp/{code}.cwasm")).unwrap(),
            )
        });
        let worker = Worker::spawn_prepared_with_policy(
            std::path::Path::new("/bench/cmpTrace/konae-functions-runner-wasm"),
            files.into(),
            &Budget::new(timeout),
            WorkerLimits::default(),
            MemoryPolicy::Wasm,
        )
        .unwrap();
        let pid = worker.pid().unwrap();
        let status = fs::read_to_string(format!("/proc/{pid}/status")).unwrap();
        assert_eq!(
            status
                .lines()
                .find(|line| line.starts_with("Uid:"))
                .unwrap()
                .split_whitespace()
                .nth(2),
            Some("10002")
        );
        (layout, worker, pid)
    });
    let calls = entries.map(|scope| {
        let input = Input {
            url: format!("https://app.invalid/api/records/{scope}"),
            method: "GET".into(),
            headers: vec![("accept".into(), "application/json".into())],
            actor: (if scope == "member" { "alice" } else { "" }).into(),
            body: vec![], body_len: 0, operations: vec![],
        };
        let rows = json!((0..20).map(|id| json!({
            "id":format!("seed-{id:04}"),
            "value":format!("app0-{}-{id:04}-{}", if scope=="member" {"01"} else {"00"}, "a".repeat(96))
        })).collect::<Vec<_>>());
        (input, rows.clone(), rows.to_string(), format!("{scope}.read"))
    });
    println!("round,layout,pattern,reads,cpu_us,instantiate_us,before_us,after_us,drop_us");
    for round in 0..34 {
        for step in 0..4 {
            let idx = (round / 2 + if round % 2 == 0 { step } else { 3 - step }) % 4;
            let (layout, worker, pid) = &mut group[idx / 2];
            let spread = idx % 2 == 1;
            assert_eq!(worker.pid(), Some(*pid));
            let mut tot = [0_u64; 14];
            let start = cpu(*pid);
            for i in 0..200 {
                let j = usize::from(if spread { i % 5 == 4 } else { i >= 160 });
                let (input, rows, expected, action) = &calls[j];
                let reply = worker
                    .invoke_with(
                        entries[j],
                        input.clone(),
                        &Budget::new(timeout),
                        &mut |op, args| {
                            assert_eq!(op, "action");
                            assert_eq!(&args["name"], action.as_str());
                            Ok(rows.clone())
                        },
                    )
                    .unwrap();
                assert_eq!(reply.status, 200);
                assert_eq!(&reply.body, expected);
                let times: Vec<u64> = reply
                    .headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("x-worker-cpu-ns"))
                    .unwrap()
                    .1
                    .split(',')
                    .map(|v| v.parse().unwrap())
                    .collect();
                assert_eq!(times.len(), 15);
                assert_eq!(times[14], 1);
                for i in 0..14 {
                    tot[i] += times[i];
                }
            }
            let cost = cpu(*pid) - start;
            if round >= 2 {
                let to_us = |ns: u64| ns as f64 / 200000.;
                println!(
                    "{},{layout},{},200,{:.3},{:.3},{:.3},{:.3},{:.3}",
                    round - 2,
                    if spread { "spread" } else { "grouped" },
                    to_us(cost),
                    to_us(tot[3]),
                    to_us(tot[5]),
                    to_us(tot[9]),
                    to_us(tot[13])
                );
            }
        }
    }
}
