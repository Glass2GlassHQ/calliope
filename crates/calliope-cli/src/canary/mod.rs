mod checks;
mod config;
mod record;
mod recording;
mod schedule;
mod status;
mod supervisor;

use std::collections::{BTreeMap, btree_map};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result, anyhow, bail, ensure};
use futures::stream::{FuturesUnordered, StreamExt};
use tokio::sync::Notify;
use tokio::sync::mpsc::{UnboundedSender, unbounded_channel};

use calliope_core::runner::read_proc_status_kb;

use checks::{FrameChecks, MEMORY_GROWTH_LIMIT_KIB_PER_HOUR, RssWindow};
use config::CanaryConfig;
use record::{
    Cause, INCIDENTS_PREFIX, IncidentKind, OpenIncidents, RECOVERIES_PREFIX, Recovery,
    SAMPLES_PREFIX, SECS_PER_DAY, STDERR_DIR, Sample, SharedOpenIncidents, unix_now, until_unix,
};
use recording::{RecordingCounts, RecordingRow};
use schedule::RecoveryWindow;
use status::SampleHistory;
use supervisor::{PipelineState, SharedState, Supervisor, UnrecoveredRun};

const NANOS_PER_MILLI: f64 = 1_000_000.0;

pub async fn run(config_path: &Path) -> Result<()> {
    let g2g_commit = std::env::var("G2G_COMMIT")
        .context("G2G_COMMIT must name the g2g commit g2g-launch was built from")?;
    ensure!(!g2g_commit.is_empty(), "G2G_COMMIT is empty");
    let all_rows = Arc::new(CanaryConfig::load(config_path)?);
    let started = unix_now();
    let active_group = all_rows.active_group(started);
    let config = Arc::new(all_rows.active_at(started));
    let stderr_dir = config.log_dir.join(STDERR_DIR);
    std::fs::create_dir_all(&stderr_dir)
        .with_context(|| format!("create {}", stderr_dir.display()))?;
    let states = config
        .pipelines
        .iter()
        .map(|pipeline| {
            let state = PipelineState::new(FrameChecks::new(pipeline)?);
            Ok(Arc::new(Mutex::new(state)))
        })
        .collect::<Result<Vec<SharedState>>>()?;
    let mut open_incidents = OpenIncidents::load(&config.log_dir)?;
    open_incidents.close_stopped(&config.pipelines, started)?;
    let open_incidents = Arc::new(Mutex::new(open_incidents));
    let mut unrecovered = Vec::with_capacity(states.len());
    let mut supervisors: FuturesUnordered<_> = states
        .iter()
        .enumerate()
        .map(|(index, state)| {
            let supervisor = Supervisor::new(
                &config,
                index,
                Arc::clone(state),
                Arc::clone(&open_incidents),
            );
            let (sender, receiver) = unbounded_channel();
            unrecovered.push(sender);
            tokio::spawn(supervisor.run(receiver))
        })
        .collect();
    let fault_schedule = schedule::fault_schedule();
    let recording_rows = config
        .pipelines
        .iter()
        .map(|pipeline| {
            RecordingRow::new(
                pipeline,
                config.recordings_dir.as_deref(),
                &config.log_dir,
                &fault_schedule,
                started,
            )
        })
        .collect::<Result<Vec<_>>>()?;
    let status_requests = Arc::new(Notify::new());
    let mut status_writer = tokio::spawn(write_status_on_request(
        all_rows,
        Arc::clone(&open_incidents),
        g2g_commit,
        Arc::clone(&status_requests),
    ));
    let mut sampler = Sampler::new(&config, states, open_incidents, unrecovered, recording_rows);
    let mut ticker = tokio::time::interval(Duration::from_secs(config.sample_secs));
    // the first tick fires at once, with nothing to sample yet
    ticker.tick().await;
    status_requests.notify_one();
    let mut recovery_window = fault_schedule.next_recovery_window(started);
    // the canary started inside this window, after its fault
    if recovery_window.start >= started {
        sampler.judge_next(&recovery_window);
    }
    let shutdown = shutdown_signal();
    tokio::pin!(shutdown);
    // systemd restarts the canary, which then runs the next group
    let group_ends = async {
        match active_group {
            Some(active) => tokio::time::sleep(until_unix(active.until, SystemTime::now())).await,
            None => std::future::pending().await,
        }
    };
    tokio::pin!(group_ends);
    loop {
        let until_judged = until_unix(recovery_window.end, SystemTime::now());
        tokio::select! {
            _ = ticker.tick() => {
                let recordings = sampler.check_recordings().await?;
                sampler.sample(&recordings)?;
                status_requests.notify_one();
            }
            _ = tokio::time::sleep(until_judged) => {
                if recovery_window.start >= started {
                    sampler.judge_recovery(&recovery_window)?;
                }
                recovery_window = fault_schedule.next_recovery_window(recovery_window.end);
                sampler.judge_next(&recovery_window);
            }
            written = &mut status_writer => {
                match written {
                    Ok(Err(e)) => return Err(e),
                    Err(e) => bail!("status writer panicked: {e}"),
                    Ok(Ok(())) => bail!("status writer stopped"),
                }
            }
            ended = supervisors.next() => {
                match ended {
                    Some(Ok(Err(e))) => return Err(e),
                    Some(Err(e)) => bail!("pipeline supervisor panicked: {e}"),
                    _ => bail!("pipeline supervisor stopped"),
                }
            }
            signal = &mut shutdown => return signal,
            () = &mut group_ends => return Ok(()),
        }
    }
}

