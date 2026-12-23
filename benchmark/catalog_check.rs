// Only the untimed export records controller inputs. Preserve the order received.
use crate::control::{cpu_limiter::CpuLimiterTarget, thread_priority::ThreadPriorityClaim};

thread_local! {
    static REQUESTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn record_thread(claim: &ThreadPriorityClaim, allow_cross_session: bool) {
    let process = &claim.target;
    REQUESTS.with_borrow_mut(|out| {
        out.push(format!(
            "{},{},{:?},{:?},{},{},,{},{allow_cross_session}",
            process.id,
            process.creation_time,
            claim.owner,
            claim.priority,
            process.name,
            process.executable_path.to_str().unwrap(),
            process.guard_disabled(),
        ));
    });
}

pub(crate) fn record_limiter(targets: &[CpuLimiterTarget]) {
    for target in targets {
        transition(target, "CpuLimiter");
    }
}

pub(crate) fn transition(target: &CpuLimiterTarget, operation: &str) {
    let process = &target.suspension_target.process;
    assert!(target.ancestor_process_ids.is_empty());
    REQUESTS.with_borrow_mut(|out| {
        out.push(format!(
            "{},{},{operation},{},{},{},{:?},{},{}",
            process.id,
            process.creation_time,
            target.allowed_cpu_time_percent,
            process.name,
            process.executable_path.to_str().unwrap(),
            target.suspension_target.is_service_account,
            process.guard_disabled(),
            target.allow_cross_session_process_control,
        ));
    });
}

#[test]
fn catalog_requests() {
    let mut out = std::io::BufWriter::new(std::fs::File::create("requests.csv").unwrap());
    writeln!(
        out,
        "mode,processes,rules,pass,pid,creation_time,operation,value,name,path,\
         service_account,guard_disabled,allow_cross_session"
    )
    .unwrap();
    for case in std::env::var("CATALOG_CASES").unwrap().split(';') {
        let mut parts = case.split(',');
        let mode = parts.next().unwrap();
        let mut rows = catalog_rows(parts.next().unwrap().parse().unwrap());
        let reuse = mode == "focus";
        let settings = configure(parts.next().unwrap().parse().unwrap(), mode);
        let mut runner = RuntimeCore::default();
        let start = Instant::now();
        // Check both focus transitions or initial assignment, retention and PID reuse.
        for i in 0..3 {
            let mut obs = samples(i, &mut rows);
            obs.set_reuse_priority_checks(reuse && i > 0);
            let count = dispatch(&mut runner, &settings, &mut obs, start, i, reuse);
            let requests = REQUESTS.take();
            assert_eq!(count, if reuse && i > 0 { 2 } else { rows.len() });
            let transitions = if RECONCILE.get() {
                count + usize::from(i == 2)
            } else {
                0
            };
            assert_eq!(requests.len(), count + transitions, "{case} {i}");
            assert!(ROWS.with_borrow(Vec::is_empty));
            for request in requests {
                writeln!(out, "{case},{i},{request}").unwrap();
            }
        }
        // Runtime shutdown withdraws the remaining jobs before the next case begins.
        if RECONCILE.get() {
            runner.shutdown().unwrap();
        }
        drop(runner);
        for request in REQUESTS.take() {
            writeln!(out, "{case},shutdown,{request}").unwrap();
        }
    }
    out.flush().unwrap();
}
