use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

// ST 0601 tag 2, the precision timestamp each case gets unless it sets `timestamp = false`
const TIMESTAMP_TAG: &str = "2";
const FIRST_CASE_TIME_US: u64 = 1_700_000_000_123_456;
const CASE_TIME_STEP_US: u64 = 1_000_000;
// ST 0805 type of the sensor point of interest event, every other type is the platform track
const SPI_TYPE: &str = "b-m-p-s-p-i";
// the reference driver adds the EGM96 geoid height at each of its points under this key
const GEOID_HEIGHT_KEY: &str = "calliope/geoid-height";

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CotScenario {
    pub id: String,
    pub uid: String,
    pub g2g_properties: Vec<String>,
    pub tolerance: BTreeMap<String, f64>,
    #[serde(rename = "case")]
    pub cases: Vec<CotCase>,
    #[serde(rename = "allow", default)]
    pub allowed: Vec<AllowedDifference>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct CotCase {
    pub name: String,
    #[serde(default = "default_true")]
    pub timestamp: bool,
    pub tags: BTreeMap<String, toml::Value>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct AllowedDifference {
    pub attribute: String,
    pub event: Option<EventKind>,
    #[serde(default)]
    pub cases: Vec<String>,
    pub geoid_tolerance: Option<f64>,
    pub reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    Platform,
    Spi,
}

// one CoT event flattened to `element/path@attribute` -> value, `event` alone marks the event exists
pub type FlatEvent = BTreeMap<String, String>;

#[derive(Debug, Clone, Serialize)]
pub struct CotDifference {
    pub case: String,
    pub event: EventKind,
    pub attribute: String,
    pub reference: Option<String>,
    pub g2g: Option<String>,
    pub reference_geoid_height: Option<String>,
    pub allowed_because: Option<String>,
    #[serde(skip)]
    allowed_by: Option<usize>,
}

impl CotScenario {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path)?;
        let scenario: Self =
            toml::from_str(&text).map_err(|e| Error::Parse(format!("{}: {e}", path.display())))?;
        let mut names = BTreeSet::new();
        for case in &scenario.cases {
            if !names.insert(case.name.as_str()) {
                return Err(Error::Parse(format!("duplicate case {}", case.name)));
            }
            if case.tags.contains_key(TIMESTAMP_TAG) {
                return Err(Error::Parse(format!(
                    "case {} sets tag 2, the harness assigns it",
                    case.name
                )));
            }
        }
        Ok(scenario)
    }

    pub fn case_time_us(index: usize) -> u64 {
        FIRST_CASE_TIME_US + index as u64 * CASE_TIME_STEP_US
    }

    // one tab-separated line per case, `name tag=value ...`, the format the jmisb driver's `gen` reads
    pub fn packet_spec(&self) -> String {
        let mut spec = String::new();
        for (index, case) in self.cases.iter().enumerate() {
            spec.push_str(&case.name);
            if case.timestamp {
                spec.push_str(&format!("\t{TIMESTAMP_TAG}={}", Self::case_time_us(index)));
            }
            for (tag, value) in &case.tags {
                let value = match value {
                    toml::Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                spec.push_str(&format!("\t{tag}={value}"));
            }
            spec.push('\n');
        }
        spec
    }
}

pub fn event_kind(event: &FlatEvent) -> EventKind {
    if event.get("event@type").map(String::as_str) == Some(SPI_TYPE) {
        EventKind::Spi
    } else {
        EventKind::Platform
    }
}

// events of one engine keyed by (case, kind); an event whose time matches no case is keyed by its time
fn by_case(
    scenario: &CotScenario,
    events: &[FlatEvent],
) -> BTreeMap<(String, EventKind), FlatEvent> {
    let untimed = scenario
        .cases
        .iter()
        .find(|c| !c.timestamp)
        .map(|c| c.name.clone());
    let mut keyed = BTreeMap::new();
    for event in events {
        let case = match event.get("event@time") {
            Some(time) => case_at(scenario, time).unwrap_or_else(|| format!("time {time}")),
            None => untimed.clone().unwrap_or_else(|| "no time".to_string()),
        };
        keyed.insert((case, event_kind(event)), event.clone());
    }
    keyed
}

// jmisb writes milliseconds, so a case matches any time within its own second
fn case_at(scenario: &CotScenario, time: &str) -> Option<String> {
    let time: u64 = time.parse().ok()?;
    scenario
        .cases
        .iter()
        .enumerate()
        .filter(|(_, c)| c.timestamp)
        .find(|(i, _)| time.abs_diff(CotScenario::case_time_us(*i)) < CASE_TIME_STEP_US / 2)
        .map(|(_, c)| c.name.clone())
}

pub fn diff(
    scenario: &CotScenario,
    reference: &[FlatEvent],
    g2g: &[FlatEvent],
) -> Vec<CotDifference> {
    let reference = by_case(scenario, reference);
    let g2g = by_case(scenario, g2g);
    let keys: BTreeSet<_> = reference.keys().chain(g2g.keys()).cloned().collect();
    let whole_event = String::from("event");
    let mut out = Vec::new();
    for (case, event) in keys {
        let empty = FlatEvent::new();
        let key = (case.clone(), event);
        let (r, g) = (reference.get(&key), g2g.get(&key));
        let attributes: BTreeSet<&String> = match (r, g) {
            (Some(r), Some(g)) => r
                .keys()
                .chain(g.keys())
                .filter(|k| *k != GEOID_HEIGHT_KEY)
                .collect(),
            // a whole missing event is one difference, not one per attribute
            _ => BTreeSet::from([&whole_event]),
        };
        let (r, g) = (r.unwrap_or(&empty), g.unwrap_or(&empty));
        for attribute in attributes {
            let (rv, gv) = (r.get(attribute), g.get(attribute));
            if values_match(scenario, attribute, rv, gv) {
                continue;
            }
            let geoid = r.get(GEOID_HEIGHT_KEY);
            let allowed_by = allowance(scenario, &case, event, attribute, (rv, gv, geoid));
            out.push(CotDifference {
                allowed_because: allowed_by.map(|i| scenario.allowed[i].reason.clone()),
                allowed_by,
                case: case.clone(),
                event,
                attribute: attribute.clone(),
                reference: rv.cloned(),
                g2g: gv.cloned(),
                reference_geoid_height: geoid.cloned(),
            });
        }
    }
    out
}

fn values_match(
    scenario: &CotScenario,
    attribute: &str,
    r: Option<&String>,
    g: Option<&String>,
) -> bool {
    let (Some(r), Some(g)) = (r, g) else {
        return r == g;
    };
    let Some(tolerance) = scenario.tolerance.get(attribute) else {
        return r == g;
    };
    match (r.parse::<f64>(), g.parse::<f64>()) {
        (Ok(r), Ok(g)) => (r - g).abs() <= *tolerance,
        _ => r == g,
    }
}

// an allow entry's attribute is exact, or a prefix when it ends in `*`. An entry with a geoid
// tolerance applies only where g2g minus the reference equals the reference's geoid height.
fn allowance(
    scenario: &CotScenario,
    case: &str,
    event: EventKind,
    attribute: &str,
    (reference, g2g, geoid): (Option<&String>, Option<&String>, Option<&String>),
) -> Option<usize> {
    scenario.allowed.iter().position(|a| {
        let attribute_matches = match a.attribute.strip_suffix('*') {
            Some(prefix) => attribute.starts_with(prefix),
            None => a.attribute == attribute,
        };
        attribute_matches
            && a.event.is_none_or(|e| e == event)
            && (a.cases.is_empty() || a.cases.iter().any(|c| c == case))
            && a.geoid_tolerance.is_none_or(|tolerance| {
                geoid_offset_error(reference, g2g, geoid).is_some_and(|e| e <= tolerance)
            })
    })
}

fn geoid_offset_error(
    reference: Option<&String>,
    g2g: Option<&String>,
    geoid: Option<&String>,
) -> Option<f64> {
    let number = |v: Option<&String>| v?.parse::<f64>().ok();
    Some((number(g2g)? - number(reference)? - number(geoid)?).abs())
}

// allow entries no difference used, so a fixed divergence doesn't leave a stale excuse behind
pub fn unused_allowances<'a>(
    scenario: &'a CotScenario,
    differences: &[CotDifference],
) -> Vec<&'a AllowedDifference> {
    let used: BTreeSet<usize> = differences.iter().filter_map(|d| d.allowed_by).collect();
    scenario
        .allowed
        .iter()
        .enumerate()
        .filter(|(i, _)| !used.contains(i))
        .map(|(_, a)| a)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCENARIO: &str = r#"