// reading a month of logs takes seconds, which the sampler loop does not wait for
async fn write_status_on_request(
    config: Arc<CanaryConfig>,
    open_incidents: SharedOpenIncidents,
    g2g_commit: String,
    requests: Arc<Notify>,
) -> Result<()> {
    let g2g_commit = Arc::new(g2g_commit);
    let mut closed_days = BTreeMap::new();
    loop {
        requests.notified().await;
        let (config, open_incidents, g2g_commit) = (
            Arc::clone(&config),
            Arc::clone(&open_incidents),
            Arc::clone(&g2g_commit),
        );
        let written;
        (written, closed_days) = tokio::task::spawn_blocking(move || {
            let written = write_status(&config, &mut closed_days, &open_incidents, &g2g_commit);
            (written, closed_days)
        })
        .await
        .context("status writer panicked")?;
        written?;
    }
}

fn write_status(
    config: &CanaryConfig,
    closed_days: &mut BTreeMap<u64, SampleHistory>,
    open_incidents: &SharedOpenIncidents,
    g2g_commit: &str,
) -> Result<()> {
    let now = unix_now();
    let since = now.saturating_sub(status::HISTORY_DAYS * SECS_PER_DAY);
    let first_day = since / SECS_PER_DAY;
    // samples stamped just before midnight can reach yesterday's file after it
    let yesterday = now / SECS_PER_DAY - 1;
    closed_days.retain(|&day, _| day >= first_day);
    for day in first_day..yesterday {
        if let btree_map::Entry::Vacant(slot) = closed_days.entry(day) {
            let start = day * SECS_PER_DAY;
            let samples: Vec<Sample> =
                record::read_days(&config.log_dir, SAMPLES_PREFIX, start, start)?;
            slot.insert(samples.into_iter().collect());
        }
    }
    let recent_samples: Vec<Sample> = record::read_days(
        &config.log_dir,
        SAMPLES_PREFIX,
        yesterday * SECS_PER_DAY,
        now,
    )?;
    let recent: SampleHistory = recent_samples.into_iter().collect();
    let histories: Vec<&SampleHistory> = closed_days.values().chain([&recent]).collect();
    let mut incidents: Vec<record::Incident> =
        record::read_days(&config.log_dir, INCIDENTS_PREFIX, since, now)?;
    incidents.extend_from_slice(open_incidents.lock().expect("open incidents lock").all());
    let week_ago = now.saturating_sub(status::WEEK_DAYS * SECS_PER_DAY);
    let recoveries: Vec<Recovery> =
        record::read_days(&config.log_dir, RECOVERIES_PREFIX, week_ago, now)?;
    let summary = status::summarize(config, &histories, &incidents, &recoveries, g2g_commit, now);
    status::write_status(&config.status_dir, &summary)
}

