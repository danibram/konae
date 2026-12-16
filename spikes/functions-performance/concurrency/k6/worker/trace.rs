use std::cell::Cell;

thread_local! {
    static TIMES: Cell<[u64; 13]> = const { Cell::new([0; 13]) };
}

fn now() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) };
    assert_eq!(rc, 0);
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

pub fn start() {
    TIMES.set([0; 13]);
    mark(0);
}

pub fn mark(index: usize) {
    let mut times = TIMES.get();
    // Reject repeated actions or chunks instead of attributing their cost to another stage.
    if times[index] != 0 {
        times[0] = 0;
    }
    times[index] = now();
    TIMES.set(times);
}

pub fn finish() -> Option<String> {
    let times = TIMES.get();
    if times[0] == 0 || times.windows(2).any(|p| p[1] < p[0]) {
        return None;
    }
    let intervals = times.windows(2).map(|p| (p[1] - p[0]).to_string());
    Some(intervals.collect::<Vec<_>>().join(","))
}

#[test]
fn each_request_needs_one_action_and_one_chunk() {
    start();
    for index in 1..13 {
        mark(index);
    }
    assert_eq!(finish().unwrap().split(',').count(), 12);
    start();
    assert!(finish().is_none());
    for index in 1..13 {
        mark(index);
        if index == 8 {
            mark(index);
        }
    }
    assert!(finish().is_none());
}
