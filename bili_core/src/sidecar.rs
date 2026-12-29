//! Separate subtitle and current-pool danmaku sidecars. All remote failures are redacted.
use crate::{
    api::USER_AGENT,
    cookie::CredentialJar,
    domain::{
        ComponentResult, CoreError, ErrorCode, PartRef, SidecarPolicy, SubtitleFormat,
        SubtitleSelection,
    },
};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt::Write as _,
    future::Future,
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};
use tokio_util::sync::CancellationToken;

const API: &str = "https://api.bilibili.com";

#[derive(Debug, Deserialize)]
struct SubtitleBody {
    body: Vec<SubtitleCue>,
}
#[derive(Debug, Deserialize)]
struct SubtitleCue {
    from: f64,
    to: f64,
    content: String,
}
#[derive(Debug, Clone, Deserialize)]
struct SubtitleTrack {
    id: Option<u64>,
    id_str: Option<String>,
    lan: Option<String>,
    #[serde(rename = "type")]
    track_type: Option<i32>,
    ai_type: Option<i32>,
    subtitle_url: Option<String>,
    #[serde(default)]
    format: Option<i32>,
}

#[derive(Clone, PartialEq, prost::Message)]
struct SubtitleViewReply {
    #[prost(message, optional, tag = "1")]
    subtitle: Option<VideoSubtitle>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct VideoSubtitle {
    #[prost(message, repeated, tag = "3")]
    subtitles: Vec<SubtitleWireItem>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct SubtitleWireItem {
    #[prost(int64, tag = "1")]
    id: i64,
    #[prost(string, tag = "2")]
    id_str: String,
    #[prost(string, tag = "3")]
    lan: String,
    #[prost(string, tag = "5")]
    subtitle_url: String,
    #[prost(int32, tag = "7")]
    track_type: i32,
    #[prost(int32, tag = "9")]
    ai_type: i32,
    #[prost(int32, tag = "13")]
    format: i32,
}
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DanmakuComment {
    pub id: String,
    pub time_ms: u64,
    pub mode: u32,
    pub font_size: u32,
    pub color: u32,
    pub text: String,
    pub user_hash: String,
    pub date: i64,
    pub weight: i32,
    pub action: String,
    pub pool: i32,
    pub attr: i32,
    pub animation: String,
    pub colorful: i32,
    pub oid: i64,
    pub dm_from: i32,
}
fn failed(
    name: impl Into<String>,
    code: ErrorCode,
    label: &'static str,
    omissions: u64,
) -> ComponentResult {
    ComponentResult {
        name: name.into(),
        path: None,
        error: Some(CoreError::new(code, label)),
        omissions,
    }
}
fn component(name: impl Into<String>, path: PathBuf, omissions: u64) -> ComponentResult {
    ComponentResult {
        name: name.into(),
        path: Some(path),
        error: None,
        omissions,
    }
}
fn safe_label(value: &str) -> String {
    let mut out: String = value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .take(48)
        .collect();
    if out.is_empty() {
        out.push_str("und");
    }
    out
}
fn track_label(track: &SubtitleTrack) -> String {
    let origin = match (track.track_type, track.ai_type) {
        (Some(1), Some(1)) => "translated",
        (Some(1), _) => "ai",
        (Some(0), _) => "human",
        _ => "subtitle",
    };
    format!(
        "{}.{}",
        safe_label(track.lan.as_deref().unwrap_or("und")),
        origin
    )
}
fn track_id(track: &SubtitleTrack) -> String {
    track
        .id_str
        .clone()
        .or_else(|| track.id.map(|v| v.to_string()))
        .unwrap_or_else(|| "unknown".into())
}
fn selected(policy: &SubtitleSelection, track: &SubtitleTrack) -> bool {
    match policy {
        SubtitleSelection::None => false,
        SubtitleSelection::All => true,
        SubtitleSelection::Languages(languages) => languages.iter().any(|l| {
            track
                .lan
                .as_deref()
                .is_some_and(|v| v.eq_ignore_ascii_case(l))
        }),
        SubtitleSelection::Tracks(ids) => ids.iter().any(|id| id == &track_id(track)),
    }
}
fn subtitle_api_url(part: &PartRef) -> Url {
    let mut url =
        Url::parse(&format!("{API}/x/v2/subtitle/web/view")).expect("static subtitle API URL");
    url.query_pairs_mut()
        .append_pair("oid", &part.cid.get().to_string())
        .append_pair("pid", &part.aid.get().to_string())
        .append_pair("type", "1");
    url
}
async fn subtitle_view(
    client: &Client,
    jar: &Arc<RwLock<CredentialJar>>,
    url: Url,
    cancel: &CancellationToken,
) -> Result<Vec<SubtitleTrack>, CoreError> {
    let mut request = client
        .get(url.clone())
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::REFERER, "https://www.bilibili.com/");
    if let Ok(jar) = jar.read() {
        if let Some(cookie) = jar.header_for(&url) {
            request = request.header(reqwest::header::COOKIE, cookie);
        }
    }
    let response = send(request, cancel, "subtitle discovery").await?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED
        || response.status() == reqwest::StatusCode::FORBIDDEN
    {
        return Err(CoreError::new(
            ErrorCode::LoginRequired,
            "subtitle access required",
        ));
    }
    if !response.status().is_success() {
        return Err(CoreError::new(ErrorCode::Transport, "subtitle response"));
    }
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    let is_json = content_type.contains("json");
    let is_protobuf = content_type.starts_with("application/octet-stream");
    let payload = limited_body(response, 8 * 1024 * 1024, "subtitle payload size", cancel).await?;
    if is_json {
        let value: serde_json::Value = serde_json::from_slice(&payload)
            .map_err(|_| CoreError::new(ErrorCode::Corruption, "subtitle error payload"))?;
        let code = value
            .get("code")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or_default();
        let error = if code == -101 || code == -404 {
            ErrorCode::LoginRequired
        } else {
            ErrorCode::Corruption
        };
        return Err(CoreError::new(error, "subtitle API error response"));
    }
    if !is_protobuf {
        return Err(CoreError::new(
            ErrorCode::Corruption,
            "subtitle response content type",
        ));
    }
    decode_subtitle_view(&payload)
}
fn decode_subtitle_view(payload: &[u8]) -> Result<Vec<SubtitleTrack>, CoreError> {
    use prost::Message;
    let reply = SubtitleViewReply::decode(payload)
        .map_err(|_| CoreError::new(ErrorCode::Corruption, "subtitle protobuf payload"))?;
    let subtitle = reply
        .subtitle
        .ok_or_else(|| CoreError::new(ErrorCode::Corruption, "subtitle view field missing"))?;
    Ok(subtitle
        .subtitles
        .into_iter()
        .map(|item| SubtitleTrack {
            id: (item.id > 0).then_some(item.id as u64),
            id_str: (!item.id_str.is_empty()).then_some(item.id_str),
            lan: (!item.lan.is_empty()).then_some(item.lan),
            track_type: Some(item.track_type),
            ai_type: Some(item.ai_type),
            subtitle_url: (!item.subtitle_url.is_empty()).then_some(item.subtitle_url),
            format: Some(item.format),
        })
        .collect())
}
fn dm_url(route: &str, part: &PartRef) -> Url {
    let mut url = Url::parse(&format!("{API}{route}")).expect("static danmaku API URL");
    url.query_pairs_mut()
        .append_pair("type", "1")
        .append_pair("oid", &part.cid.get().to_string())
        .append_pair("pid", &part.aid.get().to_string());
    url
}
fn subtitle_url(raw: &str) -> Result<Url, CoreError> {
    let parsed = if raw.starts_with("//") {
        Url::parse(&format!("https:{raw}"))
    } else if raw.starts_with('/') {
        Url::parse(&format!("{API}{raw}"))
    } else {
        Url::parse(raw)
    }
    .map_err(|_| CoreError::new(ErrorCode::InvalidInput, "subtitle URL"))?;
    let host = parsed.host_str().unwrap_or_default();
    if parsed.scheme() != "https"
        || !(host == "bilibili.com"
            || host.ends_with(".bilibili.com")
            || host == "hdslb.com"
            || host.ends_with(".hdslb.com"))
    {
        return Err(CoreError::new(ErrorCode::InvalidInput, "subtitle URL"));
    }
    Ok(parsed)
}
async fn send(
    request: reqwest::RequestBuilder,
    cancel: &CancellationToken,
    operation: &'static str,
) -> Result<reqwest::Response, CoreError> {
    tokio::select! {
        _ = cancel.cancelled() => Err(CoreError::new(ErrorCode::Cancelled, "sidecar cancelled")),
        response = request.send() => response.map_err(|_| CoreError::new(ErrorCode::Transport, operation)),
    }
}
async fn limited_body(
    response: reqwest::Response,
    limit: usize,
    operation: &'static str,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, CoreError> {
    use futures_util::StreamExt;
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(CoreError::new(ErrorCode::Corruption, operation));
    }
    let mut stream = response.bytes_stream();
    let mut data = Vec::new();
    loop {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => return Err(CoreError::new(ErrorCode::Cancelled, "sidecar cancelled")),
            chunk = stream.next() => chunk,
        };
        let Some(chunk) = chunk else {
            break;
        };
        let chunk = chunk.map_err(|_| CoreError::new(ErrorCode::Transport, operation))?;
        if data.len().saturating_add(chunk.len()) > limit {
            return Err(CoreError::new(ErrorCode::Corruption, operation));
        }
        data.extend_from_slice(&chunk);
    }
    Ok(data)
}
async fn bytes(
    client: &Client,
    jar: &Arc<RwLock<CredentialJar>>,
    url: Url,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, CoreError> {
    if url.scheme() != "https" {
        return Err(CoreError::new(ErrorCode::InvalidInput, "sidecar URL"));
    }
    let mut request = client
        .get(url.clone())
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::REFERER, "https://www.bilibili.com/");
    if let Ok(jar) = jar.read() {
        if let Some(cookie) = jar.header_for(&url) {
            request = request.header(reqwest::header::COOKIE, cookie);
        }
    }
    let response = send(request, cancel, "sidecar download").await?;
    if !response.status().is_success() {
        return Err(CoreError::new(ErrorCode::Transport, "sidecar download"));
    }
    limited_body(response, 32 * 1024 * 1024, "sidecar size limit", cancel).await
}

