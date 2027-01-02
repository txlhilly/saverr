//! Plex Media Server + plex.tv client.
//!
//! The original script scraped XML from the server. Plex serves the same data as JSON when
//! asked with `Accept: application/json`, which is far easier to handle in Rust. All values
//! are read defensively through `serde_json::Value` because Plex omits fields freely.

use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::Settings;
use crate::util::{file_leaf, is_valid_id, is_valid_part_key, sanitize_component};

pub const PRODUCT: &str = "Saverr";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

// ---------------------------------------------------------------------------------------------
// HTTP clients (built once per TLS mode and reused)
// ---------------------------------------------------------------------------------------------

static CLIENTS: [OnceLock<reqwest::Client>; 4] =
    [const { OnceLock::new() }, const { OnceLock::new() }, const { OnceLock::new() }, const { OnceLock::new() }];

fn same_origin_redirects() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        let same = attempt.previous().last().is_some_and(|prev| {
            let next = attempt.url();
            prev.scheme() == next.scheme()
                && prev.host_str() == next.host_str()
                && prev.port_or_known_default() == next.port_or_known_default()
        });
        if same && attempt.previous().len() < 3 {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// Upper bound for any JSON document we read from Plex (a library listing is a few MB at most).
const MAX_JSON_BYTES: usize = 64 * 1024 * 1024;

/// Read a response body as JSON without ever buffering more than `MAX_JSON_BYTES`.
async fn read_json_capped(resp: reqwest::Response) -> Result<Value> {
    use futures_util::StreamExt;
    if resp.content_length().is_some_and(|l| l > MAX_JSON_BYTES as u64) {
        bail!("response from the Plex server is too large");
    }
    let mut buf: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.context("connection to the Plex server was interrupted")?;
        if buf.len() + chunk.len() > MAX_JSON_BYTES {
            bail!("response from the Plex server is too large");
        }
        buf.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&buf).context("unexpected response from the Plex server")
}

/// `streaming == false`: metadata calls with a 60s overall timeout.
/// `streaming == true`: big downloads, no overall timeout (the caller enforces stall timeouts).
fn shared_client(accept_invalid_certs: bool, streaming: bool) -> reqwest::Client {
    let idx = (accept_invalid_certs as usize) * 2 + streaming as usize;
    CLIENTS[idx]
        .get_or_init(|| {
            let mut b = reqwest::Client::builder()
                // Plex does not need redirects. Following one to another host would also forward our
                // X-Plex-Token header (reqwest only strips Authorization/Cookie), so only same-origin
                // redirects are followed and anything else is returned as-is (and treated as an error).
                .redirect(same_origin_redirects())
                .connect_timeout(Duration::from_secs(30))
                .user_agent(format!("{PRODUCT}/{VERSION}"))
                .danger_accept_invalid_certs(accept_invalid_certs);
            if !streaming {
                b = b.timeout(Duration::from_secs(60));
            }
            b.build().expect("failed to build HTTP client")
        })
        .clone()
}

// ---------------------------------------------------------------------------------------------
// JSON helpers
// ---------------------------------------------------------------------------------------------

fn str_of(v: &Value, key: &str) -> String {
    match &v[key] {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        _ => String::new(),
    }
}

fn i64_of(v: &Value, key: &str) -> Option<i64> {
    v[key].as_i64().or_else(|| v[key].as_str().and_then(|s| s.parse().ok()))
}

fn f64_of(v: &Value, key: &str) -> Option<f64> {
    v[key].as_f64().or_else(|| v[key].as_str().and_then(|s| s.parse().ok()))
}

/// Entries of `MediaContainer.Metadata` (and `.Directory`, which Plex uses for some containers).
fn entries(v: &Value) -> Vec<&Value> {
    let mc = &v["MediaContainer"];
    ["Metadata", "Directory"]
        .iter()
        .filter_map(|k| mc[*k].as_array())
        .flatten()
        .collect()
}

// ---------------------------------------------------------------------------------------------
// Public data types
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MediaType {
    Movie,
    Show,
    Artist,
}

