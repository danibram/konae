use std::cell::RefCell;

thread_local! {
    static TIMES: RefCell<Vec<u64>> = const { RefCell::new(Vec::new()) };
}

pub fn start() {
    TIMES.with_borrow_mut(Vec::clear);
    mark();
}

pub fn mark() {
    let mut time = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    assert_eq!(unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut time) }, 0);
    TIMES.with_borrow_mut(|values| {
        if values.len() < 14 {
            values.push(time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64);
        }
    });
}

pub fn finish() -> Option<String> {
    TIMES.with_borrow(|values| {
        if values.len() != 13 {
            return None;
        }
        let intervals = values.windows(2).map(|p| (p[1] - p[0]).to_string());
        Some(intervals.collect::<Vec<_>>().join(","))
    })
}

#[test]
fn profiles_need_exactly_one_call_per_marker() {
    start();
    for _ in 0..12 {
        mark();
    }
    assert_eq!(finish().unwrap().split(',').count(), 12);
    mark();
    assert!(finish().is_none());
    start();
    assert!(finish().is_none());
}
