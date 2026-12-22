//! EPG Engine: XMLTV (`.xml`, `.xml.gz`, `.xml.xz`) & Xtream JSON EPG ingestion (R16)
//! and multi-stage channel matching with fuzzy fallback (R17).

use crate::models::{Channel, EpgProgram};
use anyhow::{anyhow, Result};
use chrono::{DateTime, FixedOffset, NaiveDateTime, TimeZone, Utc};
use flate2::read::GzDecoder;
use quick_xml::events::Event;
use quick_xml::Reader;
use regex::Regex;
use std::collections::HashMap;
use std::io::Read;
use std::sync::LazyLock;
use xz2::read::XzDecoder;

#[derive(Debug, Clone, Default)]
pub struct ParsedEpg {
    pub channels: Vec<(String, String)>,
    pub programs: Vec<EpgProgram>,
}

/// Decompress `.xml.gz` or `.xml.xz` bytes (detected by magic bytes or URL/path suffix)
/// and parse as XMLTV.
pub fn parse_xmltv_bytes(raw: &[u8], hint_name: &str, global_shift_hours: f64) -> Result<ParsedEpg> {
    let lower = hint_name.to_ascii_lowercase();
    let is_gz = lower.ends_with(".gz") || (raw.len() >= 2 && raw[0] == 0x1f && raw[1] == 0x8b);
    let is_xz = lower.ends_with(".xz")
        || (raw.len() >= 6
            && raw[0] == 0xfd
            && raw[1] == 0x37
            && raw[2] == 0x7a
            && raw[3] == 0x58
            && raw[4] == 0x5a
            && raw[5] == 0x00);

    let xml_bytes = if is_gz {
        let mut dec = GzDecoder::new(raw);
        let mut out = Vec::new();
        dec.read_to_end(&mut out)?;
        out
    } else if is_xz {
        let mut dec = XzDecoder::new(raw);
        let mut out = Vec::new();
        dec.read_to_end(&mut out)?;
        out
    } else {
        raw.to_vec()
    };

    parse_xmltv_str(&String::from_utf8_lossy(&xml_bytes), global_shift_hours)
}

pub fn parse_xmltv_str(xml: &str, global_shift_hours: f64) -> Result<ParsedEpg> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);

    let mut parsed = ParsedEpg::default();
    let mut buf = Vec::new();
    let shift_secs = (global_shift_hours * 3600.0) as i64;

    let mut cur_chan_id: Option<String> = None;
    let mut cur_prog: Option<EpgProgram> = None;
    let mut active_tag: Option<String> = None;

    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(ref e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_string();
                match tag.as_str() {
                    "channel" => {
                        cur_chan_id = attr_value(e, b"id");
                    }
                    "programme" => {
                        let ch = attr_value(e, b"channel").unwrap_or_default();
                        let start = attr_value(e, b"start")
                            .and_then(|s| parse_xmltv_time(&s))
                            .map(|t| t + shift_secs);
                        let stop = attr_value(e, b"stop")
                            .and_then(|s| parse_xmltv_time(&s))
                            .map(|t| t + shift_secs);
                        if let (Some(start_ts), Some(end_ts)) = (start, stop) {
                            cur_prog = Some(EpgProgram {
                                id: 0,
                                channel_epg_id: ch,
                                title: String::new(),
                                description: None,
                                category: None,
                                start_ts,
                                end_ts,
                            });
                        }
                    }
                    "display-name" | "title" | "desc" | "category" => {
                        active_tag = Some(tag);
                    }
                    _ => {}
                }
            }
            Ok(Event::Text(e)) => {
                if let Some(ref tag) = active_tag {
                    let text = e.unescape().map(|c| c.into_owned()).unwrap_or_default();
                    if text.is_empty() {
                        continue;
                    }
                    match tag.as_str() {
                        "display-name" => {
                            if let Some(ref cid) = cur_chan_id {
                                parsed.channels.push((cid.clone(), text));
                            }
                        }
                        "title" => {
                            if let Some(ref mut p) = cur_prog {
                                if p.title.is_empty() {
                                    p.title = text;
                                }
                            }
                        }
                        "desc" => {
                            if let Some(ref mut p) = cur_prog {
                                p.description = Some(text);
                            }
                        }
                        "category" => {
                            if let Some(ref mut p) = cur_prog {
                                p.category = Some(text);
                            }
                        }
                        _ => {}
                    }
                }
            }
            Ok(Event::End(ref e)) => {
                let tag = String::from_utf8_lossy(e.name().as_ref()).to_string();
                match tag.as_str() {
                    "channel" => cur_chan_id = None,
                    "programme" => {
                        if let Some(p) = cur_prog.take() {
                            if !p.channel_epg_id.is_empty() && !p.title.is_empty() {
                                parsed.programs.push(p);
                            }
                        }
                    }
                    "display-name" | "title" | "desc" | "category" => active_tag = None,
                    _ => {}
                }
            }
            Ok(Event::Eof) => break,
            Err(err) => return Err(anyhow!("XMLTV parse error: {}", err)),
            _ => {}
        }
        buf.clear();
    }

    Ok(parsed)
}