impl MediaType {
    fn as_str(self) -> &'static str {
        match self {
            MediaType::Movie => "movie",
            MediaType::Show => "show",
            MediaType::Artist => "artist",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    /// One movie / episode / track.
    Item,
    /// Every episode of a season or every track of an album.
    Season,
    /// Every season of a show or every album of an artist.
    All,
}

/// A movie, show, season, episode, artist, album or track as shown in the UI.
#[derive(Debug, Clone, Default, Serialize)]
pub struct MediaItem {
    /// Plex `ratingKey`. All follow-up calls are made with this id.
    pub id: String,
    pub title: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub year: Option<i64>,
    pub summary: String,
    pub tagline: String,
    pub content_rating: String,
    pub rating: Option<f64>,
    pub has_thumb: bool,
    pub index: Option<i64>,
    pub duration: Option<i64>,
    pub parent_title: String,
}

impl MediaItem {
    fn from_value(v: &Value) -> Self {
        let id = {
            let rk = str_of(v, "ratingKey");
            if rk.is_empty() {
                // Fall back to the numeric part of "/library/metadata/123[/children]".
                str_of(v, "key")
                    .split('/')
                    .find(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
                    .unwrap_or_default()
                    .to_string()
            } else {
                rk
            }
        };
        MediaItem {
            id,
            title: str_of(v, "title"),
            kind: str_of(v, "type"),
            year: i64_of(v, "year").or_else(|| i64_of(v, "parentYear")),
            summary: str_of(v, "summary"),
            tagline: str_of(v, "tagline"),
            content_rating: str_of(v, "contentRating"),
            rating: f64_of(v, "rating"),
            has_thumb: !str_of(v, "thumb").is_empty(),
            index: i64_of(v, "index"),
            duration: i64_of(v, "duration"),
            parent_title: str_of(v, "parentTitle"),
        }
    }
}

#[derive(Debug, Clone)]
struct Part {
    key: String,
    file: String,
    size: Option<u64>,
}

fn first_part(v: &Value) -> Option<Part> {
    let p = v["Media"].as_array()?.first()?["Part"].as_array()?.first()?;
    let key = str_of(p, "key");
    if key.is_empty() {
        return None;
    }
    Some(Part { key, file: str_of(p, "file"), size: p["size"].as_u64() })
}

/// One file to fetch, with its destination relative to the download directory.
#[derive(Debug, Clone)]
pub struct PlannedFile {
    pub part_key: String,
    pub rel_path: PathBuf,
    pub size: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct Plan {
    /// "Episodes" / "Tracks" / "" – the noun used in the progress text.
    pub unit: &'static str,
    /// Top-level folder created for multi-file downloads (cleaned up if left empty).
    pub root: Option<PathBuf>,
    pub files: Vec<PlannedFile>,
    /// Human title for the job (file name for single downloads, show/artist otherwise).
    pub title: String,
}

fn planned(part: &Part, folder: Option<&std::path::Path>) -> PlannedFile {
    let leaf = file_leaf(if part.file.is_empty() { &part.key } else { &part.file });
    let name = sanitize_component(leaf);
    let rel_path = match folder {
        Some(f) => f.join(name),
        None => PathBuf::from(name),
    };
    PlannedFile { part_key: part.key.clone(), rel_path, size: part.size }
}

// ---------------------------------------------------------------------------------------------
// Plex Media Server
// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct PlexServer {
    client: reqwest::Client,
    stream_client: reqwest::Client,
    base: String,
    token: String,
    machine_id: String,
}

/// Searches strip a leading "the " / "a " because Plex ignores them when sorting.
pub fn normalize_query(q: &str) -> String {
    let lower = q.trim().to_lowercase();
    if let Some(rest) = lower.strip_prefix("the ") {
        rest.trim().to_string()
    } else if let Some(rest) = lower.strip_prefix("a ") {
        rest.trim().to_string()
    } else {
        lower
    }
}

/// Plex indexes titles by first character: letters, or `#` for digits.
fn first_char_segment(q: &str) -> Option<String> {
    let c = q.chars().next()?;
    if c.is_ascii_alphabetic() {
        Some(c.to_ascii_uppercase().to_string())
    } else if c.is_ascii_digit() {
        Some("%23".to_string())
    } else {
        None
    }
}

impl PlexServer {
    pub fn from_settings(s: &Settings) -> Result<Self> {
        if !s.is_configured() {
            bail!("Settings are not fully configured. Please open Settings before searching.");
        }
        Ok(Self {
            client: shared_client(s.accept_invalid_certs(), false),
            stream_client: shared_client(s.accept_invalid_certs(), true),
            base: s.base_url(),
            token: s.server_token.clone(),
            machine_id: s.machine_id.clone(),
        })
    }