/// Download requested sidecars only; a failure is retained per component and never affects video.
pub(crate) async fn download(
    part: &PartRef,
    policy: &SidecarPolicy,
    basename: &Path,
    client: &Client,
    jar: &Arc<RwLock<CredentialJar>>,
    cancel: &CancellationToken,
    state_dir: &Path,
) -> Vec<ComponentResult> {
    let mut result = Vec::new();
    if cancel.is_cancelled() {
        return vec![failed(
            "sidecars",
            ErrorCode::Cancelled,
            "sidecar cancelled",
            0,
        )];
    }
    if !matches!(policy.subtitles, SubtitleSelection::None) {
        result.extend(
            download_subtitles(part, policy, basename, client, jar, cancel, state_dir).await,
        );
    }
    if policy.danmaku {
        result.push(
            download_danmaku(
                part,
                basename,
                collect_danmaku(part, client, jar, cancel),
                cancel,
                state_dir,
            )
            .await,
        );
    }
    result
}

async fn download_subtitles(
    part: &PartRef,
    policy: &SidecarPolicy,
    basename: &Path,
    client: &Client,
    jar: &Arc<RwLock<CredentialJar>>,
    cancel: &CancellationToken,
    state_dir: &Path,
) -> Vec<ComponentResult> {
    let tracks = match subtitle_view(client, jar, subtitle_api_url(part), cancel).await {
        Ok(tracks) => tracks,
        Err(error) => {
            return vec![failed(
                "subtitles",
                error.code,
                "subtitle discovery failed",
                0,
            )]
        }
    };
    publish_subtitles(
        part,
        policy,
        basename,
        tracks,
        |url| bytes(client, jar, url, cancel),
        cancel,
        state_dir,
    )
    .await
}

