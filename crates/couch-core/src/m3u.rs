//! Lenient M3U / M3U8 playlist parser (R9).
//! Handles real-world quirks: unquoted attributes, spaces around `=`, missing `#EXTINF`,
//! `#EXTVLCOPT:`, `#EXTGRP:`, `catch-up*` / `catchup*`, `x-tvg-url` / `url-tvg`,
//! BOM, CRLF, and preserves unknown attributes.

use crate::models::{Channel, ContentKind};
use regex::Regex;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;

#[derive(Debug, Clone, Default)]
pub struct ParsedPlaylist {
    pub epg_urls: Vec<String>,
    pub header_attrs: BTreeMap<String, String>,
    pub channels: Vec<Channel>,
}

static RES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(4K|UHD|2160p|1080p|FHD|720p|HD|SD|HEVC)\b").expect("res regex")
});

/// Parse an M3U/M3U8 document leniently without panicking on malformed input.
pub fn parse_m3u(input: &str, source_id: &str) -> ParsedPlaylist {
    let text = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut playlist = ParsedPlaylist::default();
    let mut seen_urls: HashSet<String> = HashSet::new();

    let mut pending_extinf: Option<(BTreeMap<String, String>, String)> = None;
    let mut pending_grp: Option<String> = None;
    let mut pending_vlc_opts: Vec<(String, String)> = Vec::new();
    let mut unnamed_counter: usize = 0;

    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }

        if let Some(rest) = strip_prefix_ci(line, "#EXTM3U") {
            let attrs = parse_attributes(rest);
            for (k, v) in &attrs {
                let kl = k.to_ascii_lowercase();
                if kl == "x-tvg-url" || kl == "url-tvg" || kl == "tvg-url" {
                    for part in v.split(',') {
                        let u = part.trim();
                        if !u.is_empty() && !playlist.epg_urls.iter().any(|e| e == u) {
                            playlist.epg_urls.push(u.to_string());
                        }
                    }
                }
            }
            playlist.header_attrs.extend(attrs);
            continue;
        }

        if let Some(rest) = strip_prefix_ci(line, "#EXTINF:") {
            let (attr_part, title) = split_extinf_title(rest);
            let attrs = parse_attributes(attr_part);
            pending_extinf = Some((attrs, title.trim().to_string()));
            continue;
        }

        if let Some(rest) = strip_prefix_ci(line, "#EXTGRP:") {
            let g = rest.trim();
            if !g.is_empty() {
                pending_grp = Some(g.to_string());
            }
            continue;
        }

        if let Some(rest) = strip_prefix_ci(line, "#EXTVLCOPT:") {
            if let Some((k, v)) = rest.split_once('=') {
                let key = k.trim().to_string();
                let val = v.trim().trim_matches('"').to_string();
                if !key.is_empty() {
                    pending_vlc_opts.push((key, val));
                }
            }
            continue;
        }

        // Ignore other comment/directive lines
        if line.starts_with('#') {
            continue;
        }

        // Otherwise treat as a stream URL/URI line
        let url = line.to_string();
        if !seen_urls.insert(url.clone()) {
            // Deduplicate identical URLs within the playlist
            pending_extinf = None;
            pending_grp = None;
            pending_vlc_opts.clear();
            continue;
        }

        let (mut attrs, raw_title) = pending_extinf.take().unwrap_or_else(|| {
            unnamed_counter += 1;
            (BTreeMap::new(), fallback_title_from_url(&url, unnamed_counter))
        });

        let name = if raw_title.is_empty() {
            attrs
                .get("tvg-name")
                .cloned()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    unnamed_counter += 1;
                    fallback_title_from_url(&url, unnamed_counter)
                })
        } else {
            raw_title
        };

        let tvg_id = take_attr(&mut attrs, &["tvg-id", "channel-id"]);
        let tvg_name = take_attr(&mut attrs, &["tvg-name"]);
        let tvg_logo = take_attr(&mut attrs, &["tvg-logo", "logo"]);
        let tvg_shift = take_attr(&mut attrs, &["tvg-shift"])
            .and_then(|s| s.parse::<f64>().ok());
        let group_title = take_attr(&mut attrs, &["group-title", "group"])
            .or_else(|| pending_grp.take())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "Uncategorized".to_string());
        pending_grp = None;

        let catchup = take_attr(&mut attrs, &["catchup", "catch-up", "catchup-type"]);
        let catchup_days = take_attr(&mut attrs, &["catchup-days", "catch-up-days", "tvg-rec"])
            .and_then(|s| s.parse::<u32>().ok());
        let catchup_source = take_attr(&mut attrs, &["catchup-source", "catch-up-source"]);

        let resolution = detect_resolution(&name);
        let content_kind = detect_content_kind(&url, &group_title);
        let id = stable_channel_id(source_id, &url);

        let vlc_opts = std::mem::take(&mut pending_vlc_opts);

        playlist.channels.push(Channel {
            id,
            source_id: source_id.to_string(),
            display_name: name.clone(),
            display_group: group_title.clone(),
            name,
            url,
            group_title,
            tvg_id,
            tvg_name,
            tvg_logo,
            tvg_shift,
            resolution,
            content_kind,
            vlc_opts,
            catchup,
            catchup_days,
            catchup_source,
            extra_attrs: attrs,
            hidden: false,
            favorite: false,
            epg_id_override: None,
            last_watched_at: None,
        });
    }

    playlist
}

