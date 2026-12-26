// SPDX-License-Identifier: GPL-3.0-only
//! Test-only wall clock on the calling thread. Parallel stages include the
//! wait for workers, not the sum of their CPU times. Never mark per row.
use std::cell::RefCell;
use std::fmt::Write;
use std::time::Instant;

type Boundary = (&'static str, Instant);
thread_local! {
    static ACTIVE: RefCell<Option<Vec<Boundary>>> = const { RefCell::new(None) };
}

pub(in crate::core::archive) fn mark(stage: &'static str) {
    ACTIVE.with_borrow_mut(|active| {
        if let Some(events) = active {
            events.push((stage, Instant::now()));
        }
    });
}

pub(super) struct MarkOnReturn(pub(super) &'static str);

impl Drop for MarkOnReturn {
    fn drop(&mut self) {
        mark(self.0);
    }
}

pub(crate) struct Timeline {
    stages: Vec<Boundary>,
    end: Instant,
}

pub(crate) fn measure<T>(search: impl FnOnce() -> T) -> (T, Timeline) {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTIVE.take();
        }
    }
    ACTIVE.with_borrow_mut(|active| {
        assert!(active.is_none(), "nested timing");
        *active = Some(Vec::with_capacity(10));
    });
    let _reset = Reset;
    mark("prepare");
    let result = search();
    let end = Instant::now();
    let stages = ACTIVE.take().unwrap();
    (result, Timeline { stages, end })
}

impl Timeline {
    pub(crate) fn report(&self, sent: Instant, confirmed: Instant) -> String {
        if self.end <= sent {
            return "already_finished".into();
        }
        if self.end <= confirmed {
            return "signal_race".into();
        }
        let start = self.stages[0].1;
        if sent < start {
            return "before_start".into();
        }
        let mut line = format!(
            "cancel_us={} sent_us={} signal_window_us={}",
            (self.end - sent).as_micros(),
            (sent - start).as_micros(),
            (confirmed - sent).as_micros()
        );
        for (i, &(stage, begin)) in self.stages.iter().enumerate() {
            let end = self.stages.get(i + 1).map_or(self.end, |next| next.1);
            if begin <= sent && sent < end {
                write!(line, " stage={stage}").unwrap();
            }
            if end > sent {
                write!(line, " {stage}_us={}", (end - begin.max(sent)).as_micros()).unwrap();
            }
        }
        line
    }
}

#[test]
fn cancellation_only_counts_the_tail_of_each_stage() {
    use std::time::Duration;
    let start = Instant::now();
    let at = |us| start + Duration::from_micros(us);
    let trace = Timeline {
        stages: vec![("scan", at(1)), ("sort", at(6)), ("drop", at(10))],
        end: at(15),
    };
    assert_eq!(
        trace.report(at(3), at(4)),
        "cancel_us=12 sent_us=2 signal_window_us=1 stage=scan scan_us=3 sort_us=4 drop_us=5"
    );
    assert!(
        trace
            .report(at(6), at(6))
            .ends_with("stage=sort sort_us=4 drop_us=5")
    );
    assert_eq!(trace.report(at(0), at(0)), "before_start");
    assert_eq!(trace.report(at(15), at(16)), "already_finished");
    assert_eq!(trace.report(at(14), at(16)), "signal_race");
}

#[test]
fn measurements_are_local_to_one_search_and_thread() {
    let (_, first) = measure(|| {
        std::thread::spawn(|| mark("other")).join().unwrap();
        mark("local");
    });
    assert_eq!(first.stages.len(), 2);
    assert_eq!(first.stages[1].0, "local");
    let (_, next) = measure(|| ());
    assert_eq!(next.stages.len(), 1);
}