#[cfg(unix)]
async fn shutdown_signal() -> Result<()> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut terminate = signal(SignalKind::terminate()).context("install SIGTERM handler")?;
    tokio::select! {
        _ = tokio::signal::ctrl_c() => {}
        _ = terminate.recv() => {}
    }
    Ok(())
}

#[cfg(not(unix))]
async fn shutdown_signal() -> Result<()> {
    tokio::signal::ctrl_c().await.context("wait for ctrl-c")
}

#[derive(Debug)]
struct Sampler<'a> {
    config: &'a CanaryConfig,
    states: Vec<SharedState>,
    open_incidents: SharedOpenIncidents,
    // frames_total of each pipeline at the previous sample
    sampled_frames: Vec<u64>,
    rss_windows: Vec<RssWindow>,
    sampled_at: Instant,
    // to each pipeline's supervisor
    unrecovered: Vec<UnboundedSender<UnrecoveredRun>>,
    // none for a row that does not record
    recording_rows: Vec<Option<RecordingRow>>,
}

impl<'a> Sampler<'a> {
    fn new(
        config: &'a CanaryConfig,
        states: Vec<SharedState>,
        open_incidents: SharedOpenIncidents,
        unrecovered: Vec<UnboundedSender<UnrecoveredRun>>,
        recording_rows: Vec<Option<RecordingRow>>,
    ) -> Self {
        Sampler {
            config,
            sampled_frames: vec![0; states.len()],
            rss_windows: states.iter().map(|_| RssWindow::default()).collect(),
            states,
            open_incidents,
            sampled_at: Instant::now(),
            unrecovered,
            recording_rows,
        }
    }

    // checks each recording row's closed files, a recording incident tracks every verdict in order
    async fn check_recordings(&mut self) -> Result<Vec<Option<RecordingCounts>>> {
        let now = unix_now();
        let mut counts = Vec::with_capacity(self.recording_rows.len());
        for (pipeline, row) in self.config.pipelines.iter().zip(&mut self.recording_rows) {
            let Some(row) = row else {
                counts.push(None);
                continue;
            };
            let checked = row.check_closed_files(now).await?;
            let mut open_incidents = self.open_incidents.lock().expect("open incidents lock");
            for file in &checked {
                let failure = file.failure.clone().map(|failure| Cause::Recording {
                    file: Some(file.file.clone()),
                    failure,
                });
                let passed = failure.is_none();
                open_incidents.track(pipeline, IncidentKind::Recording, failure, passed, now)?;
            }
            let idle = row.idle_failure(now).map(|failure| Cause::Recording {
                file: None,
                failure,
            });
            if idle.is_some() {
                open_incidents.track(pipeline, IncidentKind::Recording, idle, false, now)?;
            }
            counts.push(Some(RecordingCounts {
                checked: checked.len() as u64,
                failed: checked.iter().filter(|file| file.failure.is_some()).count() as u64,
            }));
        }
        Ok(counts)
    }

