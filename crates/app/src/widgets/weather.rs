use super::*;
use pecofence_platform::weather::WeatherClient;

pub(super) type WeatherJobs = HashMap<WeatherConfig, Arc<Mutex<WeatherJob>>>;

#[derive(Default)]
pub(super) struct WeatherJob {
    client: WeatherClient,
    running: bool,
    retry_after: Option<Instant>,
    failures: u32,
}

pub(super) fn refresh(
    jobs: &mut WeatherJobs,
    request: WeatherConfig,
    force: bool,
    control: &Arc<(Mutex<WorkerControl>, Condvar)>,
    snapshot: &Arc<Mutex<WidgetTelemetrySnapshot>>,
    sequence: &Arc<AtomicU64>,
    hwnd: isize,
    msg: u32,
) {
    let job = jobs.entry(request.clone()).or_default();
    let mut client = {
        let mut job = job.lock().unwrap_or_else(|e| e.into_inner());
        let cached = job.retry_after.is_some_and(|t| Instant::now() < t);
        if job.running
            || (!force
                && cached
                && snapshot
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .weather
                    .contains_key(&request))
        {
            return;
        }
        job.running = true;
        std::mem::take(&mut job.client)
    };
    let (pending, control, snapshot, sequence) = (
        job.clone(),
        control.clone(),
        snapshot.clone(),
        sequence.clone(),
    );
    let spawned = std::thread::Builder::new()
        .name("cleardesk-weather".into())
        .spawn(move || {
            if force {
                client.clear_location_cache();
            }
            let result = client.fetch(&request);
            {
                let mut state = pending.lock().unwrap_or_else(|e| e.into_inner());
                state.client = client;
                state.running = false;
                state.failures = if result.is_ok() {
                    0
                } else {
                    state.failures.saturating_add(1)
                };
                let seconds = if state.failures == 0 {
                    900
                } else {
                    (60u64 << state.failures.min(4)).min(900)
                };
                state.retry_after = Some(Instant::now() + Duration::from_secs(seconds));
            }
            let current = control.0.lock().unwrap_or_else(|e| e.into_inner());
            if current.shutdown || !current.sources.weather.contains_key(&request) {
                return;
            }
            let mut snapshot = snapshot.lock().unwrap_or_else(|e| e.into_inner());
            let weather = snapshot.weather.entry(request).or_default();
            match result {
                Ok(forecast) => *weather = forecast,
                Err(reason) => weather.error = Some(reason),
            }
            publish_notify(hwnd, msg, &sequence);
        });
    if let Err(error) = spawned {
        job.lock().unwrap_or_else(|e| e.into_inner()).running = false;
        tracing::warn!(%error, "could not start weather update");
    }
}
