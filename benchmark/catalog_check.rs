// Only the untimed export records controller inputs. Preserve the order received.
use crate::control::{cpu_limiter::CpuLimiterTarget, thread_priority::ThreadPriorityClaim};

thread_local! {
    static REQUESTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

pub(crate) fn record_thread(claim: &ThreadPriorityClaim) {
    REQUESTS.with_borrow_mut(|out| {
        out.push(format!(
            "{},{},{:?},{:?}",
            claim.target.id, claim.target.creation_time, claim.owner, claim.priority
        ));
    });
}

pub(crate) fn record_limiter(targets: &[CpuLimiterTarget]) {
    REQUESTS.with_borrow_mut(|out| {
        for target in targets {
            let process = &target.suspension_target.process;
            out.push(format!(
                "{},{},CpuLimiter,{}",
                process.id, process.creation_time, target.allowed_cpu_time_percent
            ));
        }
    });
}

#[test]
fn catalog_requests() {
    let mut out = std::io::BufWriter::new(std::fs::File::create("requests.csv").unwrap());
    writeln!(
        out,
        "mode,processes,rules,pass,pid,creation_time,operation,value"
    )
    .unwrap();
    for case in std::env::var("CATALOG_CASES").unwrap().split(';') {
        let mut parts = case.split(',');
        let mode = parts.next().unwrap();
        let rows = catalog_rows(parts.next().unwrap().parse().unwrap());
        let duty = mode == "limiter";
        let reuse = mode == "focus";
        let settings = configure(parts.next().unwrap().parse().unwrap(), duty);
        let mut runner = RuntimeCore::default();
        let start = Instant::now();
        // Full selection, switch focus, then switch back under the same deadline.
        for i in 0..3 {
            let mut obs = samples(rows[i % 2].id, &rows);
            obs.set_reuse_priority_checks(reuse && i > 0);
            let count = dispatch(&mut runner, &settings, &mut obs, start, i, duty, reuse);
            let requests = REQUESTS.take();
            assert_eq!(requests.len(), count, "{case} {i}");
            assert!(ROWS.with_borrow(Vec::is_empty));
            for request in requests {
                writeln!(out, "{case},{i},{request}").unwrap();
            }
        }
    }
    out.flush().unwrap();
}