fn subtitle_source(track: &SubtitleTrack) -> Result<(Url, bool), CoreError> {
    let raw_url = track
        .subtitle_url
        .as_deref()
        .ok_or_else(|| CoreError::new(ErrorCode::Unavailable, "subtitle URL unavailable"))?;
    let url = transformed_subtitle_url(raw_url)
        .map_err(|_| CoreError::new(ErrorCode::Corruption, "subtitle URL invalid"))?;
    let is_ass = match track.format {
        Some(0) => false,
        Some(1) => true,
        Some(_) => {
            return Err(CoreError::new(
                ErrorCode::Unavailable,
                "subtitle format unsupported",
            ));
        }
        None => url
            .path()
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("ass")),
    };
    Ok((url, is_ass))
}

async fn publish_subtitles<F: Future<Output = Result<Vec<u8>, CoreError>>>(
    part: &PartRef,
    policy: &SidecarPolicy,
    basename: &Path,
    tracks: Vec<SubtitleTrack>,
    load: impl Fn(Url) -> F,
    cancel: &CancellationToken,
    state_dir: &Path,
) -> Vec<ComponentResult> {
    let tracks: BTreeMap<_, _> = tracks
        .into_iter()
        .map(|track| (track_id(&track), track))
        .collect();
    if tracks.is_empty() {
        return match policy.subtitles {
            SubtitleSelection::All => vec![ComponentResult {
                name: "subtitles".into(),
                path: None,
                error: None,
                omissions: 0,
            }],
            _ => vec![failed(
                "subtitles",
                ErrorCode::Unavailable,
                "selected subtitle tracks unavailable",
                0,
            )],
        };
    }
    let ext = match policy.subtitle_format {
        SubtitleFormat::Srt => "srt",
        SubtitleFormat::Ass => "ass",
    };
    let mut results = Vec::new();
    for (identity_id, track) in &tracks {
        let id = safe_label(identity_id);
        let name = format!("subtitle-{id}-{ext}");
        if cancel.is_cancelled() {
            results.push(failed(name, ErrorCode::Cancelled, "sidecar cancelled", 0));
            break;
        }
        if !selected(&policy.subtitles, track) {
            continue;
        }
        let label = track_label(track);
        let Some(path) = sidecar_path(basename, &format!(".{label}.{id}.{ext}")) else {
            results.push(failed(
                name,
                ErrorCode::Filesystem,
                "sidecar path invalid",
                0,
            ));
            continue;
        };
        let identity = subtitle_identity(part, track, identity_id, ext);
        match existing_component(&path, &identity, cancel, state_dir).await {
            Ok(true) => {
                results.push(component(name, path, 0));
                continue;
            }
            Err(error) => {
                results.push(ComponentResult {
                    name,
                    path: None,
                    error: Some(error),
                    omissions: 0,
                });
                continue;
            }
            Ok(false) => {}
        }
        let result = match subtitle_source(track) {
            Ok((url, is_ass)) => load(url)
                .await
                .and_then(|data| convert_subtitle(data, is_ass, policy.subtitle_format)),
            Err(error) => Err(error),
        };
        results.push(match result {
            Ok((data, omissions)) => {
                write_owned_component(name, path, data, identity, omissions, cancel, state_dir)
                    .await
            }
            Err(error) => ComponentResult {
                name,
                path: None,
                error: Some(error),
                omissions: 0,
            },
        });
    }
    match &policy.subtitles {
        SubtitleSelection::Languages(languages) => {
            for language in languages {
                if !tracks.values().any(|track| {
                    track
                        .lan
                        .as_deref()
                        .is_some_and(|value| value.eq_ignore_ascii_case(language))
                }) {
                    results.push(failed(
                        format!("subtitle-language-{}", safe_label(language)),
                        ErrorCode::Unavailable,
                        "selected subtitle language unavailable",
                        0,
                    ));
                }
            }
        }
        SubtitleSelection::Tracks(ids) => {
            for id in ids {
                if !tracks.contains_key(id) {
                    results.push(failed(
                        format!("subtitle-track-{}", safe_label(id)),
                        ErrorCode::Unavailable,
                        "selected subtitle track unavailable",
                        0,
                    ));
                }
            }
        }
        SubtitleSelection::All | SubtitleSelection::None => {}
    }
    if results.is_empty() {
        results.push(failed(
            "subtitles",
            ErrorCode::Unavailable,
            "selected subtitle tracks unavailable",
            0,
        ));
    }
    results
}

