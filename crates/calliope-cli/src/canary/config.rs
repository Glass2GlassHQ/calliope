use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::record::SECS_PER_HOUR;
use super::recording;

const DEFAULT_SAMPLE_SECS: u64 = 60;
const DEFAULT_STALL_SECS: u64 = 30;
const DEFAULT_OBSERVE_BASE_PORT: u16 = 18700;
const DEFAULT_BACKOFF_MIN_SECS: u64 = 1;
const DEFAULT_BACKOFF_MAX_SECS: u64 = 300;
const DEFAULT_HEALTHY_RUN_SECS: u64 = 600;
const DEFAULT_STARTUP_GRACE_SECS: u64 = 120;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CanaryConfig {
    pub log_dir: PathBuf,
    pub status_dir: PathBuf,
    // default: CALLIOPE_G2G_LAUNCH, then g2g-launch on PATH
    pub g2g_launch: Option<String>,
    #[serde(default = "default_sample_secs")]
    pub sample_secs: u64,
    // a run that decodes no frame for this long is killed
    #[serde(default = "default_stall_secs")]
    pub stall_secs: u64,
    // pipeline n serves its telemetry on this port + n
    #[serde(default = "default_observe_base_port")]
    pub observe_base_port: u16,
    #[serde(default = "default_backoff_min_secs")]
    pub backoff_min_secs: u64,
    #[serde(default = "default_backoff_max_secs")]
    pub backoff_max_secs: u64,
    // a run that lasted this long resets the restart backoff
    #[serde(default = "default_healthy_run_secs")]
    pub healthy_run_secs: u64,
    // failures this soon after the canary starts, or after an `ends` row ends, open no incident
    #[serde(default = "default_startup_grace_secs")]
    pub startup_grace_secs: u64,
    // relative to the working directory, a recording row writes its files under <recordings-dir>/<id>
    pub recordings_dir: Option<PathBuf>,
    // runs one group of rows at a time, each row then names its group
    pub rotation: Option<Rotation>,
    #[serde(rename = "pipeline")]
    pub pipelines: Vec<PipelineConfig>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Rotation {
    pub hours_per_group: u64,
    pub change_hour_utc: u64,
}

impl Rotation {
    fn slot_secs(&self) -> u64 {
        self.hours_per_group * SECS_PER_HOUR
    }

    fn slot(&self, now: u64) -> u64 {
        now.saturating_sub(self.change_hour_utc * SECS_PER_HOUR) / self.slot_secs()
    }

    fn slot_start(&self, slot: u64) -> u64 {
        slot * self.slot_secs() + self.change_hour_utc * SECS_PER_HOUR
    }
}

// the group running at `now` and when it stops
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ActiveGroup {
    pub group: u64,
    pub until: u64,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct PipelineConfig {
    pub id: String,
    pub tier: Tier,
    // the g2g-launch pipeline description, or the scenario name when `program` is set
    pub launch: String,
    // runs in place of g2g-launch, taking the same arguments with `launch` as the last
    pub program: Option<PathBuf>,
    // a clean exit after decoding is the end the stream has by design and opens no incident
    #[serde(default)]
    pub ends: bool,
    // shown beside the launch line on the status page
    pub note: Option<String>,
    // the `name=` of the checksumsink ending the video branch
    pub video_sink: Option<String>,
    // the `name=` of the checksumsink ending the audio branch, for a/v drift
    pub audio_sink: Option<String>,
    // the video sink's digests of the looped clip, one checksumsink line per frame
    pub expect_hashes: Option<ExpectHashes>,
    // the launch line's splitmuxsink starts a new file this often, see recording::launch_line
    pub recording_segment_secs: Option<u64>,
    // the faulted row that reads back what this row publishes and checks its content
    pub checked_by: Option<String>,
    // with [rotation], the group of rows this row runs in
    pub group: Option<u64>,
}

impl PipelineConfig {
    // a faulted publisher's recovery shows in the row that checks it
    pub fn judges_recovery(&self) -> bool {
        self.tier == Tier::Faulted && self.checked_by.is_none()
    }
}

// one table, or one per variant of an abr stream with a frame matching in any of them
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum ExpectHashes {
    Table(PathBuf),
    VariantTables(Vec<PathBuf>),
}

impl ExpectHashes {
    pub fn paths(&self) -> &[PathBuf] {
        match self {
            ExpectHashes::Table(path) => std::slice::from_ref(path),
            ExpectHashes::VariantTables(paths) => paths,
        }
    }
}

// self-hosted streams separate a g2g failure from the internet failing
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tier {
    SelfHosted,
    Public,
    // self-hosted streams pushed through injected network faults
    Faulted,
}

impl Tier {
    pub const ALL: [Tier; 3] = [Tier::SelfHosted, Tier::Public, Tier::Faulted];

    pub fn label(self) -> &'static str {
        match self {
            Tier::SelfHosted => "self-hosted",
            Tier::Public => "public",
            Tier::Faulted => "faulted",
        }
    }
}

fn default_sample_secs() -> u64 {
    DEFAULT_SAMPLE_SECS
}
fn default_stall_secs() -> u64 {
    DEFAULT_STALL_SECS
}
fn default_observe_base_port() -> u16 {
    DEFAULT_OBSERVE_BASE_PORT
}
fn default_backoff_min_secs() -> u64 {
    DEFAULT_BACKOFF_MIN_SECS
}
fn default_backoff_max_secs() -> u64 {
    DEFAULT_BACKOFF_MAX_SECS
}
fn default_healthy_run_secs() -> u64 {
    DEFAULT_HEALTHY_RUN_SECS
}
fn default_startup_grace_secs() -> u64 {
    DEFAULT_STARTUP_GRACE_SECS
}

impl CanaryConfig {
    pub fn load(path: &Path) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let config: CanaryConfig =
            toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.pipelines.is_empty(), "no [[pipeline]] configured");
        ensure!(self.sample_secs > 0, "sample-secs must be positive");
        ensure!(self.stall_secs > 0, "stall-secs must be positive");
        ensure!(
            self.backoff_min_secs > 0 && self.backoff_min_secs <= self.backoff_max_secs,
            "need 0 < backoff-min-secs <= backoff-max-secs"
        );
        let mut seen = HashSet::new();
        for pipeline in &self.pipelines {
            // the id names incident and stderr files
            let file_safe = !pipeline.id.is_empty()
                && pipeline
                    .id
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
            if !file_safe {
                bail!("pipeline id '{}' must be [A-Za-z0-9_-]+", pipeline.id);
            }
            ensure!(
                seen.insert(&pipeline.id),
                "duplicate pipeline id '{}'",
                pipeline.id
            );
            let checks_without_video_sink = pipeline.video_sink.is_none()
                && (pipeline.expect_hashes.is_some() || pipeline.audio_sink.is_some());
            ensure!(
                !checks_without_video_sink,
                "pipeline '{}': expect-hashes and audio-sink need video-sink",
                pipeline.id
            );
            ensure!(
                pipeline.video_sink.is_none() || pipeline.video_sink != pipeline.audio_sink,
                "pipeline '{}': video-sink and audio-sink name the same sink",
                pipeline.id
            );
            ensure!(
                pipeline
                    .expect_hashes
                    .as_ref()
                    .is_none_or(|tables| !tables.paths().is_empty()),
                "pipeline '{}': expect-hashes lists no table",
                pipeline.id
            );
            let recovery_checked =
                pipeline.video_sink.is_some() && pipeline.expect_hashes.is_some();
            ensure!(
                !pipeline.judges_recovery() || recovery_checked,
                "pipeline '{}': a faulted row needs video-sink and expect-hashes for its recovery check, \
                 or checked-by naming the row that checks it",
                pipeline.id
            );
            recording::validate(pipeline, self.recordings_dir.as_deref())
                .with_context(|| format!("pipeline '{}'", pipeline.id))?;
            if let Some(reader) = &pipeline.checked_by {
                self.validate_checked_by(pipeline, reader)?;
            }
            if let Some(program) = &pipeline.program {
                ensure!(
                    program.is_file(),
                    "pipeline '{}': program {} is not a file",
                    pipeline.id,
                    program.display()
                );
            }
        }
        self.validate_rotation()?;
        let last_port = usize::from(self.observe_base_port) + self.pipelines.len() - 1;
        ensure!(
            last_port <= usize::from(u16::MAX),
            "observe-base-port leaves no room for {} pipelines",
            self.pipelines.len()
        );
        Ok(())
    }

    fn validate_rotation(&self) -> Result<()> {
        let Some(rotation) = &self.rotation else {
            ensure!(
                self.pipelines
                    .iter()
                    .all(|pipeline| pipeline.group.is_none()),
                "group needs [rotation]"
            );
            return Ok(());
        };
        ensure!(
            rotation.hours_per_group > 0,
            "hours-per-group must be positive"
        );
        ensure!(
            rotation.change_hour_utc < 24,
            "change-hour-utc must be 0 to 23"
        );
        for pipeline in &self.pipelines {
            ensure!(
                pipeline.group.is_some(),
                "pipeline '{}': [rotation] needs a group on every row",
                pipeline.id
            );
        }
        for group in 0..self.group_count() {
            ensure!(
                self.pipelines
                    .iter()
                    .any(|pipeline| pipeline.group == Some(group)),
                "group {group} has no rows, groups must run from 0 without gaps"
            );
        }
        for publisher in &self.pipelines {
            let reader = self
                .pipelines
                .iter()
                .find(|reader| publisher.checked_by.as_ref() == Some(&reader.id));
            ensure!(
                reader.is_none_or(|reader| reader.group == publisher.group),
                "pipeline '{}': checked-by row is in another group",
                publisher.id
            );
        }
        Ok(())
    }

    fn group_count(&self) -> u64 {
        self.pipelines
            .iter()
            .filter_map(|pipeline| pipeline.group)
            .max()
            .map_or(0, |last| last + 1)
    }

    pub fn active_group(&self, now: u64) -> Option<ActiveGroup> {
        let rotation = self.rotation.as_ref()?;
        let slot = rotation.slot(now);
        Some(ActiveGroup {
            group: slot % self.group_count(),
            until: rotation.slot_start(slot + 1),
        })
    }

    // the rows that run at `now`, all of them without [rotation]
    pub fn active_at(&self, now: u64) -> CanaryConfig {
        let active = self.active_group(now);
        let mut config = self.clone();
        config
            .pipelines
            .retain(|pipeline| active.is_none_or(|active| pipeline.group == Some(active.group)));
        config
    }

    // when an idle row's group next starts, None for a row that is running
    pub fn next_start(&self, pipeline: &PipelineConfig, now: u64) -> Option<u64> {
        let rotation = self.rotation.as_ref()?;
        let group = pipeline.group?;
        let slot = rotation.slot(now);
        let slots_until =
            (group + self.group_count() - slot % self.group_count()) % self.group_count();
        (slots_until > 0).then(|| rotation.slot_start(slot + slots_until))
    }

    fn validate_checked_by(&self, publisher: &PipelineConfig, reader: &str) -> Result<()> {
        ensure!(
            publisher.tier == Tier::Faulted && publisher.video_sink.is_none(),
            "pipeline '{}': checked-by is for a faulted row without frame checks of its own",
            publisher.id
        );
        let Some(reader) = self.pipelines.iter().find(|pipeline| pipeline.id == reader) else {
            bail!(
                "pipeline '{}': checked-by names no pipeline '{reader}'",
                publisher.id
            );
        };
        ensure!(
            reader.judges_recovery() && reader.expect_hashes.is_some(),
            "pipeline '{}': checked-by row '{}' must be a faulted row with expect-hashes",
            publisher.id,
            reader.id
        );
        Ok(())
    }

    // the rows whose content `reader` checks
    pub fn publishers_checked_by<'a>(
        &'a self,
        reader: &'a PipelineConfig,
    ) -> impl Iterator<Item = usize> + 'a {
        self.pipelines
            .iter()
            .enumerate()
            .filter(move |(_, pipeline)| pipeline.checked_by.as_ref() == Some(&reader.id))
            .map(|(index, _)| index)
    }

    pub fn observe_port(&self, index: usize) -> u16 {
        // validate() bounds base + index to u16
        self.observe_base_port + index as u16
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<CanaryConfig> {
        let config: CanaryConfig = toml::from_str(text)?;
        config.validate()?;
        Ok(config)
    }

    const TWO_PIPELINES: &str = r#"
        log-dir = "log"
        status-dir = "status"
        stall-secs = 20
        [[pipeline]]
        id = "baseline-rtsp"
        tier = "self-hosted"
        launch = "rtspsrc location=rtsp://127.0.0.1:8554/baseline ! decodebin ! fakesink"
        [[pipeline]]
        id = "mux-vod"
        tier = "public"
        launch = "hlssrc location=https://example.invalid/x.m3u8 ! decodebin ! fakesink"
        ends = true
    "#;

    #[test]
    fn parses_tiers_defaults_and_ports() {
        let config = parse(TWO_PIPELINES).unwrap();
        assert_eq!(config.stall_secs, 20);
        assert_eq!(config.sample_secs, DEFAULT_SAMPLE_SECS);
        assert_eq!(config.pipelines[0].tier, Tier::SelfHosted);
        assert!(config.pipelines[1].ends);
        assert_eq!(config.observe_port(1), DEFAULT_OBSERVE_BASE_PORT + 1);
    }

    #[test]
    fn parses_frame_checks_and_the_faulted_tier() {
        let checked = TWO_PIPELINES.replace("tier = \"public\"", "tier = \"faulted\"").replace(
            "ends = true",
            "ends = true\nvideo-sink = \"video\"\naudio-sink = \"audio\"\nexpect-hashes = \"/etc/canary/hashes/mux.txt\"",
        );
        let config = parse(&checked).unwrap();
        let pipeline = &config.pipelines[1];
        assert_eq!(pipeline.tier, Tier::Faulted);
        assert_eq!(pipeline.video_sink.as_deref(), Some("video"));
        assert_eq!(pipeline.audio_sink.as_deref(), Some("audio"));
        assert_eq!(
            pipeline.expect_hashes.as_ref().map(ExpectHashes::paths),
            Some([PathBuf::from("/etc/canary/hashes/mux.txt")].as_slice())
        );
        let no_video_sink = checked.replace("video-sink = \"video\"\n", "");
        assert!(parse(&no_video_sink).is_err());
        let no_hashes = checked.replace("expect-hashes = \"/etc/canary/hashes/mux.txt\"", "");
        assert!(
            parse(&no_hashes).is_err(),
            "a faulted row without a content check has no recovery check"
        );
    }

    const FAULTED_PUBLISHER: &str = r#"
        log-dir = "log"
        status-dir = "status"
        [[pipeline]]
        id = "egress-faulted-srt-publish"
        tier = "faulted"
        launch = "videotestsrc ! x264enc ! mpegtsmux ! srtsink port=19891"
        checked-by = "egress-faulted-srt-read"
        [[pipeline]]
        id = "egress-faulted-srt-read"
        tier = "faulted"
        launch = "rtspsrc location=rtsp://127.0.0.1:18554/egress-faulted-srt ! h264parse ! avdec_h264 ! checksumsink name=video"
        video-sink = "video"
        expect-hashes = "/etc/canary/hashes/moving-bar.txt"
    "#;

    #[test]
    fn a_faulted_publisher_names_the_faulted_row_that_checks_it() {
        let config = parse(FAULTED_PUBLISHER).unwrap();
        let (publisher, reader) = (&config.pipelines[0], &config.pipelines[1]);
        assert!(!publisher.judges_recovery());
        assert!(reader.judges_recovery());
        assert_eq!(
            config.publishers_checked_by(reader).collect::<Vec<_>>(),
            [0]
        );
        let unchecked = FAULTED_PUBLISHER.replace("checked-by = \"egress-faulted-srt-read\"\n", "");
        assert!(
            parse(&unchecked).is_err(),
            "a faulted row needs a content check"
        );
        let missing = FAULTED_PUBLISHER.replace(
            "checked-by = \"egress-faulted-srt-read\"",
            "checked-by = \"egress-faulted-rtmp-read\"",
        );
        assert!(parse(&missing).is_err(), "checked-by names no row");
        let unhashed =
            FAULTED_PUBLISHER.replace("expect-hashes = \"/etc/canary/hashes/moving-bar.txt\"", "");
        assert!(
            parse(&unhashed).is_err(),
            "the checking row has no content check"
        );
        let clean_reader = FAULTED_PUBLISHER.replacen(
            "tier = \"faulted\"\n        launch = \"rtspsrc",
            "tier = \"self-hosted\"\n        launch = \"rtspsrc",
            1,
        );
        assert_ne!(clean_reader, FAULTED_PUBLISHER);
        assert!(
            parse(&clean_reader).is_err(),
            "the checking row is not faulted"
        );
        let clean_publisher =
            FAULTED_PUBLISHER.replacen("tier = \"faulted\"", "tier = \"self-hosted\"", 1);
        assert!(
            parse(&clean_publisher).is_err(),
            "checked-by on a row that is not faulted"
        );
    }

    #[test]
    fn expect_hashes_takes_a_list_of_variant_tables() {
        let variants = TWO_PIPELINES.replace(
            "ends = true",
            "ends = true\nvideo-sink = \"video\"\nexpect-hashes = [\"/hashes/high.txt\", \"/hashes/low.txt\"]",
        );
        let config = parse(&variants).unwrap();
        assert_eq!(
            config.pipelines[1]
                .expect_hashes
                .as_ref()
                .map(ExpectHashes::paths),
            Some(
                [
                    PathBuf::from("/hashes/high.txt"),
                    PathBuf::from("/hashes/low.txt")
                ]
                .as_slice()
            )
        );
        let empty = variants.replace("[\"/hashes/high.txt\", \"/hashes/low.txt\"]", "[]");
        assert!(parse(&empty).is_err());
    }

    #[test]
    fn a_program_row_needs_its_program_on_disk() {
        let program = std::env::current_exe().unwrap();
        let with_program = TWO_PIPELINES.replace(
            "stall-secs = 20",
            "stall-secs = 20\n[[pipeline]]\nid = \"api\"\ntier = \"self-hosted\"\nlaunch = \"rebuild\"\nprogram = 'PROGRAM'",
        );
        let config = parse(&with_program.replace("PROGRAM", &program.to_string_lossy())).unwrap();
        assert_eq!(
            config.pipelines[0].program.as_deref(),
            Some(program.as_path())
        );
        assert!(config.pipelines[1].program.is_none());
        let missing = program.with_file_name("no-such-program");
        assert!(parse(&with_program.replace("PROGRAM", &missing.to_string_lossy())).is_err());
    }

    const ROTATED: &str = r#"
        log-dir = "log"
        status-dir = "status"
        [rotation]
        hours-per-group = 12
        change-hour-utc = 6
        [[pipeline]]
        id = "baseline-rtsp"
        tier = "self-hosted"
        launch = "rtspsrc location=rtsp://127.0.0.1:8554/baseline ! decodebin ! fakesink"
        group = 0
        [[pipeline]]
        id = "mux-vod"
        tier = "public"
        launch = "hlssrc location=https://example.invalid/x.m3u8 ! decodebin ! fakesink"
        group = 1
    "#;

    #[test]
    fn rotation_runs_each_group_for_its_hours_and_changes_at_the_hour() {
        let config = parse(ROTATED).unwrap();
        // 2024-01-02 18:00 UTC, a slot start
        let change = 1_704_218_400;
        let slot_secs = 12 * SECS_PER_HOUR;
        assert_eq!((change - 6 * SECS_PER_HOUR) % slot_secs, 0);
        let group_at = |now: u64| config.active_group(now).unwrap();
        let first = group_at(change);
        assert_eq!(first.until, change + slot_secs);
        // midnight falls inside the slot, it is not a change
        assert_eq!(group_at(change + 6 * SECS_PER_HOUR), first);
        assert_eq!(group_at(change + slot_secs - 1), first);
        let second = group_at(change + slot_secs);
        assert_ne!(second.group, first.group);
        assert_eq!(group_at(change + 2 * slot_secs).group, first.group);

        let running = config.active_at(change);
        assert_eq!(running.pipelines.len(), 1);
        let idle = config
            .pipelines
            .iter()
            .find(|pipeline| pipeline.group != Some(first.group))
            .unwrap();
        assert_eq!(config.next_start(idle, change), Some(change + slot_secs));
        assert_eq!(config.next_start(&running.pipelines[0], change), None);
    }

    #[test]
    fn deployed_config_runs_two_groups_with_pairs_together() {
        let config: CanaryConfig =
            toml::from_str(include_str!("../../../../deploy/canary/canary.toml")).unwrap();
        config.validate_rotation().unwrap();
        assert_eq!(config.group_count(), 2);
        let rows_in = |group: u64| {
            config
                .pipelines
                .iter()
                .filter(|pipeline| pipeline.group == Some(group))
                .count()
        };
        assert_eq!([rows_in(0), rows_in(1)], [25, 24]);
    }

    #[test]
    fn rotation_needs_a_group_on_every_row_and_no_gaps() {
        assert!(parse(&ROTATED.replacen("group = 1\n", "", 1)).is_err());
        assert!(parse(&ROTATED.replacen("group = 1\n", "group = 2\n", 1)).is_err());
        let group_without_rotation = TWO_PIPELINES.replacen(
            "tier = \"self-hosted\"",
            "tier = \"self-hosted\"\ngroup = 0",
            1,
        );
        assert!(parse(&group_without_rotation).is_err());
        assert!(parse(&ROTATED.replace("change-hour-utc = 6", "change-hour-utc = 24")).is_err());
        let split_pair = FAULTED_PUBLISHER.replace(
            "status-dir = \"status\"",
            "status-dir = \"status\"\n[rotation]\nhours-per-group = 12\nchange-hour-utc = 6",
        );
        let grouped = split_pair
            .replacen(
                "checked-by = \"egress-faulted-srt-read\"",
                "checked-by = \"egress-faulted-srt-read\"\ngroup = 0",
                1,
            )
            .replacen(
                "video-sink = \"video\"",
                "video-sink = \"video\"\ngroup = 0",
                1,
            );
        assert!(parse(&grouped).is_ok());
        assert!(
            parse(&grouped.replacen("group = 0", "group = 1", 1)).is_err(),
            "a publisher in a group without its reader"
        );
    }

    #[test]
    fn rejects_duplicate_and_unsafe_ids() {
        let duplicate = TWO_PIPELINES.replace("mux-vod", "baseline-rtsp");
        assert!(parse(&duplicate).is_err());
        let unsafe_id = TWO_PIPELINES.replace("mux-vod", "../escape");
        assert!(parse(&unsafe_id).is_err());
    }
}