    pub fn source_id(&self) -> String {
        format!("{}|{}", self.base, self.machine_id)
    }

    pub fn streaming_client(&self) -> &reqwest::Client {
        &self.stream_client
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{}", self.base, path)
    }

    async fn get_json(&self, path: &str) -> Result<Value> {
        let resp = self
            .client
            .get(self.url(path))
            .header("X-Plex-Token", &self.token)
            .header("Accept", "application/json")
            .send()
            .await
            .with_context(|| format!("could not reach the Plex server ({path})"))?;
        let status = resp.status();
        if !status.is_success() {
            bail!("Plex server returned {status} for {path}");
        }
        read_json_capped(resp).await.map_err(|e| anyhow!("bad response from the Plex server ({path}): {e}"))
    }

    /// Server name + version, used by the "Test connection" button.
    pub async fn identity(&self) -> Result<String> {
        let v = self.get_json("/").await?;
        let mc = &v["MediaContainer"];
        let name = str_of(mc, "friendlyName");
        let ver = str_of(mc, "version");
        Ok(if ver.is_empty() { name } else { format!("{name} (Plex Media Server {ver})") })
    }

    /// Search by title. Movies and shows use Plex's first-character index (as the original did),
    /// artists scan the whole section. Falls back to a full scan if the index is unavailable.
    pub async fn search(&self, mt: MediaType, query: &str) -> Result<Vec<MediaItem>> {
        let q = normalize_query(query);
        if q.is_empty() {
            bail!("Enter something to search for");
        }
        let sections = self.get_json("/library/sections").await?;
        let section_keys: Vec<String> = entries(&sections)
            .into_iter()
            .filter(|d| str_of(d, "type") == mt.as_str())
            .map(|d| str_of(d, "key"))
            .filter(|k| is_valid_id(k))
            .collect();

        let mut out: Vec<MediaItem> = Vec::new();
        for key in section_keys {
            let first = if mt == MediaType::Artist { None } else { first_char_segment(&q) };
            let listing = match first {
                Some(seg) => match self.get_json(&format!("/library/sections/{key}/firstCharacter/{seg}")).await {
                    Ok(v) => v,
                    Err(_) => self.get_json(&format!("/library/sections/{key}/all")).await?,
                },
                None => self.get_json(&format!("/library/sections/{key}/all")).await?,
            };
            for v in entries(&listing) {
                if str_of(v, "type") == mt.as_str() && str_of(v, "title").to_lowercase().contains(&q) {
                    let item = MediaItem::from_value(v);
                    if is_valid_id(&item.id) {
                        out.push(item);
                    }
                }
            }
        }
        out.sort_by_key(|i| i.title.to_lowercase());
        Ok(out)
    }

    /// Seasons of a show, albums of an artist, episodes of a season, tracks of an album.
    pub async fn children(&self, id: &str) -> Result<Vec<MediaItem>> {
        check_id(id)?;
        let v = self.get_json(&format!("/library/metadata/{id}/children")).await?;
        Ok(entries(&v)
            .into_iter()
            // Plex adds a synthetic "All episodes" entry; the UI builds its own.
            .filter(|e| !str_of(e, "key").ends_with("/allLeaves"))
            .map(MediaItem::from_value)
            .filter(|i| is_valid_id(&i.id))
            .collect())
    }

    async fn detail(&self, id: &str) -> Result<Value> {
        check_id(id)?;
        let v = self.get_json(&format!("/library/metadata/{id}")).await?;
        entries(&v).first().map(|e| (*e).clone()).ok_or_else(|| anyhow!("item {id} not found on the Plex server"))
    }