pub fn stable_channel_id(source_id: &str, url: &str) -> String {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    source_id.hash(&mut hasher);
    url.hash(&mut hasher);
    format!("ch_{:016x}", hasher.finish())
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() < prefix.len() {
        return None;
    }
    if s.is_char_boundary(prefix.len()) && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

/// Split `#EXTINF:` body into `(attributes_part, channel_title)` at the first comma
/// outside of quotes.
fn split_extinf_title(rest: &str) -> (&str, &str) {
    let mut in_quotes = false;
    let mut quote_char = '"';
    for (idx, ch) in rest.char_indices() {
        if in_quotes {
            if ch == quote_char {
                in_quotes = false;
            }
        } else if ch == '"' || ch == '\'' {
            in_quotes = true;
            quote_char = ch;
        } else if ch == ',' {
            return (&rest[..idx], &rest[idx + 1..]);
        }
    }
    (rest, "")
}

/// Leniently parse key=value attributes, supporting:
/// - quoted values (`key="val with spaces"`, `key='val'`)
/// - unquoted values (`key=val`)
/// - arbitrary spaces around `=` (`key = "val"`)
fn parse_attributes(input: &str) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    while i < len {
        // Skip whitespace and leading duration token (e.g., `-1` or `0`)
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            break;
        }

        // Read key
        let key_start = i;
        while i < len
            && !bytes[i].is_ascii_whitespace()
            && bytes[i] != b'='
            && bytes[i] != b','
        {
            i += 1;
        }
        let key = input[key_start..i].trim();

        // Skip whitespace before '='
        let mut j = i;
        while j < len && bytes[j].is_ascii_whitespace() {
            j += 1;
        }

        if j >= len || bytes[j] != b'=' {
            // Standalone token (like `-1`), skip it
            i = j;
            continue;
        }

        // Consume '=' and whitespace after '='
        i = j + 1;
        while i < len && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= len {
            if !key.is_empty() {
                map.insert(key.to_ascii_lowercase(), String::new());
            }
            break;
        }

        // Read value (quoted or unquoted)
        let val = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < len && bytes[i] != quote {
                i += 1;
            }
            let slice = &input[val_start..i];
            if i < len && bytes[i] == quote {
                i += 1;
            }
            slice.to_string()
        } else {
            let val_start = i;
            while i < len && !bytes[i].is_ascii_whitespace() && bytes[i] != b',' {
                i += 1;
            }
            input[val_start..i].to_string()
        };

        if !key.is_empty() {
            map.insert(key.to_ascii_lowercase(), val);
        }
    }

    map
}

fn take_attr(map: &mut BTreeMap<String, String>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = map.remove(*k) {
            if !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn fallback_title_from_url(url: &str, counter: usize) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        if let Some(seg) = parsed.path_segments().and_then(|mut s| s.next_back()) {
            let clean = seg.trim_end_matches(".m3u8").trim_end_matches(".ts");
            if !clean.is_empty() {
                return clean.to_string();
            }
        }
    }
    format!("Channel {}", counter)
}

pub fn detect_resolution(name: &str) -> Option<String> {
    RES_RE.find(name).map(|m| {
        let s = m.as_str().to_ascii_uppercase();
        match s.as_str() {
            "UHD" | "2160P" => "4K".to_string(),
            "FHD" => "1080p".to_string(),
            "1080P" => "1080p".to_string(),
            "720P" => "720p".to_string(),
            other => other.to_string(),
        }
    })
}