fn convert_subtitle(
    data: Vec<u8>,
    is_ass: bool,
    format: SubtitleFormat,
) -> Result<(Vec<u8>, u64), CoreError> {
    if is_ass && format == SubtitleFormat::Ass {
        return Ok((data, 0));
    }
    let corrupt = || CoreError::new(ErrorCode::Corruption, "subtitle cue payload");
    let (mut cues, malformed) = if is_ass {
        ass_cues(std::str::from_utf8(&data).map_err(|_| corrupt())?)
    } else {
        (
            serde_json::from_slice::<SubtitleBody>(&data)
                .map_err(|_| corrupt())?
                .body,
            0,
        )
    };
    let initial = cues.len();
    cues.retain(|cue| cue.from >= 0.0 && cue.to > cue.from && cue.to <= 86_400.0);
    let omitted = malformed + (initial - cues.len()) as u64;
    cues.sort_by(|a, b| {
        a.from
            .total_cmp(&b.from)
            .then_with(|| a.to.total_cmp(&b.to))
    });
    let text = match format {
        SubtitleFormat::Srt => cues_to_srt(&cues),
        SubtitleFormat::Ass => cues_to_ass(&cues),
    };
    Ok((text.into_bytes(), omitted))
}

fn ass_cues(text: &str) -> (Vec<SubtitleCue>, u64) {
    let mut cues = Vec::new();
    let mut malformed = 0;
    for dialogue in text
        .lines()
        .filter_map(|line| line.trim_start().strip_prefix("Dialogue:"))
    {
        let mut fields = dialogue.splitn(10, ',');
        let start = fields.nth(1).and_then(parse_ass_time);
        let end = fields.next().and_then(parse_ass_time);
        let content = fields.nth(6);
        if let (Some(from), Some(to), Some(content)) = (start, end, content) {
            cues.push(SubtitleCue {
                from,
                to,
                content: ass_plain_text(content),
            });
        } else {
            malformed += 1;
        }
    }
    (cues, malformed)
}

fn parse_ass_time(time: &str) -> Option<f64> {
    let (hours, rest) = time.trim().split_once(':')?;
    let (minutes, seconds) = rest.split_once(':')?;
    let hours = hours.parse::<u32>().ok()?;
    let minutes = minutes.parse::<u8>().ok()?;
    let seconds = seconds.parse::<f64>().ok()?;
    (minutes < 60 && (0.0..60.0).contains(&seconds))
        .then(|| f64::from(hours) * 3600.0 + f64::from(minutes) * 60.0 + seconds)
}

fn ass_plain_text(text: &str) -> String {
    let mut plain = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                for ch in chars.by_ref() {
                    if ch == '}' {
                        break;
                    }
                }
            }
            '\\' => match chars.peek() {
                Some('N' | 'n') => {
                    chars.next();
                    plain.push('\n');
                }
                Some('h') => {
                    chars.next();
                    plain.push(' ');
                }
                Some('{' | '}') => plain.extend(chars.next()),
                _ => plain.push(ch),
            },
            _ => plain.push(ch),
        }
    }
    plain
}

fn transformed_subtitle_url(raw: &str) -> Result<Url, CoreError> {
    let original = subtitle_url(raw)?;
    if original.host_str() != Some("subtitle.bilibili.com") {
        return Ok(original);
    }
    let encoded = original
        .path()
        .strip_prefix('/')
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "subtitle URL"))?;
    let decoded = percent_decode(encoded)
        .ok_or_else(|| CoreError::new(ErrorCode::InvalidInput, "subtitle URL"))?;
    const PAIRS: [(&str, &str); 2] = [
        (
            r#"nP](wOFRvU.+<fjS{jn-!$D|Dz&",zT`"#,
            r#"=CFxYRn{.y|uVyO$uh&sikph?N.ilF/`"#,
        ),
        (
            r#"Bn"q~|albg@]Go~ACgyDvKnd+)_D}^&J?"#,
            r#"Cu~L!xs~f^&r@'vh=q]q{eeng*sEg^kp#J"#,
        ),
    ];
    for (prefix, key) in PAIRS {
        if let Some(path) = xor_js_string(&decoded, &format!("{key}bilibili"))
            .filter(|value| value.starts_with(prefix))
            .map(|value| value[prefix.len()..].to_owned())
        {
            if !path.starts_with('/') || path.contains('\\') {
                return Err(CoreError::new(ErrorCode::InvalidInput, "subtitle URL"));
            }
            let mut transformed = Url::parse("https://aisubtitle.hdslb.com")
                .map_err(|_| CoreError::new(ErrorCode::InvalidInput, "subtitle URL"))?;
            transformed.set_path(&path);
            transformed.set_query(original.query());
            return subtitle_url(transformed.as_str());
        }
    }
    Ok(original)
}
fn percent_decode(value: &str) -> Option<String> {
    percent_encoding::percent_decode_str(value)
        .decode_utf8()
        .ok()
        .map(|value| value.into_owned())
}
fn xor_js_string(value: &str, key: &str) -> Option<String> {
    let key: Vec<u16> = key.encode_utf16().collect();
    if key.is_empty() {
        return None;
    }
    let output: Vec<u16> = value
        .encode_utf16()
        .enumerate()
        .map(|(index, unit)| unit ^ key[index % key.len()])
        .collect();
    String::from_utf16(&output).ok()
}
fn sidecar_path(base: &Path, suffix: &str) -> Option<PathBuf> {
    let parent = base.parent().unwrap_or_else(|| Path::new("."));
    let name = base.file_stem()?.to_str()?;
    Some(parent.join(format!("{name}{suffix}")))
}
async fn existing_component(
    path: &Path,
    identity: &str,
    cancel: &CancellationToken,
    state_dir: &Path,
) -> Result<bool, CoreError> {
    let path = path.to_owned();
    let identity = identity.to_owned();
    let cancel = cancel.clone();
    let state_dir = state_dir.to_owned();
    tokio::task::spawn_blocking(move || {
        crate::state::component_exists(&path, &identity, &cancel, &state_dir)
    })
    .await
    .map_err(|_| {
        CoreError::new(
            ErrorCode::Filesystem,
            "component verification worker failed",
        )
    })?
}
async fn write_owned_component(
    name: String,
    path: PathBuf,
    data: Vec<u8>,
    identity: String,
    omissions: u64,
    cancel: &CancellationToken,
    state_dir: &Path,
) -> ComponentResult {
    let destination = path.clone();
    let cancel = cancel.clone();
    let state_dir = state_dir.to_owned();
    let written = tokio::task::spawn_blocking(move || {
        crate::state::write_component(&destination, &data, &identity, &cancel, &state_dir)
    })
    .await
    .map_err(|_| CoreError::new(ErrorCode::Filesystem, "component writer failed"))
    .and_then(|result| result);
    match written {
        Ok(()) => component(name, path, omissions),
        Err(error) => ComponentResult {
            name,
            path: None,
            error: Some(error),
            omissions,
        },
    }
}
fn subtitle_identity(
    part: &PartRef,
    track: &SubtitleTrack,
    track_id: &str,
    format: &str,
) -> String {
    format!(
        "subtitle:{}:{}:{}:{}:{}:{}",
        part.aid,
        part.cid,
        track_id,
        track.lan.as_deref().unwrap_or("und"),
        track_label(track),
        format
    )
}
fn time_srt(seconds: f64) -> String {
    let ms = (seconds * 1000.0).round().max(0.0) as u64;
    format!(
        "{:02}:{:02}:{:02},{:03}",
        ms / 3_600_000,
        (ms / 60_000) % 60,
        (ms / 1_000) % 60,
        ms % 1000
    )
}
fn cues_to_srt(cues: &[SubtitleCue]) -> String {
    let mut out = String::new();
    for (i, cue) in cues.iter().enumerate() {
        out.push_str(&format!(
            "{}\n{} --> {}\n{}\n\n",
            i + 1,
            time_srt(cue.from),
            time_srt(cue.to),
            cue.content.replace('\0', "")
        ));
    }
    out
}

