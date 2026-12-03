use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::net::UdpSocket;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use calliope_core::cot_diff::{self, CotDifference, CotScenario, FlatEvent};
use calliope_core::engine::binary;
use serde::Serialize;

// the driver sits beside the repo's other tools, run as a single-file java program
const DRIVER: &str = "tools/jmisb/CotReference.java";
const G2G_TIMEOUT: Duration = Duration::from_secs(60);
// loopback datagrams sent before g2g-launch exits can still be in the socket after it
const DRAIN_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Debug, Serialize)]
pub struct CotReport {
    pub scenario: String,
    pub reference_events: usize,
    pub g2g_events: usize,
    pub differences: Vec<CotDifference>,
    pub unused_allowances: Vec<String>,
}

impl CotReport {
    pub fn passed(&self) -> bool {
        self.differences.iter().all(|d| d.allowed_because.is_some())
            && self.unused_allowances.is_empty()
    }
}

pub fn run(scenario_path: &Path, workdir: &Path) -> Result<CotReport> {
    let scenario = CotScenario::load(scenario_path)?;
    let classpath = std::env::var("CALLIOPE_JMISB_CLASSPATH")
        .context("CALLIOPE_JMISB_CLASSPATH is unset, run tools/jmisb/fetch.sh")?;
    std::fs::create_dir_all(workdir)?;
    let spec = workdir.join("cases.tsv");
    let klv = workdir.join("cases.klv");
    std::fs::write(&spec, scenario.packet_spec())?;

    jmisb(
        &classpath,
        [OsStr::new("gen"), spec.as_os_str(), klv.as_os_str()],
    )?;
    let reference = parse_lines(&jmisb(
        &classpath,
        [
            OsStr::new("cot"),
            klv.as_os_str(),
            OsStr::new(&scenario.uid),
        ],
    )?)?;

    let xml_files = run_g2g(&scenario, &klv, &workdir.join("g2g"))?;
    let flatten = std::iter::once(OsString::from("flatten"))
        .chain(xml_files.into_iter().map(PathBuf::into_os_string));
    let g2g = parse_lines(&jmisb(&classpath, flatten)?)?;

    let differences = cot_diff::diff(&scenario, &reference, &g2g);
    let unused_allowances = cot_diff::unused_allowances(&scenario, &differences)
        .into_iter()
        .map(|a| format!("{} ({})", a.attribute, a.reason))
        .collect();
    Ok(CotReport {
        scenario: scenario.id,
        reference_events: reference.len(),
        g2g_events: g2g.len(),
        differences,
        unused_allowances,
    })
}

fn jmisb(classpath: &str, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<String> {
    let out = Command::new(binary("CALLIOPE_JAVA", "java"))
        .arg("-cp")
        .arg(classpath)
        .arg(DRIVER)
        .args(args)
        .output()
        .context("java not available")?;
    if !out.status.success() {
        bail!(
            "jmisb driver failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    Ok(String::from_utf8(out.stdout)?)
}

fn parse_lines(text: &str) -> Result<Vec<FlatEvent>> {
    text.lines()
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_str(l).with_context(|| format!("driver line {l}")))
        .collect()
}

// cotsink sends one datagram per event, each saved as its own file for the flattener
fn run_g2g(scenario: &CotScenario, klv: &Path, out_dir: &Path) -> Result<Vec<PathBuf>> {
    std::fs::create_dir_all(out_dir)?;
    let socket = UdpSocket::bind("127.0.0.1:0")?;
    socket.set_read_timeout(Some(DRAIN_TIMEOUT))?;
    let port = socket.local_addr()?.port();
    let mut child = Command::new(calliope_adapter_g2g::g2g_launch_binary())
        .arg("filesrc")
        .arg(format!("location={}", klv.display()))
        .arg("caps=meta/x-klv")
        .arg("!")
        .arg("cotsink")
        .arg("host=127.0.0.1")
        .arg(format!("port={port}"))
        .arg(format!("uid={}", scenario.uid))
        .args(&scenario.g2g_properties)
        .stdout(std::fs::File::create(out_dir.join("stdout.log"))?)
        .stderr(std::fs::File::create(out_dir.join("stderr.log"))?)
        .spawn()
        .context("g2g-launch not available (point CALLIOPE_G2G_LAUNCH at a udp-egress build)")?;
    let started = Instant::now();
    let mut files = Vec::new();
    let mut buf = vec![0u8; 65536];
    let mut exited = None;
    loop {
        match socket.recv(&mut buf) {
            Ok(n) => {
                let path = out_dir.join(format!("event-{:03}.xml", files.len()));
                std::fs::write(&path, &buf[..n])?;
                files.push(path);
                continue;
            }
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) => {}
            Err(e) => return Err(e.into()),
        }
        if exited.is_some() {
            break;
        }
        exited = child.try_wait()?;
        if exited.is_none() && started.elapsed() > G2G_TIMEOUT {
            child.kill()?;
            bail!("g2g-launch did not exit within {G2G_TIMEOUT:?}");
        }
    }
    let status = exited.expect("loop ends after the child exits");
    if !status.success() {
        bail!(
            "g2g-launch failed ({status}), see {}",
            out_dir.join("stderr.log").display()
        );
    }
    Ok(files)
}

pub fn print_summary(report: &CotReport) {
    println!(
        "{}: {} jmisb events, {} g2g events",
        report.scenario, report.reference_events, report.g2g_events
    );
    let mut allowed: BTreeMap<&str, usize> = BTreeMap::new();
    for d in &report.differences {
        if let Some(reason) = &d.allowed_because {
            *allowed.entry(reason).or_default() += 1;
            continue;
        }
        let show = |v: &Option<String>| v.clone().unwrap_or_else(|| "(absent)".into());
        let geoid = match &d.reference_geoid_height {
            Some(h) if d.attribute == "event/point@hae" => format!(" jmisb-geoid={h}"),
            _ => String::new(),
        };
        println!(
            "  DIFFERS {} {:?} {}: jmisb={} g2g={}{geoid}",
            d.case,
            d.event,
            d.attribute,
            show(&d.reference),
            show(&d.g2g)
        );
    }
    for (reason, count) in allowed {
        println!("  allowed x{count}: {reason}");
    }
    for a in &report.unused_allowances {
        println!("  unused allow entry: {a}");
    }
    println!("{}", if report.passed() { "PASS" } else { "FAIL" });
}