fn detect_content_kind(url: &str, group: &str) -> ContentKind {
    let ul = url.to_ascii_lowercase();
    let gl = group.to_ascii_lowercase();
    if ul.contains("/series/") || gl.contains("series") || gl.contains("tv shows") {
        ContentKind::Series
    } else if ul.contains("/movie/")
        || ul.ends_with(".mkv")
        || ul.ends_with(".mp4")
        || gl.contains("movies")
        || gl.contains("vod")
    {
        ContentKind::Movie
    } else {
        ContentKind::Live
    }
}

static LEADING_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    // Matches structured leading tags like `|EN|`, `|EST|`, `|EX|`, `[FR]`, `US:`, `UK |`, `DE - `
    Regex::new(r"^\s*(?:\|([A-Za-z0-9/+\-]{2,6})\||\[([A-Za-z0-9/+\-]{2,6})\]|([A-Z]{2,4})\s*(?:[:|\-]))")
        .expect("leading tag regex")
});

static NON_EN_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"(?i)(?:^|[\s\[\(\|\-:/])(ar|arb|arab|arabic|fr|fra|fre|french|es|esp|spa|spanish|lat|latino|de|deu|ger|german|it|ita|italian|pt|por|portuguese|br|bra|brazil|tr|tur|turkish|ru|rus|russian|pl|pol|polish|nl|nld|dutch|ro|rou|romanian|gr|gre|greek|se|swe|swedish|no|nor|norwegian|dk|den|danish|fi|fin|finnish|cz|cze|czech|sk|slk|hu|hun|bg|bul|hr|hrv|rs|srp|al|alb|mk|ba|si|ua|ukr|in|ind|hindi|pk|pak|bd|cn|chn|chinese|jp|jpn|japanese|kr|kor|korean|vn|vie|th|tha|id|indonesian|my|malay|ph|il|heb|ir|fa|persian|ex-?yu|balkan|nordic|dach|benelux|maghreb|kurd|tamil|telugu|punjabi|urdu|bengali|estonia|iceland|croatia|serbia|slovenia|georgia|macedonia|montenegro|bosna)(?:$|[\s\]\)\|\-:/])",
    )
    .expect("non-en regex")
});

static EN_TAG_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s\[\(\|\-:/])(en|eng|english|us|usa|uk|gb|ca|can|au|aus|nz|ie|ire|irish)(?:$|[\s\]\)\|\-:/])")
        .expect("en regex")
});

fn is_allowed_english_prefix(tag: &str) -> bool {
    matches!(
        tag.to_ascii_uppercase().as_str(),
        "EN" | "ENG"
            | "ENGLISH"
            | "UK"
            | "GB"
            | "US"
            | "USA"
            | "CA"
            | "CAN"
            | "AU"
            | "AUS"
            | "NZ"
            | "IE"
            | "IRE"
            | "UK/US"
            | "US/UK"
            | "EN/UK"
            | "EN/US"
            | "INT"
            | "INTL"
            | "PPV"
            | "VIP"
            | "4K"
            | "UHD"
            | "FHD"
            | "HD"
            | "VOD"
            | "LIVE"
            | "24/7"
    )
}