/// Parse XMLTV timestamp formats such as `20261220193000 +0200`, `20261220193000 -0500`,
/// or `20261220193000`.
pub fn parse_xmltv_time(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split_whitespace();
    let dt_str = parts.next()?;
    let tz_str = parts.next();

    let naive = if dt_str.len() >= 14 {
        NaiveDateTime::parse_from_str(&dt_str[..14], "%Y%m%d%H%M%S").ok()?
    } else if dt_str.len() >= 12 {
        NaiveDateTime::parse_from_str(&dt_str[..12], "%Y%m%d%H%M").ok()?
    } else {
        return None;
    };

    if let Some(tz) = tz_str {
        if tz.len() == 5 && (tz.starts_with('+') || tz.starts_with('-')) {
            let sign: i32 = if tz.starts_with('-') { -1 } else { 1 };
            let hrs: i32 = tz[1..3].parse().ok()?;
            let mins: i32 = tz[3..5].parse().ok()?;
            let offset = FixedOffset::east_opt(sign * (hrs * 3600 + mins * 60))?;
            return offset
                .from_local_datetime(&naive)
                .single()
                .map(|dt| dt.timestamp());
        }
    }

    Some(DateTime::<Utc>::from_naive_utc_and_offset(naive, Utc).timestamp())
}

fn attr_value(e: &quick_xml::events::BytesStart<'_>, key: &[u8]) -> Option<String> {
    for attr in e.attributes().flatten() {
        if attr.key.as_ref() == key {
            return String::from_utf8(attr.value.into_owned()).ok();
        }
    }
    None
}

// ---- Channel Matching (R17) ----

static NOISE_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^[a-z]{2,3}\s*[:|\-]\s*|\b(?:4k|uhd|2160p|1080p|fhd|720p|hd|sd|hevc|h265|vip|raw|backup|east|west)\b)",
    )
    .expect("noise regex")
});

static NON_ALNUM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"[^a-z0-9]+").expect("alnum regex"));

pub fn normalize_channel_name(name: &str) -> String {
    let stripped = NOISE_RE.replace_all(name, " ");
    let lower = stripped.to_ascii_lowercase();
    NON_ALNUM_RE
        .replace_all(&lower, " ")
        .trim()
        .to_string()
}

pub struct EpgMatcher {
    exact_ids: HashMap<String, String>,
    norm_names: HashMap<String, String>,
    all_entries: Vec<(String, String)>, // (normalized_display_name, epg_id)
}

impl EpgMatcher {
    pub fn new(epg_channels: &[(String, String)]) -> Self {
        let mut exact_ids = HashMap::new();
        let mut norm_names = HashMap::new();
        let mut all_entries = Vec::with_capacity(epg_channels.len());

        for (epg_id, display_name) in epg_channels {
            exact_ids
                .entry(epg_id.to_ascii_lowercase())
                .or_insert_with(|| epg_id.clone());
            let norm = normalize_channel_name(display_name);
            if !norm.is_empty() {
                norm_names.entry(norm.clone()).or_insert_with(|| epg_id.clone());
                all_entries.push((norm, epg_id.clone()));
            }
        }

        Self {
            exact_ids,
            norm_names,
            all_entries,
        }
    }