    /// Stream an image through us so the browser never sees the Plex token.
    pub async fn thumb(&self, id: &str) -> Result<reqwest::Response> {
        check_id(id)?;
        let resp = self
            .client
            .get(self.url(&format!("/library/metadata/{id}/thumb")))
            .header("X-Plex-Token", &self.token)
            .send()
            .await
            .context("could not reach the Plex server")?;
        if !resp.status().is_success() {
            bail!("no thumbnail ({})", resp.status());
        }
        Ok(resp)
    }

    /// Work out which files a download request covers and where each one goes.
    pub async fn plan(&self, mt: MediaType, scope: Scope, id: &str) -> Result<Plan> {
        match (mt, scope) {
            (_, Scope::Item) => {
                let d = self.detail(id).await?;
                let part = first_part(&d).ok_or_else(|| anyhow!("No downloadable file found for this item"))?;
                let f = planned(&part, None);
                let title = f.rel_path.to_string_lossy().into_owned();
                Ok(Plan { unit: "", root: None, files: vec![f], title })
            }
            (MediaType::Movie, _) => bail!("Movies are single files"),
            (mt, Scope::Season) => {
                // One season (show) or one album (artist).
                let d = self.detail(id).await?;
                let owner = sanitize_component(&str_of(&d, "parentTitle"));
                let folder = sanitize_component(&str_of(&d, "title"));
                let root = PathBuf::from(&owner);
                let dir = root.join(&folder);
                let list = self.get_json(&format!("/library/metadata/{id}/children")).await?;
                let files: Vec<_> =
                    entries(&list).into_iter().filter_map(first_part).map(|p| planned(&p, Some(&dir))).collect();
                Ok(Plan { unit: unit_for(mt), root: Some(root), files, title: format!("{owner} / {folder}") })
            }
            (MediaType::Show, Scope::All) => {
                let d = self.detail(id).await?;
                let root = PathBuf::from(sanitize_component(&str_of(&d, "title")));
                let list = self.get_json(&format!("/library/metadata/{id}/allLeaves")).await?;
                let files: Vec<_> = entries(&list)
                    .into_iter()
                    .filter_map(|e| {
                        let part = first_part(e)?;
                        let season = sanitize_component(&str_of(e, "parentTitle"));
                        Some(planned(&part, Some(&root.join(season))))
                    })
                    .collect();
                Ok(Plan { unit: "Episodes", title: root.to_string_lossy().into_owned(), root: Some(root), files })
            }
            (MediaType::Artist, Scope::All) => {
                let d = self.detail(id).await?;
                let root = PathBuf::from(sanitize_component(&str_of(&d, "title")));
                let mut files = Vec::new();
                for album in self.children(id).await? {
                    let tracks = self.get_json(&format!("/library/metadata/{}/children", album.id)).await?;
                    let dir = root.join(sanitize_component(&album.title));
                    files.extend(entries(&tracks).into_iter().filter_map(first_part).map(|p| planned(&p, Some(&dir))));
                }
                Ok(Plan { unit: "Tracks", title: root.to_string_lossy().into_owned(), root: Some(root), files })
            }
        }
    }
}

fn unit_for(mt: MediaType) -> &'static str {
    if mt == MediaType::Artist {
        "Tracks"
    } else {
        "Episodes"
    }
}

fn check_id(id: &str) -> Result<()> {
    if is_valid_id(id) {
        Ok(())
    } else {
        bail!("invalid item id")
    }
}

/// Re-validate a part key before it is used to build a URL.
pub fn check_part_key(key: &str) -> Result<()> {
    if is_valid_part_key(key) {
        Ok(())
    } else {
        bail!("refusing to download from an unexpected path: {key}")
    }
}

// ---------------------------------------------------------------------------------------------
// plex.tv (account, PIN login, server list)
// ---------------------------------------------------------------------------------------------

pub struct PlexTv {
    client: reqwest::Client,
    base: String,
}

#[derive(Debug, Serialize)]
pub struct Pin {
    pub id: i64,
    pub code: String,
    pub auth_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Connection {
    pub protocol: String,
    pub address: String,
    pub port: u16,
    /// `host:port` to connect to. Taken from plex.tv's `uri`, which for HTTPS is a
    /// `*.plex.direct` name that has a real certificate (so verification can stay on).
    pub host: String,
    pub local: bool,
    pub relay: bool,
}

#[derive(Debug, Clone)]
pub struct ServerResource {
    pub id: String,
    pub name: String,
    pub owned: bool,
    pub access_token: String,
    pub connections: Vec<Connection>,
}

/// `https://1-2-3-4.abcdef.plex.direct:32400` -> `1-2-3-4.abcdef.plex.direct:32400`.
/// Returns None unless it is a plain scheme://host:port with a safe host name.
pub fn host_from_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("https://").or_else(|| uri.strip_prefix("http://"))?;
    let hostport = rest.trim_end_matches('/');
    let ok = !hostport.is_empty()
        && hostport.contains(':')
        && hostport.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'[' | b']' | b'_'));
    ok.then(|| hostport.to_string())
}