fn cues_to_ass(cues: &[SubtitleCue]) -> String {
    let mut out = String::from(concat!(
        "[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\n\n",
        "[V4+ Styles]\n",
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n",
        "Style: Default,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H64000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,36,1\n\n",
        "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    ));
    for cue in cues {
        let start = ass_time(cue.from);
        let mut end = ass_time(cue.to);
        if start == end {
            end = ass_time(cue.from + 0.01);
        }
        let content = ass_escape(&cue.content);
        let _ = writeln!(out, "Dialogue: 0,{start},{end},Default,,0,0,0,,{content}");
    }
    out
}

const MAX_DANMAKU_SEGMENTS: u64 = 100_000;
const MAX_DANMAKU_BYTES: usize = 128 * 1024 * 1024;
async fn download_danmaku(
    part: &PartRef,
    basename: &Path,
    load: impl Future<Output = Result<Vec<DanmakuComment>, ComponentResult>>,
    cancel: &CancellationToken,
    state_dir: &Path,
) -> ComponentResult {
    let name = "danmaku-ass".to_owned();
    let Some(path) = sidecar_path(basename, ".danmaku.ass") else {
        return failed(name, ErrorCode::Filesystem, "sidecar path invalid", 0);
    };
    let identity = format!("danmaku:{}:{}:ass", part.aid, part.cid);
    match existing_component(&path, &identity, cancel, state_dir).await {
        Ok(true) => return component(name, path, 0),
        Err(error) => {
            return ComponentResult {
                name,
                path: None,
                error: Some(error),
                omissions: 0,
            };
        }
        Ok(false) => {}
    }
    let comments = match load.await {
        Ok(comments) => comments,
        Err(error) => return error,
    };
    let estimate = comments.iter().fold(0usize, |total, comment| {
        total
            .saturating_add(comment.text.len().saturating_mul(20))
            .saturating_add(512)
    });
    if estimate > MAX_DANMAKU_BYTES {
        return failed(name, ErrorCode::Corruption, "danmaku export size limit", 0);
    }
    let (ass, omissions) = danmaku_ass_with_omissions(&comments);
    write_owned_component(
        name,
        path,
        ass.into_bytes(),
        identity,
        omissions,
        cancel,
        state_dir,
    )
    .await
}

async fn collect_danmaku(
    part: &PartRef,
    client: &Client,
    jar: &Arc<RwLock<CredentialJar>>,
    cancel: &CancellationToken,
) -> Result<Vec<DanmakuComment>, ComponentResult> {
    let data = match binary(client, jar, dm_url("/x/v2/dm/web/view", part), cancel).await {
        Ok(data) => data,
        Err(error) => {
            return Err(ComponentResult {
                name: "danmaku".into(),
                path: None,
                error: Some(error),
                omissions: 0,
            });
        }
    };
    let (segment_duration_ms, segment_count) = match decode_view(&data) {
        Ok(value) => value,
        Err(()) => {
            return Err(failed(
                "danmaku",
                ErrorCode::Corruption,
                "danmaku view payload",
                0,
            ));
        }
    };
    if segment_duration_ms == 0 || segment_count > MAX_DANMAKU_SEGMENTS {
        return Err(failed(
            "danmaku",
            ErrorCode::Corruption,
            "danmaku segment limit",
            0,
        ));
    }
    let mut comments: Vec<DanmakuComment> = Vec::new();
    let mut missing = 0u64;
    let mut malformed = 0u64;
    let mut total_bytes = 0usize;
    for segment in 1..=segment_count {
        if cancel.is_cancelled() {
            return Err(failed(
                "danmaku",
                ErrorCode::Cancelled,
                "sidecar cancelled",
                0,
            ));
        }
        let mut url = dm_url("/x/v2/dm/web/seg.so", part);
        url.query_pairs_mut()
            .append_pair("segment_index", &segment.to_string());
        match binary(client, jar, url, cancel).await {
            Ok(bytes) => {
                total_bytes = total_bytes.saturating_add(bytes.len());
                if total_bytes > MAX_DANMAKU_BYTES {
                    return Err(failed(
                        "danmaku",
                        ErrorCode::Corruption,
                        "danmaku aggregate size limit",
                        0,
                    ));
                }
                match decode_segment_details(&bytes, segment) {
                    Ok(mut batch) => comments.append(&mut batch),
                    Err(_) => malformed += 1,
                }
            }
            Err(error) if error.code == ErrorCode::Cancelled => {
                return Err(ComponentResult {
                    name: "danmaku".into(),
                    path: None,
                    error: Some(error),
                    omissions: 0,
                });
            }
            Err(_) => missing += 1,
        }
    }
    if missing > 0 || malformed > 0 {
        let (code, label) = if malformed > 0 {
            (ErrorCode::Corruption, "danmaku segment payload")
        } else {
            (ErrorCode::Transport, "danmaku segments missing")
        };
        return Err(failed("danmaku", code, label, missing + malformed));
    }
    Ok(comments)
}
async fn binary(
    client: &Client,
    jar: &Arc<RwLock<CredentialJar>>,
    url: Url,
    cancel: &CancellationToken,
) -> Result<Vec<u8>, CoreError> {
    let mut request = client
        .get(url.clone())
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .header(reqwest::header::REFERER, "https://www.bilibili.com/");
    if let Ok(jar) = jar.read() {
        if let Some(cookie) = jar.header_for(&url) {
            request = request.header(reqwest::header::COOKIE, cookie);
        }
    }
    let response = send(request, cancel, "danmaku segment").await?;
    if !response.status().is_success() {
        return Err(CoreError::new(ErrorCode::Transport, "danmaku segment"));
    }
    limited_body(response, 16 * 1024 * 1024, "danmaku segment size", cancel).await
}

#[derive(Clone, PartialEq, prost::Message)]
struct DmWebViewReply {
    #[prost(message, optional, tag = "4")]
    dm_sge: Option<DmSegmentConfig>,
    #[prost(int64, tag = "8")]
    count: i64,
}
#[derive(Clone, PartialEq, prost::Message)]
struct DmSegmentConfig {
    #[prost(int64, tag = "1")]
    page_size: i64,
    #[prost(int64, tag = "2")]
    total: i64,
}
#[derive(Clone, PartialEq, prost::Message)]
struct DmSegMobileReply {
    #[prost(message, repeated, tag = "1")]
    elems: Vec<DmElem>,
}
#[derive(Clone, PartialEq, prost::Message)]
struct DmElem {
    #[prost(int32, tag = "2")]
    progress: i32,
    #[prost(int32, tag = "3")]
    mode: i32,
    #[prost(int32, tag = "4")]
    fontsize: i32,
    #[prost(uint32, tag = "5")]
    color: u32,
    #[prost(string, tag = "6")]
    user_hash: String,
    #[prost(string, tag = "7")]
    content: String,
    #[prost(int64, tag = "8")]
    date: i64,
    #[prost(int32, tag = "9")]
    weight: i32,
    #[prost(string, tag = "10")]
    action: String,
    #[prost(int32, tag = "11")]
    pool: i32,
    #[prost(string, tag = "12")]
    id_str: String,
    #[prost(int32, tag = "13")]
    attr: i32,
    #[prost(string, tag = "22")]
    animation: String,
    #[prost(int32, tag = "24")]
    colorful: i32,
    #[prost(int64, tag = "26")]
    oid: i64,
    #[prost(int32, tag = "27")]
    dm_from: i32,
}
fn decode_view(data: &[u8]) -> Result<(u64, u64), ()> {
    use prost::Message;
    let reply = DmWebViewReply::decode(data).map_err(|_| ())?;
    let config = reply.dm_sge.ok_or(())?;
    if config.page_size <= 0 || config.total < 0 || reply.count < 0 {
        return Err(());
    }
    Ok((config.page_size as u64, config.total as u64))
}

/// Decode one Bilibili current-pool segment; protobuf unknown fields remain forward-compatible.
pub fn decode_danmaku_segment(data: &[u8]) -> Result<Vec<DanmakuComment>, &'static str> {
    decode_segment_details(data, 1)
}
fn decode_segment_details(data: &[u8], segment: u64) -> Result<Vec<DanmakuComment>, &'static str> {
    use prost::Message;
    let reply = DmSegMobileReply::decode(data).map_err(|_| "invalid danmaku segment")?;
    let comments = reply
        .elems
        .into_iter()
        .enumerate()
        .map(|(index, elem)| {
            let id = if elem.id_str.is_empty() {
                format!("segment-{segment}-item-{index}")
            } else {
                elem.id_str
            };
            DanmakuComment {
                id,
                time_ms: elem.progress.max(0) as u64,
                mode: elem.mode.max(0) as u32,
                font_size: elem.fontsize.max(0) as u32,
                color: elem.color,
                text: elem.content,
                user_hash: elem.user_hash,
                date: elem.date,
                weight: elem.weight,
                action: elem.action,
                pool: elem.pool,
                attr: elem.attr,
                animation: elem.animation,
                colorful: elem.colorful,
                oid: elem.oid,
                dm_from: elem.dm_from,
            }
        })
        .collect();
    Ok(comments)
}