    fn sample(&mut self, recordings: &[Option<RecordingCounts>]) -> Result<()> {
        let now = unix_now();
        let elapsed = self.sampled_at.elapsed().as_secs_f64();
        self.sampled_at = Instant::now();
        for (index, pipeline) in self.config.pipelines.iter().enumerate() {
            let sample = {
                let mut state = self.states[index].lock().expect("pipeline state lock");
                let frames = state.frames_total - self.sampled_frames[index];
                self.sampled_frames[index] = state.frames_total;
                let rss_kb = state.pid.and_then(|pid| read_proc_status_kb(pid, "VmRSS:"));
                let rss_growth_kib_per_hour = state
                    .pid
                    .zip(rss_kb)
                    .and_then(|(pid, kb)| self.rss_windows[index].push(pid, now, kb));
                let frame_sample = state.checks.take_sample();
                Sample {
                    ts: now,
                    pipeline: pipeline.id.clone(),
                    tier: pipeline.tier,
                    alive: state.pid.is_some(),
                    frames,
                    fps: frames as f64 / elapsed,
                    decode_latency_ms: state
                        .decode_latency_ns
                        .map(|ns| ns as f64 / NANOS_PER_MILLI),
                    rss_kb,
                    restarts: state.restarts,
                    last_error: state.last_error.clone(),
                    content: frame_sample.content,
                    timestamps: frame_sample.timestamps,
                    av_drift_ms: frame_sample.av_drift_ms,
                    rss_growth_kib_per_hour,
                    recording: recordings[index],
                }
            };
            record::append(&self.config.log_dir, SAMPLES_PREFIX, now, &sample)?;
            self.judge(pipeline, &sample)?;
        }
        Ok(())
    }

    // opens, extends or closes the incidents a sample's checks decide
    fn judge(&self, pipeline: &config::PipelineConfig, sample: &Sample) -> Result<()> {
        let mut open_incidents = self.open_incidents.lock().expect("open incidents lock");
        let content = sample.content;
        open_incidents.track(
            pipeline,
            IncidentKind::Content,
            content
                .filter(|counts| counts.faults(pipeline.tier) > 0)
                .map(|counts| Cause::Content {
                    mismatched: counts.mismatched,
                    skipped: counts.skipped,
                }),
            content.is_some_and(|counts| counts.matched > 0 && counts.faults(pipeline.tier) == 0),
            sample.ts,
        )?;
        let timestamps = sample.timestamps;
        open_incidents.track(
            pipeline,
            IncidentKind::Timestamps,
            timestamps
                .filter(|counts| counts.faults(pipeline.tier) > 0)
                .map(|counts| Cause::Timestamps {
                    backward: counts.backward,
                    forward_jumps: counts.forward_jumps,
                }),
            timestamps.is_some_and(|counts| counts.faults(pipeline.tier) == 0),
            sample.ts,
        )?;
        let growth = sample.rss_growth_kib_per_hour;
        open_incidents.track(
            pipeline,
            IncidentKind::MemoryGrowth,
            growth
                .filter(|&kib_per_hour| kib_per_hour > MEMORY_GROWTH_LIMIT_KIB_PER_HOUR)
                .map(|kib_per_hour| Cause::MemoryGrowth { kib_per_hour }),
            growth.is_some_and(|kib_per_hour| kib_per_hour <= MEMORY_GROWTH_LIMIT_KIB_PER_HOUR),
            sample.ts,
        )
    }

    // each faulted row settles `window` at its end, so judging it late changes nothing
    fn judge_next(&self, window: &RecoveryWindow) {
        for (pipeline, state) in self.config.pipelines.iter().zip(&self.states) {
            if pipeline.judges_recovery() {
                state
                    .lock()
                    .expect("pipeline state lock")
                    .checks
                    .judge_next(window.start as f64, window.end as f64);
            }
        }
    }

