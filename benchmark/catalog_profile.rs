// Appended to the allocation fixture. Count requests on this stack using the
// process-wide counters, so concurrent allocator noise cannot be distinguished.
#[derive(Default)]
struct Attribution {
    stages: [[usize; 2]; STAGES.len()],
    accounted: [usize; 2],
    in_target_key: bool,
}

thread_local! {
    static PROFILE: RefCell<Attribution> = RefCell::default();
}

fn profile_reset() {
    PROFILE.with_borrow_mut(|p| *p = Attribution::default());
}

fn requests() -> [usize; 2] {
    [ALLOCS.load(Relaxed), BYTES.load(Relaxed)]
}

pub(crate) fn profile<T>(stage: usize, run: impl FnOnce() -> T) -> T {
    let name = STAGES[stage];
    let (prior, in_key) = PROFILE.with_borrow(|p| (p.accounted, p.in_target_key));
    // The key helpers are shared with other features and lookup paths.
    if name.starts_with("key_") && !in_key {
        return run();
    }
    if name == "target_key" {
        PROFILE.with_borrow_mut(|p| p.in_target_key = true);
    }
    let before = requests();
    let result = run();
    let after = requests();
    PROFILE.with_borrow_mut(|p| {
        p.in_target_key = in_key;
        for i in 0..2 {
            // A nested measurement already owns its part of this interval.
            let nested = p.accounted[i] - prior[i];
            let exclusive = after[i] - before[i] - nested;
            p.accounted[i] += exclusive;
            p.stages[stage][i] += exclusive;
        }
    });
    result
}

fn profile_write(out: &mut impl std::io::Write, mode: &str, n: usize, rules: usize, pass: usize) {
    let total = requests();
    PROFILE.with_borrow(|p| {
        let other = [total[0] - p.accounted[0], total[1] - p.accounted[1]];
        for (name, [count, bytes]) in STAGES
            .iter()
            .copied()
            .zip(p.stages)
            .chain([("other", other)])
        {
            writeln!(out, "{mode},{n},{rules},{pass},{name},{count},{bytes}").unwrap();
        }
    });
}