pub fn danmaku_jsonl(comments: &[DanmakuComment]) -> String {
    comments
        .iter()
        .filter_map(|comment| {
            serde_json::to_string(comment)
                .ok()
                .map(|line| format!("{line}\n"))
        })
        .collect()
}
pub fn danmaku_xml(comments: &[DanmakuComment]) -> String {
    let mut xml = String::from(
        r#"<?xml version="1.0" encoding="UTF-8"?><i><chatserver>chat.bilibili.com</chatserver><chatid>0</chatid><mission>0</mission><maxlimit>0</maxlimit><state>0</state><real_name>0</real_name><source>k-v</source>"#,
    );
    for comment in comments {
        xml.push_str(&format!(
            r#"<d p="{:.3},{},{},{},{},{},{},{}">{}</d>"#,
            comment.time_ms as f64 / 1000.0,
            comment.mode,
            comment.font_size,
            comment.color,
            comment.date,
            comment.pool,
            xml_escape(&comment.user_hash),
            xml_escape(&comment.id),
            xml_escape(&comment.text)
        ));
    }
    xml.push_str("</i>");
    xml
}
pub fn danmaku_ass(comments: &[DanmakuComment]) -> String {
    danmaku_ass_with_omissions(comments).0
}
pub fn danmaku_ass_with_omissions(comments: &[DanmakuComment]) -> (String, u64) {
    let mut out = String::from("[Script Info]\nScriptType: v4.00+\nPlayResX: 1920\nPlayResY: 1080\nWrapStyle: 2\nScaledBorderAndShadow: yes\n\n[V4+ Styles]\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\nStyle: Default,Arial,40,&H00FFFFFF,&H000000FF,&H00000000,&H64000000,0,0,1,2,0,7,10,10,10,1\n\n[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n");
    let mut order: Vec<usize> = (0..comments.len()).collect();
    order.sort_by(|&a, &b| {
        comments[a]
            .time_ms
            .cmp(&comments[b].time_ms)
            .then_with(|| comments[a].id.cmp(&comments[b].id))
    });
    let mut scroll_end = [0u64; 18];
    let mut top_end = [0u64; 4];
    let mut bottom_end = [0u64; 4];
    let mut omitted = 0;
    for index in order {
        let comment = &comments[index];
        if !matches!(comment.mode, 1 | 4 | 5 | 6) {
            omitted += 1;
            continue;
        }
        let (lanes, group) = match comment.mode {
            4 => (&mut bottom_end[..], 1),
            5 => (&mut top_end[..], 0),
            _ => (&mut scroll_end[..], 2),
        };
        let Some(lane) = lanes.iter().position(|end| *end <= comment.time_ms) else {
            omitted += 1;
            continue;
        };
        lanes[lane] = comment.time_ms.saturating_add(8_000);
        out.push_str(&ass_line(comment, lane, group));
    }
    (out, omitted)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace("'", "&apos;")
}
fn ass_escape(s: &str) -> String {
    let slash = char::from(92);
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            // libass has no "\\" escape: separate literal slashes from N/n/h
            // controls and brace escapes with a rendered zero-width character.
            '\\' => {
                out.push(slash);
                out.push('\u{200b}');
            }
            '{' | '}' => {
                out.push(slash);
                out.push(ch);
            }
            '\n' => {
                out.push(slash);
                out.push('N');
            }
            '\r' | '\0' => {}
            _ => out.push(ch),
        }
    }
    out
}
fn ass_line(c: &DanmakuComment, lane: usize, group: u8) -> String {
    let t = c.time_ms as f64 / 1000.0;
    let start = ass_time(t);
    let end = ass_time(t + 8.0);
    let size = c.font_size.clamp(10, 72);
    let r = (c.color >> 16) & 0xff;
    let g = (c.color >> 8) & 0xff;
    let b = c.color & 0xff;
    let color = format!("{b:02X}{g:02X}{r:02X}");
    let y = match group {
        0 => 30 + lane as u32 * 42,
        1 => 760 - lane as u32 * 38,
        _ => 100 + lane as u32 * 38,
    };
    let tag = match group {
        0 => format!(r"{{\an8\pos(960,{y})\fs{size}\c&H{color}&}}"),
        1 => format!(r"{{\an2\pos(960,{y})\fs{size}\c&H{color}&}}"),
        _ if c.mode == 6 => format!(r"{{\move(0,{y},1920,{y},0,8000)\fs{size}\c&H{color}&}}"),
        _ => format!(r"{{\move(1920,{y},0,{y},0,8000)\fs{size}\c&H{color}&}}"),
    };
    format!(
        "Dialogue: 0,{start},{end},Default,,0,0,0,,{tag}{}\n",
        ass_escape(&c.text)
    )
}
fn ass_time(t: f64) -> String {
    let cs = (t.max(0.0) * 100.0).round() as u64;
    format!(
        "{}:{:02}:{:02}.{:02}",
        cs / 360000,
        (cs / 6000) % 60,
        (cs / 100) % 60,
        cs % 100
    )
}
#[cfg(test)]
mod wire_contract_tests {
    use super::*;