    // records how each faulted row came back from the fault before `window`, and has a run that never did restarted
    // along with the publishers it checks
    fn judge_recovery(&self, window: &RecoveryWindow) -> Result<()> {
        for (index, pipeline) in self.config.pipelines.iter().enumerate() {
            if !pipeline.judges_recovery() {
                continue;
            }
            let recovery = self.states[index]
                .lock()
                .expect("pipeline state lock")
                .checks
                .take_recovery(window.start as f64, window.end as f64);
            let record = Recovery {
                pipeline: pipeline.id.clone(),
                fault: window.fault.name.to_string(),
                fault_end: window.start,
                window_end: window.end,
                recovery_secs: recovery.recovery_secs,
                av_drift_ms: recovery.av_drift_ms,
            };
            record::append(&self.config.log_dir, RECOVERIES_PREFIX, window.end, &record)?;
            let judged = std::iter::once(index).chain(self.config.publishers_checked_by(pipeline));
            if recovery.recovery_secs.is_some() {
                let mut open_incidents = self.open_incidents.lock().expect("open incidents lock");
                for judged_index in judged {
                    let id = &self.config.pipelines[judged_index].id;
                    open_incidents.close(id, IncidentKind::NoRecovery, window.end)?;
                }
                continue;
            }
            for judged_index in judged {
                self.kill_unrecovered(judged_index, &record.fault)?;
            }
        }
        Ok(())
    }

    fn kill_unrecovered(&self, index: usize, fault: &str) -> Result<()> {
        let pid = self.states[index].lock().expect("pipeline state lock").pid;
        // a row with no run is already down, and its supervisor opened that incident
        let Some(pid) = pid else {
            return Ok(());
        };
        self.unrecovered[index]
            .send(UnrecoveredRun {
                pid,
                fault: fault.to_string(),
            })
            .map_err(|_| {
                anyhow!(
                    "pipeline '{}' supervisor stopped",
                    self.config.pipelines[index].id
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use schedule::{Fault, FaultKind};

    #[test]
    fn a_reader_that_did_not_recover_restarts_with_the_publisher_it_checks() {
        let dir =
            std::env::temp_dir().join(format!("calliope-canary-judge-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hashes = dir.join("moving-bar.txt");
        std::fs::write(&hashes, "0:00:00.000000000 00ff\n").unwrap();
        let config: CanaryConfig = toml::from_str(&format!(
            r#"
            log-dir = '{dir}'
            status-dir = '{dir}/status'
            [[pipeline]]
            id = "publish"
            tier = "faulted"
            launch = "videotestsrc ! x264enc ! mpegtsmux ! srtsink"
            checked-by = "read"
            [[pipeline]]
            id = "read"
            tier = "faulted"
            launch = "rtspsrc ! h264parse ! avdec_h264 ! checksumsink name=video"
            video-sink = "video"
            expect-hashes = '{hashes}'
            "#,
            dir = dir.display(),
            hashes = hashes.display(),
        ))
        .unwrap();
        let pids = [41, 42];
        let states: Vec<SharedState> = config
            .pipelines
            .iter()
            .zip(pids)
            .map(|(pipeline, pid)| {
                let mut state = PipelineState::new(FrameChecks::new(pipeline).unwrap());
                state.pid = Some(pid);
                Arc::new(Mutex::new(state))
            })
            .collect();
        let (senders, mut receivers): (Vec<_>, Vec<_>) =
            config.pipelines.iter().map(|_| unbounded_channel()).unzip();
        let open_incidents = Arc::new(Mutex::new(OpenIncidents::load(&dir).unwrap()));
        let recording_rows = config.pipelines.iter().map(|_| None).collect();
        let sampler = Sampler::new(&config, states, open_incidents, senders, recording_rows);
        let window = RecoveryWindow {
            fault: Fault {
                kind: FaultKind::Netem,
                name: "a long link outage",
            },
            start: 1_000,
            end: 1_060,
        };

        sampler.judge_recovery(&window).unwrap();

        for (receiver, pid) in receivers.iter_mut().zip(pids) {
            let run = receiver.try_recv().expect("both rows are restarted");
            assert_eq!(run.pid, pid);
            assert_eq!(run.fault, window.fault.name);
        }
        let recoveries: Vec<Recovery> =
            record::read_days(&dir, RECOVERIES_PREFIX, 0, window.end).unwrap();
        assert_eq!(recoveries.len(), 1, "only the reader records a recovery");
        assert_eq!(recoveries[0].pipeline, "read");
        assert_eq!(recoveries[0].recovery_secs, None);
    }
}