impl PlexTv {
    pub fn new(base: &str) -> Self {
        Self { client: shared_client(false, false), base: base.to_string() }
    }

    fn req(&self, method: reqwest::Method, path: &str, client_id: &str, token: Option<&str>) -> reqwest::RequestBuilder {
        let mut r = self
            .client
            .request(method, format!("{}{}", self.base, path))
            .header("Accept", "application/json")
            .header("X-Plex-Product", PRODUCT)
            .header("X-Plex-Version", VERSION)
            .header("X-Plex-Client-Identifier", client_id)
            .header("X-Plex-Device-Name", PRODUCT)
            .header("X-Plex-Platform", "Web");
        if let Some(t) = token {
            r = r.header("X-Plex-Token", t);
        }
        r
    }

    /// Start the "link this app" flow. The user approves at `auth_url` in any browser.
    pub async fn create_pin(&self, client_id: &str) -> Result<Pin> {
        let resp = self
            .req(reqwest::Method::POST, "/api/v2/pins?strong=true", client_id, None)
            .send()
            .await
            .context("could not reach plex.tv")?
            .error_for_status()
            .context("plex.tv refused the sign-in request")?;
        let v = read_json_capped(resp).await?;
        let id = v["id"].as_i64().ok_or_else(|| anyhow!("plex.tv returned no PIN id"))?;
        let code = str_of(&v, "code");
        let auth_url = format!(
            "https://app.plex.tv/auth#?clientID={client_id}&code={code}&context%5Bdevice%5D%5Bproduct%5D={PRODUCT}"
        );
        Ok(Pin { id, code, auth_url })
    }