/// Returns `true` if a channel appears to be English (or unmarked Latin-script general channel),
/// and `false` if it has a non-English leading prefix tag (`|FR|`, `|IR|`, `|EX|`, `|EST|`, etc.),
/// non-Latin script, or explicit non-English country/language markers.
pub fn is_english_channel(ch: &Channel) -> bool {
    // 1. Check explicit tvg-language / tvg-country attributes if present
    if let Some(lang) = ch.extra_attrs.get("tvg-language") {
        let l = lang.to_ascii_lowercase();
        if !l.is_empty() {
            return l.contains("eng") || l == "en";
        }
    }
    if let Some(country) = ch.extra_attrs.get("tvg-country") {
        let c = country.to_ascii_lowercase();
        if !c.is_empty() {
            return matches!(c.as_str(), "us" | "uk" | "gb" | "ca" | "au" | "nz" | "ie" | "int");
        }
    }

    // 2. Reject non-Latin scripts in name or group (Arabic, Cyrillic, CJK, Greek, Hebrew, Devanagari, Thai, Hangul, etc.)
    if contains_non_latin_script(&ch.name) || contains_non_latin_script(&ch.group_title) {
        return false;
    }

    // 3. Strict allow-list check on structured leading prefix tags like `|EN|`, `|EST|`, `|EX|`, `|FR|`, `|IR|`, `|ISL|`, `[DE]`, `AR:`
    if let Some(caps) = LEADING_TAG_RE.captures(&ch.group_title) {
        if let Some(tag) = caps.get(1).or_else(|| caps.get(2)).or_else(|| caps.get(3)) {
            if !is_allowed_english_prefix(tag.as_str()) {
                return false;
            }
            // Leading group tag is explicitly allowed (e.g. `|EN|`, `|UK|`, `|US|`)
            return true;
        }
    }
    if let Some(caps) = LEADING_TAG_RE.captures(&ch.name) {
        if let Some(tag) = caps.get(1).or_else(|| caps.get(2)).or_else(|| caps.get(3)) {
            if !is_allowed_english_prefix(tag.as_str()) {
                return false;
            }
        }
    }

    // 4. Fallback check for non-English markers anywhere in unmarked groups/names
    let group_has_en = EN_TAG_RE.is_match(&ch.group_title);
    let name_has_en = EN_TAG_RE.is_match(&ch.name);
    let group_has_non_en = NON_EN_TAG_RE.is_match(&ch.group_title);
    let name_has_non_en = NON_EN_TAG_RE.is_match(&ch.name);

    if group_has_non_en && !group_has_en {
        return false;
    }
    if name_has_non_en && !name_has_en && !group_has_en {
        return false;
    }

    // 5. Check tvg-id country suffix (e.g. ".fr", ".de", ".es", ".tr", ".ru")
    if let Some(ref tid) = ch.tvg_id {
        if let Some((_, tld)) = tid.rsplit_once('.') {
            let t = tld.to_ascii_lowercase();
            if matches!(
                t.as_str(),
                "fr" | "de" | "es" | "it" | "pt" | "br" | "tr" | "ru" | "pl" | "nl" | "ro"
                    | "gr" | "se" | "no" | "dk" | "fi" | "cz" | "sk" | "hu" | "bg" | "hr"
                    | "rs" | "al" | "ua" | "ar" | "mx" | "co" | "cl" | "pe" | "cn" | "jp"
                    | "kr" | "vn" | "th" | "id" | "il" | "ir" | "sa" | "ae" | "eg" | "ma"
            ) {
                return false;
            }
        }
    }

    true
}

fn contains_non_latin_script(s: &str) -> bool {
    s.chars().any(|c| {
        let u = c as u32;
        // Greek, Cyrillic, Hebrew, Arabic, Devanagari, Bengali, Thai, CJK, Hiragana, Katakana, Hangul
        (0x0370..=0x03FF).contains(&u)
            || (0x0400..=0x052F).contains(&u)
            || (0x0590..=0x06FF).contains(&u)
            || (0x0750..=0x077F).contains(&u)
            || (0x0900..=0x0DFF).contains(&u)
            || (0x0E00..=0x0E7F).contains(&u)
            || (0x3040..=0x30FF).contains(&u)
            || (0x3400..=0x9FFF).contains(&u)
            || (0xAC00..=0xD7AF).contains(&u)
    })
}

/// Compute category priority sort order (lower = higher priority in sidebar & import).
/// `priority_csv` is a comma-separated list of keywords, e.g. `"UK, US, News, Sports"`.
pub fn category_priority_order(category: &str, priority_csv: &str) -> i32 {
    let cat_l = category.to_ascii_lowercase();
    for (idx, kw) in priority_csv
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .enumerate()
    {
        if cat_l.contains(&kw.to_ascii_lowercase()) {
            return (idx as i32) - 1000;
        }
    }
    0
}

