use std::thread;

pub fn run_cases<Case: Send>(
    cases: impl IntoIterator<Item = (String, Case)>,
    run: impl Fn(Case) + Sync,
) {
    thread::scope(|scope| {
        let run = &run;
        let threads: Vec<_> = cases
            .into_iter()
            .map(|(name, case)| {
                // The panic hook includes the thread name with the original assertion.
                let worker = thread::Builder::new()
                    .name(name.clone())
                    .spawn_scoped(scope, move || run(case))
                    .unwrap_or_else(|error| panic!("could not start case {name}: {error}"));
                (name, worker)
            })
            .collect();
        let failures: Vec<_> = threads
            .into_iter()
            .filter_map(|(name, worker)| worker.join().is_err().then_some(name))
            .collect();
        assert!(failures.is_empty(), "failed cases: {}", failures.join(", "));
    });
}