id = "t"
uid = "u"
g2g-properties = []
[tolerance]
"event/point@hae" = 0.1
[[case]]
name = "a"
tags = { 13 = 60.1, 3 = "M1" }
[[case]]
name = "b"
tags = {}
[[allow]]
attribute = "event/detail/remarks*"
reason = "g2g only"
[[allow]]
attribute = "event/point@hae"
geoid-tolerance = 1.0
reason = "geoid"
[[allow]]
attribute = "event@how"
event = "platform"
cases = ["b"]
reason = "case b only"
"#;

    fn scenario() -> CotScenario {
        toml::from_str(SCENARIO).unwrap()
    }

    fn event(case: usize, kind_type: &str, extra: &[(&str, &str)]) -> FlatEvent {
        // jmisb truncates the event time to milliseconds
        let time = CotScenario::case_time_us(case) / 1000 * 1000;
        let mut e = FlatEvent::from([
            ("event".to_string(), String::new()),
            ("event@type".to_string(), kind_type.to_string()),
            ("event@time".to_string(), time.to_string()),
        ]);
        for (k, v) in extra {
            e.insert((*k).to_string(), (*v).to_string());
        }
        e
    }

    #[test]
    fn packet_spec_assigns_the_timestamp_and_keeps_strings_bare() {
        let spec = scenario().packet_spec();
        assert_eq!(
            spec.lines().next().unwrap(),
            "a\t2=1700000000123456\t13=60.1\t3=M1"
        );
    }

    #[test]
    fn numbers_within_tolerance_match_and_outside_differ() {
        let s = scenario();
        let r = [event(0, "a-f-A", &[("event/point@hae", "1218.5")])];
        assert!(
            diff(
                &s,
                &r,
                &[event(0, "a-f-A", &[("event/point@hae", "1218.46")])]
            )
            .is_empty()
        );
        let d = diff(
            &s,
            &r,
            &[event(0, "a-f-A", &[("event/point@hae", "1200.0")])],
        );
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].case, "a");
        assert_eq!(d[0].attribute, "event/point@hae");
        assert!(d[0].allowed_because.is_none());
    }

    #[test]
    fn a_missing_event_is_one_difference() {
        let s = scenario();
        let d = diff(&s, &[event(1, SPI_TYPE, &[("event/point@lat", "1")])], &[]);
        assert_eq!(d.len(), 1);
        assert_eq!(
            (d[0].event, d[0].attribute.as_str()),
            (EventKind::Spi, "event")
        );
        assert_eq!(d[0].g2g, None);
    }

    #[test]
    fn allow_entries_filter_by_prefix_event_and_case() {
        let s = scenario();
        let g = |case| {
            event(
                case,
                "a-f-A",
                &[("event@how", "m-g"), ("event/detail/remarks#text", "x")],
            )
        };
        let r = |case| event(case, "a-f-A", &[("event@how", "m-p")]);
        let d = diff(&s, &[r(0), r(1)], &[g(0), g(1)]);
        let allowed = |case: &str, attribute: &str| {
            d.iter()
                .find(|x| x.case == case && x.attribute == attribute)
                .unwrap()
                .allowed_because
                .is_some()
        };
        assert!(allowed("a", "event/detail/remarks#text"));
        assert!(!allowed("a", "event@how"));
        assert!(allowed("b", "event@how"));
        assert_eq!(unused_allowances(&s, &d).len(), 1);
        assert_eq!(unused_allowances(&s, &[]).len(), 3);
    }

    #[test]
    fn a_geoid_allowance_needs_the_offset_to_match_the_reference_geoid() {
        let s = scenario();
        let r = [event(
            0,
            "a-f-A",
            &[("event/point@hae", "1200.0"), (GEOID_HEIGHT_KEY, "18.07")],
        )];
        let corrected = diff(
            &s,
            &r,
            &[event(0, "a-f-A", &[("event/point@hae", "1218.1")])],
        );
        assert_eq!(corrected[0].allowed_because.as_deref(), Some("geoid"));
        let wrong_sign = diff(
            &s,
            &r,
            &[event(0, "a-f-A", &[("event/point@hae", "1181.9")])],
        );
        assert_eq!(wrong_sign[0].allowed_because, None);
    }
}