    /// `Ok(Some(token))` once the user has approved the PIN.
    pub async fn check_pin(&self, client_id: &str, id: i64, code: &str) -> Result<Option<String>> {
        let resp = self
            .req(reqwest::Method::GET, &format!("/api/v2/pins/{id}?code={code}"), client_id, None)
            .send()
            .await
            .context("could not reach plex.tv")?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            bail!("The sign-in code expired. Start again.");
        }
        let v = read_json_capped(resp.error_for_status()?).await?;
        Ok(v["authToken"].as_str().filter(|t| !t.is_empty()).map(str::to_string))
    }

    /// Validates a token and returns the account name.
    pub async fn username(&self, client_id: &str, token: &str) -> Result<String> {
        let resp = self
            .req(reqwest::Method::GET, "/api/v2/user", client_id, Some(token))
            .send()
            .await
            .context("could not reach plex.tv")?;
        if resp.status() == reqwest::StatusCode::UNAUTHORIZED {
            bail!("plex.tv rejected that token");
        }
        let v = read_json_capped(resp.error_for_status()?).await?;
        let name = str_of(&v, "username");
        Ok(if name.is_empty() { str_of(&v, "title") } else { name })
    }

    pub async fn servers(&self, client_id: &str, token: &str) -> Result<Vec<ServerResource>> {
        let resp = self
            .req(reqwest::Method::GET, "/api/v2/resources?includeHttps=1&includeRelay=1", client_id, Some(token))
            .send()
            .await
            .context("could not reach plex.tv")?
            .error_for_status()
            .context("plex.tv rejected the token")?;
        let v = read_json_capped(resp).await?;
        let mut out = Vec::new();
        for r in v.as_array().cloned().unwrap_or_default() {
            if !str_of(&r, "provides").split(',').any(|p| p.trim() == "server") {
                continue;
            }
            let id = str_of(&r, "clientIdentifier");
            if id.trim().is_empty() {
                continue; // Discovery needs a stable identity across requests.
            }
            let connections = r["connections"]
                .as_array()
                .map(|cs| {
                    cs.iter()
                        .filter_map(|c| {
                            let address = str_of(c, "address");
                            let port = c["port"].as_u64().and_then(|p| u16::try_from(p).ok())?;
                            let host = host_from_uri(&str_of(c, "uri")).unwrap_or_else(|| {
                                if address.contains(':') && !address.starts_with('[') {
                                    format!("[{address}]:{port}")
                                } else {
                                    format!("{address}:{port}")
                                }
                            });
                            Some(Connection {
                                protocol: str_of(c, "protocol"),
                                address,
                                port,
                                host,
                                local: c["local"].as_bool().unwrap_or(false),
                                relay: c["relay"].as_bool().unwrap_or(false),
                            })
                        })
                        .filter(|c| !c.address.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            out.push(ServerResource {
                id,
                name: str_of(&r, "name"),
                owned: r["owned"].as_bool().unwrap_or(false),
                access_token: str_of(&r, "accessToken"),
                connections,
            });
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn query_normalisation_drops_articles() {
        assert_eq!(normalize_query("  The Matrix "), "matrix");
        assert_eq!(normalize_query("A Quiet Place"), "quiet place");
        assert_eq!(normalize_query("Avatar"), "avatar");
        assert_eq!(normalize_query("theory"), "theory");
        assert_eq!(normalize_query("   "), "");
    }

    #[test]
    fn first_char_index() {
        assert_eq!(first_char_segment("matrix").as_deref(), Some("M"));
        assert_eq!(first_char_segment("2001").as_deref(), Some("%23"));
        assert_eq!(first_char_segment("éclair"), None);
    }

    #[test]
    fn item_parsing_is_tolerant() {
        let v = json!({"ratingKey": 42, "title": "Heat", "type": "movie", "year": "1995",
                       "rating": 8.3, "thumb": "/library/metadata/42/thumb/1", "contentRating": "R"});
        let i = MediaItem::from_value(&v);
        assert_eq!(i.id, "42");
        assert_eq!(i.year, Some(1995));
        assert_eq!(i.rating, Some(8.3));
        assert!(i.has_thumb);
        let k = MediaItem::from_value(&json!({"key": "/library/metadata/77/children", "title": "Season 1"}));
        assert_eq!(k.id, "77");
    }

    #[test]
    fn part_extraction_and_planning() {
        let v = json!({"Media": [{"Part": [{"key": "/library/parts/9/1/file.mkv",
                                           "file": "D:\\TV\\Show\\S01E01 [HD].mkv", "size": 123}]}]});
        let p = first_part(&v).unwrap();
        assert_eq!(p.size, Some(123));
        let f = planned(&p, Some(std::path::Path::new("Show/Season 1")));
        assert_eq!(f.rel_path, PathBuf::from("Show/Season 1/S01E01 HD.mkv"));
        assert!(first_part(&json!({"Media": []})).is_none());
    }

    #[test]
    fn plex_direct_uri_to_host() {
        assert_eq!(
            host_from_uri("https://192-168-1-5.abcdef0123.plex.direct:32400").as_deref(),
            Some("192-168-1-5.abcdef0123.plex.direct:32400")
        );
        assert_eq!(host_from_uri("http://10.0.0.2:32400/").as_deref(), Some("10.0.0.2:32400"));
        assert_eq!(host_from_uri("ftp://x:1"), None);
        assert_eq!(host_from_uri("https://evil.com:1@x.com:2/path"), None);
        assert_eq!(host_from_uri("https://nohostport"), None);
    }

    #[test]
    fn entries_reads_metadata_and_directory() {
        let v = json!({"MediaContainer": {"Directory": [{"title": "a"}], "Metadata": [{"title": "b"}]}});
        assert_eq!(entries(&v).len(), 2);
    }
}