/// Filter and prioritize a parsed channel list according to user import rules.
pub fn filter_and_prioritize_channels(
    mut channels: Vec<Channel>,
    english_only: bool,
    priority_csv: &str,
) -> Vec<Channel> {
    if english_only {
        channels.retain(is_english_channel);
    }
    if !priority_csv.trim().is_empty() {
        channels.sort_by_key(|c| category_priority_order(&c.group_title, priority_csv));
    }
    channels
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn golden_1_standard_m3u_with_epg_header() {
        let m3u = r#"#EXTM3U x-tvg-url="https://epg.example.com/guide.xml.gz,https://epg.example.com/extra.xml"
#EXTINF:-1 tvg-id="cnn.us" tvg-name="CNN HD" tvg-logo="https://img/cnn.png" group-title="News",CNN International 1080p
http://stream.example.com/live/cnn.m3u8
"#;
        let parsed = parse_m3u(m3u, "src1");
        assert_eq!(parsed.epg_urls.len(), 2);
        assert_eq!(parsed.channels.len(), 1);
        let ch = &parsed.channels[0];
        assert_eq!(ch.name, "CNN International 1080p");
        assert_eq!(ch.tvg_id.as_deref(), Some("cnn.us"));
        assert_eq!(ch.group_title, "News");
        assert_eq!(ch.resolution.as_deref(), Some("1080p"));
    }

    #[test]
    fn golden_2_unquoted_attrs_and_spaces_around_equals() {
        let m3u = r#"#EXTM3U url-tvg = https://epg.example.com/a.xml
#EXTINF:-1 tvg-id = bbc1.uk tvg-logo = https://img/bbc.png group-title = "UK Entertainment" custom-tag = foo_bar,BBC One FHD
http://stream.example.com/bbc1.ts
"#;
        let parsed = parse_m3u(m3u, "src1");
        assert_eq!(parsed.epg_urls, vec!["https://epg.example.com/a.xml"]);
        let ch = &parsed.channels[0];
        assert_eq!(ch.tvg_id.as_deref(), Some("bbc1.uk"));
        assert_eq!(ch.group_title, "UK Entertainment");
        assert_eq!(ch.resolution.as_deref(), Some("1080p"));
        assert_eq!(ch.extra_attrs.get("custom-tag").map(String::as_str), Some("foo_bar"));
    }

    #[test]
    fn golden_3_missing_extinf_raw_urls() {
        let m3u = "http://example.com/live/news_channel.m3u8\nhttp://example.com/live/sports.ts\n";
        let parsed = parse_m3u(m3u, "src1");
        assert_eq!(parsed.channels.len(), 2);
        assert_eq!(parsed.channels[0].name, "news_channel");
        assert_eq!(parsed.channels[1].name, "sports");
    }

    #[test]
    fn golden_4_extvlcopt_and_extgrp() {
        let m3u = r#"#EXTM3U
#EXTINF:-1 tvg-id="espn",ESPN 4K
#EXTGRP:Sports
#EXTVLCOPT:http-user-agent=VLC/3.0.20
#EXTVLCOPT:http-referrer=https://ref.example.com/
http://stream.example.com/espn.m3u8
"#;
        let parsed = parse_m3u(m3u, "src1");
        let ch = &parsed.channels[0];
        assert_eq!(ch.group_title, "Sports");
        assert_eq!(ch.resolution.as_deref(), Some("4K"));
        assert_eq!(ch.vlc_opts.len(), 2);
        assert_eq!(ch.vlc_opts[0], ("http-user-agent".into(), "VLC/3.0.20".into()));
    }

    #[test]
    fn golden_5_catchup_and_tvg_shift() {
        let m3u = r#"#EXTM3U
#EXTINF:-1 tvg-id="arte.de" tvg-shift="+1.5" catch-up="append" catch-up-days="7" catch-up-source="?utc=${start}",ARTE HD
http://stream.example.com/arte.m3u8
"#;
        let parsed = parse_m3u(m3u, "src1");
        let ch = &parsed.channels[0];
        assert_eq!(ch.tvg_shift, Some(1.5));
        assert_eq!(ch.catchup.as_deref(), Some("append"));
        assert_eq!(ch.catchup_days, Some(7));
        assert_eq!(ch.catchup_source.as_deref(), Some("?utc=${start}"));
    }

    #[test]
    fn golden_6_bom_and_crlf_and_commas_in_quoted_attr() {
        let m3u = "\u{feff}#EXTM3U\r\n#EXTINF:-1 group-title=\"News, Sports & More\" tvg-id=\"mix\",Channel, One\r\nhttp://ex/1.m3u8\r\n";
        let parsed = parse_m3u(m3u, "src1");
        assert_eq!(parsed.channels.len(), 1);
        assert_eq!(parsed.channels[0].group_title, "News, Sports & More");
        assert_eq!(parsed.channels[0].name, "Channel, One");
    }

    #[test]
    fn golden_7_deduplicates_urls() {
        let m3u = "#EXTM3U\n#EXTINF:-1,Ch A\nhttp://ex/a.ts\n#EXTINF:-1,Ch A Dup\nhttp://ex/a.ts\n";
        let parsed = parse_m3u(m3u, "src1");
        assert_eq!(parsed.channels.len(), 1);
        assert_eq!(parsed.channels[0].name, "Ch A");
    }

    #[test]
    fn golden_8_single_quoted_attrs_and_unknown_preserved() {
        let m3u = "#EXTM3U\n#EXTINF:0 tvg-id='abc' x-custom='hello world' provider-id='99',ABC\nhttp://ex/abc.m3u8\n";
        let parsed = parse_m3u(m3u, "src1");
        let ch = &parsed.channels[0];
        assert_eq!(ch.tvg_id.as_deref(), Some("abc"));
        assert_eq!(ch.extra_attrs.get("x-custom").map(String::as_str), Some("hello world"));
        assert_eq!(ch.extra_attrs.get("provider-id").map(String::as_str), Some("99"));
    }

    #[test]
    fn golden_9_vod_and_series_classification() {
        let m3u = r#"#EXTM3U
#EXTINF:-1 group-title="Movies 4K",Inception (2010)
http://ex/movie/user/pass/1234.mkv
#EXTINF:-1 group-title="TV Shows",Breaking Bad S01E01
http://ex/series/user/pass/5678.mp4
"#;
        let parsed = parse_m3u(m3u, "src1");
        assert_eq!(parsed.channels[0].content_kind, ContentKind::Movie);
        assert_eq!(parsed.channels[1].content_kind, ContentKind::Series);
    }

    #[test]
    fn golden_10_malformed_truncated_quotes_no_panic() {
        let m3u = "#EXTM3U\n#EXTINF:-1 tvg-id=\"unclosed group-title=\"foo,Broken Title\nhttp://ex/broken.ts\n#EXTINF:-1\nhttp://ex/no_comma.ts\n";
        let parsed = parse_m3u(m3u, "src1");
        assert_eq!(parsed.channels.len(), 2);
    }

    #[test]
    fn english_only_filter_and_category_priority() {
        let m3u = r#"#EXTM3U
#EXTINF:-1 tvg-id="tf1.fr" group-title="FR | Entertainment",TF1 HD
http://ex/tf1.ts
#EXTINF:-1 group-title="|FR| ✪ ULTRA UHD FR/EN",French English Mix
http://ex/fren.ts
#EXTINF:-1 group-title="|EST| ✪ ESTONIA",ETV
http://ex/est.ts
#EXTINF:-1 group-title="|EX| ✪ CROATIA",HRT 1
http://ex/ex.ts
#EXTINF:-1 group-title="|IC| ✪ ICELAND",RUV
http://ex/ic.ts
#EXTINF:-1 group-title="|IR| ✪ PERSIEN",Iran TV
http://ex/ir.ts
#EXTINF:-1 group-title="|ISL| ✪ SPORT",Iceland Sport
http://ex/isl.ts
#EXTINF:-1 group-title="|EN| ✪ WESTERN",Western Movie
http://ex/en_west.ts
#EXTINF:-1 group-title="AR: Movies",روتانا سينما
http://ex/ar.ts
#EXTINF:-1 group-title="DE - Sport",Sky Sport DE
http://ex/de.ts
#EXTINF:-1 tvg-id="bbc1.uk" group-title="UK: Entertainment",BBC One 1080p
http://ex/bbc1.ts
#EXTINF:-1 group-title="US | News",CNN International
http://ex/cnn.ts
#EXTINF:-1 group-title="Comedy",Comedy Central
http://ex/comedy.ts
#EXTINF:-1 group-title="RU Movies",Кино ТВ
http://ex/ru.ts
"#;
        let parsed = parse_m3u(m3u, "s1");
        let filtered = filter_and_prioritize_channels(parsed.channels, true, "US, UK");
        let names: Vec<&str> = filtered.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec!["CNN International", "BBC One 1080p", "Western Movie", "Comedy Central"]
        );
    }

    proptest! {
        #[test]
        fn proptest_random_bytes_never_panic(data in proptest::collection::vec(any::<u8>(), 0..2048)) {
            let s = String::from_utf8_lossy(&data);
            let _ = parse_m3u(&s, "fuzz");
        }
    }
}