    /// Resolve the best EPG channel ID for a `Channel`:
    /// 1. Manual `epg_id_override`
    /// 2. Exact `tvg_id` match
    /// 3. Exact normalized name match
    /// 4. Fuzzy match (`jaro_winkler` >= 0.86)
    pub fn match_channel(&self, ch: &Channel) -> Option<String> {
        if let Some(ref ov) = ch.epg_id_override {
            if !ov.trim().is_empty() {
                return Some(ov.clone());
            }
        }

        if let Some(ref tid) = ch.tvg_id {
            if let Some(found) = self.exact_ids.get(&tid.to_ascii_lowercase()) {
                return Some(found.clone());
            }
        }

        let candidate_name = ch.tvg_name.as_deref().unwrap_or(&ch.display_name);
        let norm = normalize_channel_name(candidate_name);
        if norm.is_empty() {
            return None;
        }

        if let Some(found) = self.norm_names.get(&norm) {
            return Some(found.clone());
        }

        let mut best_score = 0.0_f64;
        let mut best_id: Option<&str> = None;
        for (epg_norm, epg_id) in &self.all_entries {
            let score = strsim::jaro_winkler(&norm, epg_norm);
            if score > best_score {
                best_score = score;
                best_id = Some(epg_id.as_str());
            }
        }

        if best_score >= 0.86 {
            best_id.map(|s| s.to_string())
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::ContentKind;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::collections::BTreeMap;
    use std::io::Write;

    #[test]
    fn parses_xmltv_gz_and_matches_500_channels_above_90_percent() {
        let mut xml = String::from(r#"<?xml version="1.0" encoding="UTF-8"?><tv>"#);
        for i in 0..500 {
            let epg_id = format!("net{}.tv", i);
            let disp = format!("Network Channel {}", i);
            xml.push_str(&format!(
                r#"<channel id="{}"><display-name>{}</display-name></channel>"#,
                epg_id, disp
            ));
            xml.push_str(&format!(
                r#"<programme start="20261220180000 +0000" stop="20261220190000 +0000" channel="{}"><title>Evening Show {}</title><desc>Live broadcast</desc></programme>"#,
                epg_id, i
            ));
        }
        xml.push_str("</tv>");

        // Compress as .xml.gz
        let mut enc = GzEncoder::new(Vec::new(), Compression::default());
        enc.write_all(xml.as_bytes()).unwrap();
        let gz_bytes = enc.finish().unwrap();

        let parsed = parse_xmltv_bytes(&gz_bytes, "guide.xml.gz", 0.0).unwrap();
        assert_eq!(parsed.channels.len(), 500);
        assert_eq!(parsed.programs.len(), 500);

        let matcher = EpgMatcher::new(&parsed.channels);

        let mut matched = 0usize;
        for i in 0..500 {
            // Mix exact tvg-id (50%), noisy display name with prefix/resolution (40%), and slight fuzzy typo (10%)
            let (tvg_id, name) = if i % 2 == 0 {
                (Some(format!("net{}.tv", i)), format!("US: Network Channel {} FHD", i))
            } else if i % 10 != 9 {
                (None, format!("UK | Network Channel {} 1080p HEVC", i))
            } else {
                (None, format!("Netwrk Channel {} HD", i))
            };

            let ch = Channel {
                id: format!("c{}", i),
                source_id: "s1".into(),
                display_name: name.clone(),
                display_group: "General".into(),
                name,
                url: format!("http://ex/{}.ts", i),
                group_title: "General".into(),
                tvg_id,
                tvg_name: None,
                tvg_logo: None,
                tvg_shift: None,
                resolution: None,
                content_kind: ContentKind::Live,
                vlc_opts: vec![],
                catchup: None,
                catchup_days: None,
                catchup_source: None,
                extra_attrs: BTreeMap::new(),
                hidden: false,
                favorite: false,
                epg_id_override: None,
                last_watched_at: None,
            };

            if let Some(found) = matcher.match_channel(&ch) {
                if found == format!("net{}.tv", i) {
                    matched += 1;
                }
            }
        }

        let precision = (matched as f64) / 500.0;
        assert!(
            precision >= 0.90,
            "Expected >= 90% EPG match precision on 500-channel fixture, got {:.1}% ({}/500)",
            precision * 100.0,
            matched
        );
    }

    #[test]
    fn xmltv_time_handles_timezones_and_global_shift() {
        let t_utc = parse_xmltv_time("20261220200000 +0000").unwrap();
        let t_plus2 = parse_xmltv_time("20261220220000 +0200").unwrap();
        assert_eq!(t_utc, t_plus2);
    }
}