    #[test]
    fn danmaku_view_total_is_not_the_comment_count() {
        let body = [
            0x22, 0x06, 0x08, 0xc0, 0xfc, 0x15, 0x10, 0x02, 0x40, 0xd0, 0x0f,
        ];
        assert_eq!(decode_view(&body).unwrap(), (360_000, 2));
    }

    #[test]
    fn modern_subtitle_wire_distinguishes_present_empty_from_missing_field() {
        assert!(decode_subtitle_view(&[0x0a, 0x00]).unwrap().is_empty());
        assert!(decode_subtitle_view(&[]).is_err());
        assert!(decode_subtitle_view(br#"{"code":-400}"#).is_err());
    }

    #[test]
    fn recognized_subtitle_url_ciphertext_uses_first_party_transform() {
        let input = "https://subtitle.bilibili.com/S%13%1BP.%1D%28%29X%2CR%5Ej%1F%25w%0E%02H%5EHO4%14%7B4%08K%40%3C%7B%00M%0B%0A%1AM%1A%19%0BI%2A2%14%3C%7D%1D%02%40%0D%14%10%22%10%2C%0A%1F%1BI%1D?synthetic=1";
        assert_eq!(
            transformed_subtitle_url(input).unwrap().as_str(),
            "https://aisubtitle.hdslb.com/bfs/subtitle/synthetic.json?synthetic=1"
        );
    }

    #[test]
    fn direct_subtitle_urls_are_not_rewritten() {
        let input = "https://subtitle.bilibili.com/bfs/subtitle/direct.json?token=synthetic";
        assert_eq!(subtitle_url(input).unwrap().as_str(), input);
        assert_eq!(percent_decode("a+b").as_deref(), Some("a+b"));
    }

    fn part() -> PartRef {
        let aid = crate::Aid::new(1).unwrap();
        PartRef {
            content: crate::ContentRef::Video(aid),
            aid,
            cid: crate::Cid::new(2).unwrap(),
            episode: None,
        }
    }

    #[test]
    fn older_sidecar_policy_defaults_to_srt_without_changing_opt_in() {
        let policy: SidecarPolicy =
            serde_json::from_str(r#"{"subtitles":"All","danmaku":true}"#).unwrap();
        assert_eq!(policy.subtitles, SubtitleSelection::All);
        assert!(policy.danmaku);
        assert_eq!(policy.subtitle_format, SubtitleFormat::Srt);
    }

    #[tokio::test]
    async fn each_subtitle_track_publishes_only_the_chosen_format() {
        const JSON: &[u8] = br#"{"body":[{"from":4.0,"to":8.0,"content":"second"},{"from":0.0,"to":4.0,"content":"first"}]}"#;
        const ASS: &[u8] =
            b"[Events]\nDialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,,{\\i1}first\\Nline, with comma\n";
        for (source_format, output_format, input, ext, expected) in [
            (
                0,
                SubtitleFormat::Srt,
                JSON,
                "srt",
                "1\n00:00:00,000 --> 00:00:04,000\nfirst\n\n2\n00:00:04,000 --> 00:00:08,000\nsecond\n\n",
            ),
            (
                0,
                SubtitleFormat::Ass,
                JSON,
                "ass",
                "Dialogue: 0,0:00:00.00,0:00:04.00,Default,,0,0,0,,first\nDialogue: 0,0:00:04.00,0:00:08.00,Default,,0,0,0,,second\n",
            ),
            (
                1,
                SubtitleFormat::Srt,
                ASS,
                "srt",
                "1\n00:00:00,000 --> 00:00:04,000\nfirst\nline, with comma\n\n",
            ),
        ] {
            let output = tempfile::tempdir().unwrap();
            let state = tempfile::tempdir().unwrap();
            let policy = SidecarPolicy {
                subtitles: SubtitleSelection::All,
                subtitle_format: output_format,
                ..SidecarPolicy::default()
            };
            let track = SubtitleTrack {
                id: Some(7),
                id_str: None,
                lan: Some("en".into()),
                track_type: Some(0),
                ai_type: None,
                subtitle_url: Some("https://subtitle.bilibili.com/bfs/subtitle/test".into()),
                format: Some(source_format),
            };
            let components = publish_subtitles(
                &part(),
                &policy,
                &output.path().join("episode.mp4"),
                vec![track],
                |_| std::future::ready(Ok(input.to_vec())),
                &CancellationToken::new(),
                state.path(),
            )
            .await;
            let expected_path = output.path().join(format!("episode.en.human.7.{ext}"));
            assert_eq!(components[0].path.as_ref(), Some(&expected_path));
            assert_eq!(
                output
                    .path()
                    .read_dir()
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .collect::<Vec<_>>(),
                std::slice::from_ref(&expected_path)
            );
            let written = std::fs::read_to_string(expected_path).unwrap();
            if output_format == SubtitleFormat::Ass {
                assert!(written.starts_with("[Script Info]"));
                assert!(written.contains("[V4+ Styles]"));
                assert!(written.ends_with(expected));
            } else {
                assert_eq!(written, expected);
            }
        }
    }

    #[tokio::test]
    async fn danmaku_download_publishes_only_moving_ass() {
        let comments = [DanmakuComment {
            id: "synthetic-moving-1".into(),
            time_ms: 250,
            mode: 1,
            font_size: 36,
            color: 0x00ff00,
            text: "CORE_DANMAKU_MOVING".into(),
            user_hash: "synthetic".into(),
            date: 0,
            weight: 0,
            action: String::new(),
            pool: 0,
            attr: 0,
            animation: String::new(),
            colorful: 0,
            oid: 0,
            dm_from: 0,
        }];
        let output = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let result = download_danmaku(
            &part(),
            &output.path().join("episode.mp4"),
            std::future::ready(Ok(Vec::from(comments))),
            &CancellationToken::new(),
            state.path(),
        )
        .await;
        let expected_path = output.path().join("episode.danmaku.ass");
        assert_eq!(result.path.as_ref(), Some(&expected_path));
        assert_eq!(result.omissions, 0);
        assert_eq!(
            output
                .path()
                .read_dir()
                .unwrap()
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>(),
            std::slice::from_ref(&expected_path)
        );
        let ass = std::fs::read_to_string(expected_path).unwrap();
        assert!(ass.contains("\\move("));
        assert!(ass.contains("CORE_DANMAKU_MOVING"));
    }
}
