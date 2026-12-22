//! Xtream Codes API client (`player_api.php` & `xmltv.php`) mapping Live, VOD, and Series
//! into Couch's unified `Channel` model (R11, R12).

use crate::m3u::{detect_resolution, stable_channel_id};
use crate::models::{Channel, ContentKind, ProxyConfig};
use crate::network::{
    build_http_client, classify_http_status, classify_reqwest_error, CouchNetError,
};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap};

#[derive(Debug, Clone)]
pub struct XtreamCredentials {
    pub base_url: String,
    pub username: String,
    pub password: String,
    pub user_agent: Option<String>,
    pub referer: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct XtreamAuthResponse {
    pub user_info: Option<XtreamUserInfo>,
}

#[derive(Debug, Deserialize)]
pub struct XtreamUserInfo {
    pub auth: Option<serde_json::Value>,
    pub status: Option<String>,
    pub exp_date: Option<serde_json::Value>,
    pub message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct XtreamCategory {
    category_id: serde_json::Value,
    category_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct XtreamLiveStream {
    stream_id: serde_json::Value,
    name: Option<String>,
    stream_icon: Option<String>,
    epg_channel_id: Option<String>,
    category_id: Option<serde_json::Value>,
    tv_archive: Option<serde_json::Value>,
    tv_archive_duration: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct XtreamVodStream {
    stream_id: serde_json::Value,
    name: Option<String>,
    stream_icon: Option<String>,
    category_id: Option<serde_json::Value>,
    container_extension: Option<String>,
}

#[derive(Debug, Deserialize)]
struct XtreamSeriesItem {
    series_id: serde_json::Value,
    name: Option<String>,
    cover: Option<String>,
    category_id: Option<serde_json::Value>,
}

#[derive(Debug, Clone)]
pub struct XtreamSyncResult {
    pub channels: Vec<Channel>,
    pub xmltv_url: String,
}

impl XtreamCredentials {
    fn clean_base(&self) -> String {
        self.base_url.trim_end_matches('/').to_string()
    }

    pub fn api_url(&self, action: Option<&str>) -> String {
        let base = self.clean_base();
        match action {
            Some(act) => format!(
                "{}/player_api.php?username={}&password={}&action={}",
                base, self.username, self.password, act
            ),
            None => format!(
                "{}/player_api.php?username={}&password={}",
                base, self.username, self.password
            ),
        }
    }

    pub fn xmltv_url(&self) -> String {
        format!(
            "{}/xmltv.php?username={}&password={}",
            self.clean_base(),
            self.username,
            self.password
        )
    }

    /// Authenticate and fetch Live, VOD, and Series catalogs from an Xtream server.
    pub async fn sync_all(
        &self,
        source_id: &str,
        proxy: Option<&ProxyConfig>,
    ) -> Result<XtreamSyncResult, CouchNetError> {
        // Use a generous 180s timeout: large Xtream VOD catalogs (25k+ movies) over VPN can take >45s
        let client = build_http_client(
            self.user_agent.as_deref(),
            self.referer.as_deref(),
            180,
            proxy,
        )?;

        // 1. Validate login & expiry
        let auth_url = self.api_url(None);
        let auth_resp: XtreamAuthResponse = get_json(&client, &auth_url).await?;
        if let Some(info) = auth_resp.user_info {
            let auth_ok = match info.auth {
                Some(serde_json::Value::Number(n)) => n.as_i64() == Some(1),
                Some(serde_json::Value::Bool(b)) => b,
                Some(serde_json::Value::String(s)) => s == "1" || s.eq_ignore_ascii_case("true"),
                _ => true,
            };
            if !auth_ok {
                return Err(CouchNetError::Unauthorized401);
            }
            if let Some(status) = info.status {
                if !status.eq_ignore_ascii_case("active") && !status.is_empty() {
                    return Err(CouchNetError::ExpiredXtreamToken(format!(
                        "Account status is '{}'",
                        status
                    )));
                }
            }
            if let Some(exp) = info.exp_date {
                let exp_ts = match &exp {
                    serde_json::Value::String(s) => s.parse::<i64>().ok(),
                    serde_json::Value::Number(n) => n.as_i64(),
                    _ => None,
                };
                if let Some(ts) = exp_ts {
                    if ts > 0 && ts < chrono::Utc::now().timestamp() {
                        return Err(CouchNetError::ExpiredXtreamToken(
                            "Subscription expiration timestamp has passed".into(),
                        ));
                    }
                }
            }
        }

        let base = self.clean_base();
        let mut channels = Vec::new();

        // 2. Live categories & streams
        let live_cats = fetch_categories(&client, &self.api_url(Some("get_live_categories"))).await;
        match get_json_with_retry::<Vec<XtreamLiveStream>>(&client, &self.api_url(Some("get_live_streams"))).await {
            Ok(live_streams) => {
                for s in live_streams {
                    let sid = val_to_string(&s.stream_id);
                    let name = s.name.unwrap_or_else(|| format!("Live {}", sid));
                    let cat_key = s.category_id.as_ref().map(val_to_string);
                    let group = cat_key
                        .as_deref()
                        .and_then(|cid| live_cats.get(cid))
                        .cloned()
                        .unwrap_or_else(|| "Live TV".to_string());
                    let url = format!("{}/live/{}/{}/{}.ts", base, self.username, self.password, sid);
                    let catchup_days = s.tv_archive_duration.and_then(|v| val_to_u32(&v));
                    let catchup = s
                        .tv_archive
                        .and_then(|v| val_to_u32(&v))
                        .filter(|&v| v > 0)
                        .map(|_| "xtream".to_string());
                    channels.push(Channel {
                        id: stable_channel_id(source_id, &url),
                        source_id: source_id.to_string(),
                        resolution: detect_resolution(&name),
                        display_name: name.clone(),
                        display_group: group.clone(),
                        name,
                        url,
                        group_title: group,
                        tvg_id: s.epg_channel_id.filter(|e| !e.trim().is_empty()),
                        tvg_name: None,
                        tvg_logo: s.stream_icon.filter(|i| !i.trim().is_empty()),
                        tvg_shift: None,
                        content_kind: ContentKind::Live,
                        vlc_opts: Vec::new(),
                        catchup,
                        catchup_days,
                        catchup_source: None,
                        extra_attrs: BTreeMap::new(),
                        hidden: false,
                        favorite: false,
                        epg_id_override: None,
                        last_watched_at: None,
                    });
                }
            }
            Err(e) => tracing::warn!("Xtream get_live_streams failed: {}", e),
        }

        // 3. VOD categories & streams
        let vod_cats = fetch_categories(&client, &self.api_url(Some("get_vod_categories"))).await;
        match get_json_with_retry::<Vec<XtreamVodStream>>(&client, &self.api_url(Some("get_vod_streams"))).await {
            Ok(vod_streams) => {
                for s in vod_streams {
                    let sid = val_to_string(&s.stream_id);
                    let ext = s.container_extension.unwrap_or_else(|| "mp4".into());
                    let name = s.name.unwrap_or_else(|| format!("Movie {}", sid));
                    let cat_key = s.category_id.as_ref().map(val_to_string);
                    let group = cat_key
                        .as_deref()
                        .and_then(|cid| vod_cats.get(cid))
                        .cloned()
                        .unwrap_or_else(|| "Movies".to_string());
                    let url = format!(
                        "{}/movie/{}/{}/{}.{}",
                        base, self.username, self.password, sid, ext
                    );
                    channels.push(Channel {
                        id: stable_channel_id(source_id, &url),
                        source_id: source_id.to_string(),
                        resolution: detect_resolution(&name),
                        display_name: name.clone(),
                        display_group: group.clone(),
                        name,
                        url,
                        group_title: group,
                        tvg_id: None,
                        tvg_name: None,
                        tvg_logo: s.stream_icon.filter(|i| !i.trim().is_empty()),
                        tvg_shift: None,
                        content_kind: ContentKind::Movie,
                        vlc_opts: Vec::new(),
                        catchup: None,
                        catchup_days: None,
                        catchup_source: None,
                        extra_attrs: BTreeMap::new(),
                        hidden: false,
                        favorite: false,
                        epg_id_override: None,
                        last_watched_at: None,
                    });
                }
            }
            Err(e) => tracing::warn!("Xtream get_vod_streams failed: {}", e),
        }

        // 4. Series categories & entries
        let series_cats =
            fetch_categories(&client, &self.api_url(Some("get_series_categories"))).await;
        match get_json_with_retry::<Vec<XtreamSeriesItem>>(&client, &self.api_url(Some("get_series"))).await {
            Ok(series_items) => {
                for s in series_items {
                    let sid = val_to_string(&s.series_id);
                    let name = s.name.unwrap_or_else(|| format!("Series {}", sid));
                    let cat_key = s.category_id.as_ref().map(val_to_string);
                    let group = cat_key
                        .as_deref()
                        .and_then(|cid| series_cats.get(cid))
                        .cloned()
                        .unwrap_or_else(|| "Series".to_string());
                    let url = format!(
                        "{}/player_api.php?username={}&password={}&action=get_series_info&series_id={}",
                        base, self.username, self.password, sid
                    );
                    channels.push(Channel {
                        id: stable_channel_id(source_id, &url),
                        source_id: source_id.to_string(),
                        resolution: detect_resolution(&name),
                        display_name: name.clone(),
                        display_group: group.clone(),
                        name,
                        url,
                        group_title: group,
                        tvg_id: None,
                        tvg_name: None,
                        tvg_logo: s.cover.filter(|i| !i.trim().is_empty()),
                        tvg_shift: None,
                        content_kind: ContentKind::Series,
                        vlc_opts: Vec::new(),
                        catchup: None,
                        catchup_days: None,
                        catchup_source: None,
                        extra_attrs: BTreeMap::new(),
                        hidden: false,
                        favorite: false,
                        epg_id_override: None,
                        last_watched_at: None,
                    });
                }
            }
            Err(e) => tracing::warn!("Xtream get_series failed: {}", e),
        }

        Ok(XtreamSyncResult {
            channels,
            xmltv_url: self.xmltv_url(),
        })
    }
}

async fn fetch_categories(client: &reqwest::Client, url: &str) -> HashMap<String, String> {
    match get_json_with_retry::<Vec<XtreamCategory>>(client, url).await {
        Ok(list) => list
            .into_iter()
            .filter_map(|c| {
                let id = val_to_string(&c.category_id);
                let name = c.category_name?;
                if id.is_empty() { None } else { Some((id, name)) }
            })
            .collect(),
        Err(e) => {
            tracing::warn!("Xtream fetch_categories failed: {}", e);
            HashMap::new()
        }
    }
}

async fn get_json_with_retry<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, CouchNetError> {
    match get_json(client, url).await {
        Ok(v) => Ok(v),
        Err(first_err) => {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            get_json(client, url).await.map_err(|_| first_err)
        }
    }
}

async fn get_json<T: serde::de::DeserializeOwned>(
    client: &reqwest::Client,
    url: &str,
) -> Result<T, CouchNetError> {
    let resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| classify_reqwest_error(&e, url))?;
    if let Some(err) = classify_http_status(resp.status(), url) {
        return Err(err);
    }
    resp.json::<T>()
        .await
        .map_err(|e| CouchNetError::Other(crate::logging::scrub_secrets(&e.to_string())))
}

fn val_to_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn val_to_u32(v: &serde_json::Value) -> Option<u32> {
    match v {
        serde_json::Value::Number(n) => n.as_u64().map(|x| x as u32),
        serde_json::Value::String(s) => s.parse::<u32>().ok(),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn xtream_wiremock_syncs_live_vod_and_series() {
        let server = MockServer::start().await;

        Mock::given(method("GET"))
            .and(path("/player_api.php"))
            .and(query_param("username", "demo"))
            .and(query_param("password", "secret"))
            .and(query_param("action", "get_live_categories"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"category_id": "10", "category_name": "News"}
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/player_api.php"))
            .and(query_param("action", "get_live_streams"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"stream_id": 101, "name": "CNN FHD", "epg_channel_id": "cnn.us", "category_id": "10", "stream_icon": "http://img/cnn.png", "tv_archive": 1, "tv_archive_duration": 3}
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/player_api.php"))
            .and(query_param("action", "get_vod_categories"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"category_id": "20", "category_name": "Sci-Fi"}
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/player_api.php"))
            .and(query_param("action", "get_vod_streams"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"stream_id": 202, "name": "Dune 4K", "category_id": "20", "container_extension": "mkv"}
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/player_api.php"))
            .and(query_param("action", "get_series_categories"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"category_id": "30", "category_name": "Drama"}
            ])))
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/player_api.php"))
            .and(query_param("action", "get_series"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([
                {"series_id": 303, "name": "Severance", "category_id": "30"}
            ])))
            .mount(&server)
            .await;

        // Auth endpoint (no action param — mounted last as lower priority fallback)
        Mock::given(method("GET"))
            .and(path("/player_api.php"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "user_info": { "auth": 1, "status": "Active", "exp_date": "2999999999" }
            })))
            .mount(&server)
            .await;

        let creds = XtreamCredentials {
            base_url: server.uri(),
            username: "demo".into(),
            password: "secret".into(),
            user_agent: None,
            referer: None,
        };

        let res = creds.sync_all("xt1", None).await.expect("xtream sync");
        assert_eq!(res.channels.len(), 3);
        assert!(res.xmltv_url.contains("xmltv.php"));
        assert_eq!(res.channels[0].content_kind, ContentKind::Live);
        assert_eq!(res.channels[0].group_title, "News");
        assert_eq!(res.channels[0].resolution.as_deref(), Some("1080p"));
        assert_eq!(res.channels[1].content_kind, ContentKind::Movie);
        assert_eq!(res.channels[1].group_title, "Sci-Fi");
        assert_eq!(res.channels[2].content_kind, ContentKind::Series);
    }

    #[tokio::test]
    async fn xtream_detects_expired_account() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/player_api.php"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "user_info": { "auth": 1, "status": "Expired", "exp_date": "1000000" }
            })))
            .mount(&server)
            .await;

        let creds = XtreamCredentials {
            base_url: server.uri(),
            username: "demo".into(),
            password: "secret".into(),
            user_agent: None,
            referer: None,
        };
        let err = creds.sync_all("xt1", None).await.unwrap_err();
        assert!(matches!(err, CouchNetError::ExpiredXtreamToken(_)));
    }
}
