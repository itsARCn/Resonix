//! Lyrics for the playing track, from Spotify, a local file or LRCLIB.
//!
//! [LRCLIB](https://lrclib.net) provides plain and LRC-synced lyrics without an
//! account or key. Resonix tries Spotify's transcription first when the
//! playback session is signed in, then LRCLIB.
//!
//! Matching starts with an exact lookup, then ranks search results. Track
//! length is the strongest signal for distinguishing versions with the same
//! title.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};

const API: &str = "https://lrclib.net/api";
/// Lyrics do not change; a cached answer is good for this long.
const CACHE_LIFETIME: Duration = Duration::from_secs(30 * 24 * 60 * 60);
/// A cached "Spotify has none" is good for this long: it may be wrong, and
/// costs a look at LRCLIB every time.
const NONE_LIFETIME: Duration = Duration::from_secs(7 * 24 * 60 * 60);
/// A candidate this far from the playing track's length is another
/// recording, however well the names match.
const MAX_DRIFT_SECS: f64 = 30.0;
/// LRCLIB answers about one request a second and says how long to wait.
/// A search right after a missed exact lookup often lands in that second.
const RATE_LIMIT_RETRIES: u32 = 3;
const SERVICE_RETRIES: u32 = 1;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(20);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
/// Any longer and the song may have moved on; the error shows instead,
/// and a click on it asks again.
const MAX_RETRY_AFTER: Duration = Duration::from_secs(5);

/// Track metadata used for lyrics lookup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Query {
    pub artist: String,
    pub title: String,
    pub album: String,
    pub duration_ms: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Line {
    /// When the line starts; `None` in lyrics that carry no timing.
    pub at_ms: Option<u32>,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Lyrics {
    pub lines: Vec<Line>,
    /// Every line has a time, so the panel can follow the song.
    pub synced: bool,
    /// The database knows there are no words.
    pub instrumental: bool,
}

impl Lyrics {
    /// The line being sung at `position_ms`, or `None` before the first one
    /// starts and for lyrics without timing.
    pub fn active_line(&self, position_ms: u32) -> Option<usize> {
        if !self.synced {
            return None;
        }
        let started = self
            .lines
            .partition_point(|line| line.at_ms.is_some_and(|at| at <= position_ms));
        started.checked_sub(1)
    }
}

/// How finely a provider's lyrics are timed.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub enum SyncKind {
    Syllable,
    Word,
    Line,
    Unsynced,
}

impl SyncKind {
    pub fn label(self) -> &'static str {
        match self {
            SyncKind::Syllable => "Syllable synced",
            SyncKind::Word => "Word synced",
            SyncKind::Line => "Line synced",
            SyncKind::Unsynced => "Not synced",
        }
    }
}

/// Lyrics providers selectable in the Now Playing menu.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Serialize, Deserialize)]
pub enum LyricsProvider {
    BetterLyrics,
    Unison,
    BiniLyrics,
    Lrclib,
    YouTubeMusic,
}

impl LyricsProvider {
    pub const ALL: [LyricsProvider; 5] = [
        LyricsProvider::BetterLyrics,
        LyricsProvider::Unison,
        LyricsProvider::BiniLyrics,
        LyricsProvider::Lrclib,
        LyricsProvider::YouTubeMusic,
    ];

    pub fn name(self) -> &'static str {
        match self {
            LyricsProvider::BetterLyrics => "Better Lyrics",
            LyricsProvider::Unison => "Unison",
            LyricsProvider::BiniLyrics => "BiniLyrics",
            LyricsProvider::Lrclib => "LRCLib",
            LyricsProvider::YouTubeMusic => "YouTube Music",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyllablePart {
    pub start_ms: u32,
    pub dur_ms: u32,
    pub text: String,
    #[serde(default)]
    pub bg: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RichLine {
    pub at_ms: Option<u32>,
    #[serde(default)]
    pub dur_ms: u32,
    pub text: String,
    #[serde(default)]
    pub parts: Vec<SyllablePart>,
    #[serde(default)]
    pub instrumental: bool,
    #[serde(default)]
    pub translation: Option<String>,
    #[serde(default)]
    pub romanization: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LyricsSource {
    pub provider: LyricsProvider,
    pub sync: SyncKind,
    #[serde(default)]
    pub language: Option<String>,
    pub lines: Vec<RichLine>,
}

impl LyricsSource {
    pub fn to_legacy_lyrics(&self) -> Lyrics {
        let synced = self.sync != SyncKind::Unsynced;
        let lines = self
            .lines
            .iter()
            .map(|l| Line {
                at_ms: if synced { l.at_ms } else { None },
                text: if l.instrumental {
                    "\u{266a}".to_string()
                } else {
                    l.text.clone()
                },
            })
            .collect();
        Lyrics {
            lines,
            synced,
            instrumental: false,
        }
    }

    pub fn from_legacy(provider: LyricsProvider, lyrics: &Lyrics) -> Option<Self> {
        if lyrics.instrumental || lyrics.lines.is_empty() {
            return None;
        }
        let sync = if lyrics.synced {
            SyncKind::Line
        } else {
            SyncKind::Unsynced
        };
        let mut lines: Vec<RichLine> = lyrics
            .lines
            .iter()
            .map(|l| RichLine {
                at_ms: l.at_ms,
                dur_ms: 0,
                text: l.text.clone(),
                parts: Vec::new(),
                instrumental: l.text.trim() == "\u{266a}",
                translation: None,
                romanization: None,
            })
            .collect();
        fill_line_durations(&mut lines);
        Some(Self {
            provider,
            sync,
            language: None,
            lines,
        })
    }

    pub fn active_line(&self, position_ms: i64) -> Option<usize> {
        if self.sync == SyncKind::Unsynced || position_ms < 0 {
            return None;
        }
        let pos = position_ms as u64;
        let started = self
            .lines
            .partition_point(|line| line.at_ms.is_some_and(|at| u64::from(at) <= pos));
        started.checked_sub(1)
    }
}

/// Parses Spotify's `color-lyrics` response.
pub fn from_spotify(json: &serde_json::Value) -> Option<Lyrics> {
    let lyrics = json.get("lyrics")?;
    let synced = lyrics.get("syncType").and_then(|value| value.as_str()) == Some("LINE_SYNCED");
    let lines: Vec<Line> = lyrics
        .get("lines")?
        .as_array()?
        .iter()
        .filter_map(|line| {
            let text = line.get("words")?.as_str()?.trim();
            if text.is_empty() || text == "\u{266a}" {
                return None;
            }
            let at_ms = line
                .get("startTimeMs")
                .and_then(|value| {
                    value
                        .as_str()
                        .and_then(|text| text.parse().ok())
                        .or_else(|| value.as_u64().and_then(|n| u32::try_from(n).ok()))
                })
                .filter(|_| synced);
            Some(Line {
                at_ms,
                text: text.to_string(),
            })
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    let synced = synced && lines.iter().all(|line| line.at_ms.is_some());
    Some(Lyrics {
        lines,
        synced,
        instrumental: false,
    })
}

/// The cached answer at `path`, while it is fresh.
pub fn cached(path: &Path) -> Option<Option<Lyrics>> {
    let answer = read_cache(&path.to_path_buf())?;
    if answer.is_none() && older_than(path, NONE_LIFETIME) {
        return None;
    }
    Some(answer)
}

/// Whether the file at `path` was written over `age` ago.
fn older_than(path: &Path, age: Duration) -> bool {
    std::fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .ok()
        .and_then(|modified| modified.elapsed().ok())
        .is_none_or(|elapsed| elapsed > age)
}

/// Remember an answer at `path`, `None` included.
pub fn store(path: &Path, found: &Option<Lyrics>) {
    write_cache(path, found);
}

/// A previously found transcription still helps during an outage. An old
/// negative answer must never turn a failed request into "no lyrics".
pub fn previously_found(path: &Path) -> Option<Lyrics> {
    read_cache_contents(path).flatten()
}

/// Fetches lyrics for `query`, using the disk cache when available.
pub async fn fetch(
    http: &reqwest::Client,
    cache_dir: &Path,
    query: &Query,
) -> Result<Option<Lyrics>> {
    fetch_from(http, API, cache_dir, query).await
}

async fn fetch_from(
    http: &reqwest::Client,
    api: &str,
    cache_dir: &Path,
    query: &Query,
) -> Result<Option<Lyrics>> {
    let cache_path = cache_dir.join(format!("{}.json", cache_key(query)));
    if let Some(cached) = read_cache(&cache_path) {
        return Ok(cached);
    }
    let result = tokio::time::timeout(LOOKUP_TIMEOUT, lookup(http, api, query))
        .await
        .context("lyrics service did not respond in time")
        .and_then(|result| result);
    let found = match result {
        Ok(found) => found,
        Err(error) => return previously_found(&cache_path).map(Some).ok_or(error),
    };
    write_cache(&cache_path, &found);
    Ok(found)
}

async fn lookup(http: &reqwest::Client, api: &str, query: &Query) -> Result<Option<Lyrics>> {
    let title = clean_title(&query.title);
    let artist = clean_artist(&query.artist);
    if title.is_empty() || artist.is_empty() {
        return Ok(None);
    }
    let duration = (query.duration_ms / 1000).to_string();
    let mut exact = vec![
        ("artist_name", artist.as_str()),
        ("track_name", title.as_str()),
    ];
    if !query.album.trim().is_empty() {
        exact.push(("album_name", query.album.trim()));
    }
    if query.duration_ms > 0 {
        exact.push(("duration", duration.as_str()));
    }
    let exact_error = match get_from::<Record>(http, api, "/get", &exact).await {
        Ok(Some(record)) => {
            if let Some(lyrics) = record.lyrics() {
                return Ok(Some(lyrics));
            }
            None
        }
        Ok(None) => None,
        Err(error) => {
            // LRCLIB's exact lookup and search can fail independently. A
            // transient exact failure is not proof that search has no lyrics.
            let Some(wait) = search_after(&error) else {
                return Err(error);
            };
            tokio::time::sleep(wait).await;
            Some(error)
        }
    };
    let candidates = get_from::<Vec<Record>>(
        http,
        api,
        "/search",
        &[
            ("artist_name", artist.as_str()),
            ("track_name", title.as_str()),
        ],
    )
    .await?
    .unwrap_or_default();
    let found = pick(candidates, query).and_then(|record| record.lyrics());
    match (found, exact_error) {
        (None, Some(error)) => Err(error),
        (found, _) => Ok(found),
    }
}

#[derive(Debug)]
struct RequestFailure {
    status: reqwest::StatusCode,
    wait: Duration,
}

impl std::fmt::Display for RequestFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(out, "LRCLIB answered {}", self.status)
    }
}

impl std::error::Error for RequestFailure {}

fn service_busy(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 502..=504)
}

fn search_after(error: &anyhow::Error) -> Option<Duration> {
    if let Some(failure) = error.downcast_ref::<RequestFailure>() {
        return (service_busy(failure.status) && failure.wait <= MAX_RETRY_AFTER)
            .then_some(failure.wait);
    }
    error
        .downcast_ref::<reqwest::Error>()
        .filter(|error| error.is_connect() || error.is_timeout())
        .map(|_| Duration::from_secs(1))
}

fn retry_after(headers: &reqwest::header::HeaderMap) -> Duration {
    headers
        .get(reqwest::header::RETRY_AFTER)
        .map_or(Duration::from_secs(1), |value| {
            value
                .to_str()
                .ok()
                .and_then(|value| value.parse::<u64>().ok())
                .map_or(Duration::MAX, Duration::from_secs)
        })
}

/// One LRCLIB request. A 404 is "nobody has transcribed this" and a 400 is
/// "that is not a question I can answer"; neither is a fault worth showing.
/// Retry short overloads, but stop when the requested wait exceeds our
/// budget. Never shorten Retry-After, including an unparsed HTTP date.
async fn get_from<T: DeserializeOwned>(
    http: &reqwest::Client,
    api: &str,
    path: &str,
    params: &[(&str, &str)],
) -> Result<Option<T>> {
    let mut attempt = 0;
    let response = loop {
        let response = http
            .get(format!("{api}{path}"))
            .query(params)
            .header("Accept", "application/json")
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(reqwest::Error::without_url)
            .context("cannot reach LRCLIB")?;
        let retries = if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            RATE_LIMIT_RETRIES
        } else if service_busy(response.status()) {
            SERVICE_RETRIES
        } else {
            0
        };
        let wait = retry_after(response.headers());
        if attempt >= retries || wait > MAX_RETRY_AFTER {
            break response;
        }
        attempt += 1;
        tokio::time::sleep(wait).await;
    };
    let status = response.status();
    if status == reqwest::StatusCode::NOT_FOUND || status == reqwest::StatusCode::BAD_REQUEST {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(RequestFailure {
            status,
            wait: retry_after(response.headers()),
        }
        .into());
    }
    Ok(Some(
        response
            .json()
            .await
            .context("unexpected answer from LRCLIB")?,
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Record {
    track_name: String,
    artist_name: String,
    duration: Option<f64>,
    instrumental: bool,
    synced_lyrics: Option<String>,
    plain_lyrics: Option<String>,
}

impl Record {
    fn synced(&self) -> Option<&str> {
        self.synced_lyrics
            .as_deref()
            .filter(|text| !text.trim().is_empty())
    }

    fn plain(&self) -> Option<&str> {
        self.plain_lyrics
            .as_deref()
            .filter(|text| !text.trim().is_empty())
    }

    fn lyrics(&self) -> Option<Lyrics> {
        if self.instrumental {
            return Some(Lyrics {
                instrumental: true,
                ..Lyrics::default()
            });
        }
        if let Some(synced) = self.synced() {
            let lines = parse_lrc(synced);
            if !lines.is_empty() {
                return Some(Lyrics {
                    lines,
                    synced: true,
                    instrumental: false,
                });
            }
        }
        let plain = self.plain()?;
        Some(Lyrics {
            lines: plain
                .lines()
                .map(|line| Line {
                    at_ms: None,
                    text: line.trim_end().to_string(),
                })
                .collect(),
            synced: false,
            instrumental: false,
        })
    }
}

/// How well a search result fits what is playing; `None` rules it out.
fn score(record: &Record, query: &Query) -> Option<i64> {
    if !loose_match(&record.track_name, &clean_title(&query.title)) {
        return None;
    }
    let mut score = 0;
    if loose_match(&record.artist_name, &clean_artist(&query.artist)) {
        score += 1000;
    }
    if query.duration_ms > 0
        && let Some(duration) = record.duration.filter(|duration| *duration > 0.0)
    {
        let drift = (duration - f64::from(query.duration_ms) / 1000.0).abs();
        if drift > MAX_DRIFT_SECS {
            return None;
        }
        score += ((MAX_DRIFT_SECS - drift) * 10.0) as i64;
    }
    // Timing is the point, so a synced upload wins a tie.
    if record.synced().is_some() {
        score += 200;
    } else if record.plain().is_some() {
        score += 50;
    }
    Some(score)
}

fn pick(records: Vec<Record>, query: &Query) -> Option<Record> {
    let mut best: Option<(i64, Record)> = None;
    for record in records {
        let Some(score) = score(&record, query) else {
            continue;
        };
        if best.as_ref().is_none_or(|(held, _)| score > *held) {
            best = Some((score, record));
        }
    }
    best.map(|(_, record)| record)
}

// ---- names ----------------------------------------------------------------

/// Words a title carries in brackets that a lyrics database does not.
const BRACKET_NOISE: &[&str] = &[
    "remaster",
    "remastered",
    "remix",
    "live",
    "acoustic",
    "version",
    "edit",
    "mix",
    "mono",
    "stereo",
    "deluxe",
    "bonus",
    "expanded",
    "explicit",
    "anniversary",
    "feat",
    "featuring",
    "with",
];

/// What a " - " suffix says when it is not part of the title.
const SUFFIX_NOISE: &[&str] = &[
    "remaster",
    "remastered",
    "radio edit",
    "single version",
    "album version",
    "live",
    "mono",
    "stereo",
    "rerecorded",
    "re-recorded",
];

/// Invisible characters that carry no meaning: a zero-width space, the word
/// joiner and the invisible operators, and a byte order mark. Not the
/// zero-width joiner or non-joiner, which hold emoji sequences and Indic
/// and Persian words together.
fn is_disposable(c: char) -> bool {
    matches!(c, '\u{200b}' | '\u{2060}'..='\u{2064}' | '\u{feff}')
}

/// Whether `text` contains `phrase` as whole words, case-insensitively.
fn has_phrase(text: &str, phrase: &str) -> bool {
    let words: Vec<String> = text
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric() && c != '-')
        .filter(|word| !word.is_empty())
        .map(|word| word.trim_matches('-').to_string())
        .collect();
    let wanted: Vec<&str> = phrase.split(' ').collect();
    words
        .windows(wanted.len())
        .any(|window| window.iter().zip(&wanted).all(|(a, b)| a == b))
}

/// Strips what a player adds to a title and a database leaves out:
/// "(Remastered 2011)", " - Live at Wembley", "feat. Someone".
pub fn clean_title(title: &str) -> String {
    let original: String = title.chars().filter(|c| !is_disposable(*c)).collect();
    let mut cleaned = String::with_capacity(original.len());
    let mut rest = original.as_str();
    while let Some(open) = rest.find(['(', '[']) {
        let closer = if rest[open..].starts_with('(') {
            ')'
        } else {
            ']'
        };
        let Some(close) = rest[open..].find(closer) else {
            break;
        };
        let inner = &rest[open + 1..open + close];
        let noisy = BRACKET_NOISE.iter().any(|word| has_phrase(inner, word));
        if noisy {
            cleaned.push_str(rest[..open].trim_end());
        } else {
            cleaned.push_str(&rest[..open + close + 1]);
        }
        rest = &rest[open + close + 1..];
    }
    cleaned.push_str(rest);
    let mut cleaned = cleaned.trim().to_string();
    // " - Remastered 2009" and friends, from the first dash whose tail is
    // noise; a dash inside a real title stays.
    let mut cut = None;
    for (index, _) in cleaned.match_indices(" - ") {
        let tail = &cleaned[index + 3..];
        if SUFFIX_NOISE.iter().any(|phrase| has_phrase(tail, phrase))
            || tail
                .split_whitespace()
                .next()
                .is_some_and(|word| word.len() == 4 && word.chars().all(|c| c.is_ascii_digit()))
                && has_phrase(tail, "version")
        {
            cut = Some(index);
            break;
        }
    }
    if let Some(index) = cut {
        cleaned.truncate(index);
    }
    let cleaned = strip_featuring(cleaned.trim());
    if cleaned.is_empty() {
        original.trim().to_string()
    } else {
        cleaned
    }
}

/// Everything from a standalone "feat", "ft", or "featuring" on.
fn strip_featuring(text: &str) -> String {
    // The marker is looked for in a lower-cased copy and the cut is made in
    // `text`, and lower casing does not preserve length: Turkish 'İ' becomes
    // two characters and one byte longer, capital sharp s one byte shorter.
    // An offset measured in the copy therefore means somewhere else in the
    // title -- letters kept that should have gone, or, when it lands inside a
    // character, a panic. `starts` carries every offset in the copy back to
    // the same place in `text`, so no offset is ever used in the string it
    // was not measured in.
    let mut lower = String::with_capacity(text.len());
    let mut starts: Vec<usize> = Vec::with_capacity(text.len() + 1);
    for (at, character) in text.char_indices() {
        for lowered in character.to_lowercase() {
            for _ in 0..lowered.len_utf8() {
                starts.push(at);
            }
            lower.push(lowered);
        }
    }
    starts.push(text.len());
    let mut cut = None;
    for marker in ["featuring", "feat", "ft"] {
        let mut from = 0;
        while let Some(found) = lower[from..].find(marker) {
            let start = from + found;
            let end = start + marker.len();
            let before = lower[..start].trim_end_matches(['-', '(']).trim_end();
            let preceded = before.len() < start && !before.is_empty();
            let followed = lower[end..]
                .strip_prefix('.')
                .unwrap_or(&lower[end..])
                .starts_with(' ');
            if preceded && followed {
                let at = before.len();
                cut = Some(cut.map_or(at, |held: usize| held.min(at)));
                break;
            }
            from = end;
        }
    }
    match cut {
        Some(at) => text[..starts[at]].trim().to_string(),
        None => text.trim().to_string(),
    }
}

/// Players report collaborations in ways a database does not file them, and
/// LRCLIB itself sometimes stores "TOOL;Tool" for one artist.
pub fn clean_artist(artist: &str) -> String {
    let original: String = artist.chars().filter(|c| !is_disposable(*c)).collect();
    let cleaned = strip_featuring(&original);
    let cleaned = cleaned.split(';').next().unwrap_or_default().trim();
    if cleaned.is_empty() {
        original.trim().to_string()
    } else {
        cleaned.to_string()
    }
}

/// Lowercase, accents folded, punctuation gone, one space between words.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut space = false;
    for c in text.chars() {
        let folded = fold(c);
        if folded == '\'' || folded == '’' || folded == '`' {
            continue;
        }
        if folded == '&' {
            for word in [' ', 'a', 'n', 'd', ' '] {
                push_normalized(&mut out, &mut space, word);
            }
            continue;
        }
        push_normalized(&mut out, &mut space, folded);
    }
    out.trim().to_string()
}

fn push_normalized(out: &mut String, space: &mut bool, c: char) {
    if c.is_alphanumeric() {
        out.extend(c.to_lowercase());
        *space = false;
    } else if !*space {
        out.push(' ');
        *space = true;
    }
}

/// The plain letter behind the Latin accents titles most often carry.
fn fold(c: char) -> char {
    match c {
        'À'..='Å' | 'à'..='å' => 'a',
        'Ç' | 'ç' => 'c',
        'È'..='Ë' | 'è'..='ë' => 'e',
        'Ì'..='Ï' | 'ì'..='ï' => 'i',
        'Ñ' | 'ñ' => 'n',
        'Ò'..='Ö' | 'Ø' | 'ò'..='ö' | 'ø' => 'o',
        'Ù'..='Ü' | 'ù'..='ü' => 'u',
        'Ý' | 'ý' | 'ÿ' => 'y',
        'ß' => 's',
        _ => c,
    }
}

fn loose_match(left: &str, right: &str) -> bool {
    let a = normalize(left);
    let b = normalize(right);
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.contains(&b) || b.contains(&a)
}

/// Lyrics from text a file holds: timed when its lines carry LRC stamps,
/// plain lines otherwise. `None` for text without words.
pub fn from_text(text: &str) -> Option<Lyrics> {
    if text.trim().is_empty() {
        return None;
    }
    let timed = parse_lrc(text);
    if !timed.is_empty() {
        return Some(Lyrics {
            lines: timed,
            synced: true,
            instrumental: false,
        });
    }
    Some(Lyrics {
        lines: text
            .trim()
            .lines()
            .map(|line| Line {
                at_ms: None,
                text: line.trim_end().to_string(),
            })
            .collect(),
        synced: false,
        instrumental: false,
    })
}

// ---- LRC ------------------------------------------------------------------

/// Parses `[mm:ss.xx]` lines. A line may open with several stamps when the
/// same words repeat; tags such as `[ar:...]` carry no digits and are
/// skipped. The result is sorted by time.
pub fn parse_lrc(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim_start();
        let mut times = Vec::new();
        while let Some(stamp) = leading_stamp(rest) {
            times.push(stamp.0);
            rest = &rest[stamp.1..];
        }
        if times.is_empty() {
            continue;
        }
        let body = rest.trim();
        for at_ms in times {
            lines.push(Line {
                at_ms: Some(at_ms),
                text: body.to_string(),
            });
        }
    }
    lines.sort_by_key(|line| line.at_ms);
    lines
}

/// A timestamp at the head of `text`: its milliseconds and its length.
fn leading_stamp(text: &str) -> Option<(u32, usize)> {
    let inner = text.strip_prefix('[')?;
    let close = inner.find(']')?;
    let stamp = &inner[..close];
    let (minutes, seconds) = stamp.split_once(':')?;
    let (seconds, fraction) = match seconds.find(['.', ':']) {
        Some(dot) => (&seconds[..dot], Some(&seconds[dot + 1..])),
        None => (seconds, None),
    };
    let minutes: u32 = minutes.parse().ok()?;
    let seconds: u32 = seconds.parse().ok()?;
    let fraction_ms = match fraction {
        Some(digits) if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) => {
            let value: u32 = digits.chars().take(3).collect::<String>().parse().ok()?;
            value * 10u32.pow(3u32.saturating_sub(digits.len().min(3) as u32))
        }
        Some(_) => return None,
        None => 0,
    };
    Some((minutes * 60_000 + seconds * 1_000 + fraction_ms, close + 2))
}

// ---- cache ------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct Cached {
    found: Option<Lyrics>,
}

fn cache_key(query: &Query) -> String {
    let digest = Sha1::digest(
        format!(
            "{}|{}|{}|{}",
            query.artist, query.title, query.album, query.duration_ms
        )
        .as_bytes(),
    );
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn read_cache(path: &PathBuf) -> Option<Option<Lyrics>> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    if modified.elapsed().unwrap_or(CACHE_LIFETIME) >= CACHE_LIFETIME {
        return None;
    }
    read_cache_contents(path)
}

fn read_cache_contents(path: &Path) -> Option<Option<Lyrics>> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str::<Cached>(&text)
        .ok()
        .map(|cached| cached.found)
}

fn write_cache(path: &Path, found: &Option<Lyrics>) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(text) = serde_json::to_string(&Cached {
        found: found.clone(),
    }) {
        let _ = std::fs::write(path, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A local LRCLIB that gives each request, in turn, one of `answers`.
    async fn lrclib(
        answers: Vec<impl Into<String>>,
    ) -> (String, tokio::task::JoinHandle<Vec<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let answers: Vec<String> = answers.into_iter().map(Into::into).collect();
        let server = tokio::spawn(async move {
            let mut paths = Vec::new();
            for answer in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = [0u8; 4096];
                let len = socket.read(&mut bytes).await.unwrap();
                assert!(len > 0);
                paths.push(
                    String::from_utf8_lossy(&bytes[..len])
                        .split_whitespace()
                        .nth(1)
                        .unwrap()
                        .split('?')
                        .next()
                        .unwrap()
                        .to_owned(),
                );
                socket.write_all(answer.as_bytes()).await.unwrap();
            }
            paths
        });
        (format!("http://{address}"), server)
    }

    const LIMITED: &str = "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
    const UNAVAILABLE: &str = "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";

    fn answer(body: &str) -> String {
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn outage_query() -> Query {
        Query {
            artist: "Artist".into(),
            title: "Song".into(),
            album: "Album".into(),
            duration_ms: 120_000,
        }
    }

    #[tokio::test]
    async fn search_recovers_when_the_exact_lookup_stays_unavailable() {
        let found = answer(
            r#"[{"trackName":"Song","artistName":"Artist","duration":120,"syncedLyrics":"[00:01.00] A test line"}]"#,
        );
        let (api, server) =
            lrclib(vec![UNAVAILABLE.to_owned(), UNAVAILABLE.to_owned(), found]).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let lyrics = lookup(&http, &api, &outage_query()).await.unwrap().unwrap();
        assert!(lyrics.synced);
        assert_eq!(lyrics.lines[0].text, "A test line");
        assert_eq!(server.await.unwrap(), ["/get", "/get", "/search"]);
    }

    #[tokio::test]
    async fn a_short_503_is_retried_before_search() {
        let found = answer(r#"{"plainLyrics":"A test line"}"#);
        let (api, server) = lrclib(vec![UNAVAILABLE.to_owned(), found]).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(
            lookup(&http, &api, &outage_query())
                .await
                .unwrap()
                .is_some()
        );
        assert_eq!(server.await.unwrap(), ["/get", "/get"]);
    }

    #[tokio::test]
    async fn an_empty_search_after_a_failed_exact_lookup_is_not_a_cached_miss() {
        let (api, server) = lrclib(vec![
            UNAVAILABLE.to_owned(),
            UNAVAILABLE.to_owned(),
            answer("[]"),
        ])
        .await;
        let root = std::env::temp_dir().join(format!("resonix-lyrics-miss-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        assert!(
            fetch_from(&http, &api, &root, &outage_query())
                .await
                .is_err()
        );
        assert!(
            !root
                .join(format!("{}.json", cache_key(&outage_query())))
                .exists()
        );
        assert_eq!(server.await.unwrap(), ["/get", "/get", "/search"]);
    }

    #[tokio::test]
    async fn outages_keep_old_lyrics_without_renewing_their_cache_or_reusing_old_misses() {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let root =
            std::env::temp_dir().join(format!("resonix-lyrics-stale-{}", std::process::id()));
        let path = root.join(format!("{}.json", cache_key(&outage_query())));
        for found in [from_text("[00:01.00] A test line"), None] {
            write_cache(&path, &found);
            let stale = std::time::SystemTime::now() - CACHE_LIFETIME - Duration::from_secs(60);
            std::fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_times(std::fs::FileTimes::new().set_modified(stale))
                .unwrap();
            assert!(read_cache(&path).is_none());
            let (api, server) = lrclib(vec![UNAVAILABLE; 4]).await;
            let result = fetch_from(&http, &api, &root, &outage_query()).await;
            if found.is_some() {
                assert_eq!(result.unwrap().unwrap().lines[0].text, "A test line");
            } else {
                assert!(result.is_err());
            }
            assert!(
                std::fs::metadata(&path)
                    .unwrap()
                    .modified()
                    .unwrap()
                    .elapsed()
                    .unwrap()
                    > CACHE_LIFETIME
            );
            assert_eq!(
                server.await.unwrap(),
                ["/get", "/get", "/search", "/search"]
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_long_retry_after_is_not_shortened_or_bypassed_by_search() {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        for wait in ["60", "Thu, 29 Oct 2099 12:00:00 GMT"] {
            let response = format!(
                "HTTP/1.1 503 Service Unavailable\r\nRetry-After: {wait}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let (api, server) = lrclib(vec![response]).await;
            let result =
                tokio::time::timeout(Duration::from_secs(1), lookup(&http, &api, &outage_query()))
                    .await
                    .unwrap();
            assert!(result.unwrap_err().to_string().contains("503"));
            assert_eq!(server.await.unwrap(), ["/get"]);
        }
    }

    #[tokio::test]
    async fn a_busy_lrclib_is_asked_again_when_it_says() {
        let found = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]";
        let (api, server) = lrclib(vec![LIMITED, LIMITED, found]).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let answer = get_from::<Vec<Record>>(&http, &api, "/search", &[]).await;
        assert!(matches!(answer, Ok(Some(records)) if records.is_empty()));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn a_lrclib_that_stays_busy_is_an_error() {
        let answers = vec![LIMITED; RATE_LIMIT_RETRIES as usize + 1];
        let (api, server) = lrclib(answers).await;
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let answer = get_from::<Vec<Record>>(&http, &api, "/search", &[]).await;
        let error = answer.expect_err("still limited");
        assert!(error.to_string().contains("429"), "{error}");
        server.await.unwrap();
    }

    #[test]
    fn a_featuring_is_cut_where_it_starts_whatever_the_case_costs() {
        // The cut is found in a lower-cased copy and applied to the original,
        // and lower casing is not always the same number of bytes. Turkish
        // 'İ' grows by one byte, so every offset past it points one byte too
        // far into the title, and the letters between are kept.
        assert_eq!(
            clean_title("\u{130}\u{130} feat. Someone"),
            "\u{130}\u{130}"
        );
        assert_eq!(clean_artist("\u{130}zel feat. Someone"), "\u{130}zel");

        // Capital sharp s shrinks by one, so the offset points one byte SHORT
        // -- and one byte short of the end of a character is a panic.
        assert_eq!(
            clean_title("\u{1e9e} caf\u{e9} feat. Someone"),
            "\u{1e9e} caf\u{e9}"
        );

        // The ASCII case, which already worked, still does.
        assert_eq!(clean_title("Song feat. Someone"), "Song");
        assert_eq!(clean_title("Song ft. Someone"), "Song");
        assert_eq!(clean_artist("Artist featuring Other"), "Artist");
    }

    #[test]
    fn titles_lose_what_a_database_leaves_out() {
        assert_eq!(clean_title("Song (Remastered 2011)"), "Song");
        assert_eq!(clean_title("Song - Live at Wembley"), "Song");
        assert_eq!(clean_title("Song - 2009 Remaster"), "Song");
        assert_eq!(clean_title("Song (feat. Someone)"), "Song");
        assert_eq!(clean_title("Song feat. Someone"), "Song");
        assert_eq!(clean_title("Song ft. Someone"), "Song");
        assert_eq!(clean_title("Song (Part One)"), "Song (Part One)");
        assert_eq!(clean_title("Hyphen - Ated"), "Hyphen - Ated");
        assert_eq!(clean_title("(Remastered)"), "(Remastered)", "never empty");
        assert_eq!(clean_title("Feat\u{200b}ure"), "Feature");
    }

    #[test]
    fn artists_keep_their_first_name() {
        assert_eq!(clean_artist("TOOL;Tool"), "TOOL");
        assert_eq!(clean_artist("Artist feat. Guest"), "Artist");
        assert_eq!(clean_artist("Artist (feat. Guest)"), "Artist");
        assert_eq!(clean_artist("Beyoncé"), "Beyoncé");
    }

    #[test]
    fn matching_is_loose_about_case_accents_and_punctuation() {
        assert!(loose_match("Beyoncé", "beyonce"));
        assert!(loose_match("Rock & Roll", "rock and roll"));
        assert!(loose_match("Don't Stop", "dont stop"));
        assert!(loose_match("Song (Live)", "Song"));
        assert!(!loose_match("Something", "Else"));
        assert!(!loose_match("", "Else"));
    }

    fn record(track: &str, artist: &str, duration: f64, synced: bool) -> Record {
        Record {
            track_name: track.into(),
            artist_name: artist.into(),
            duration: Some(duration),
            instrumental: false,
            synced_lyrics: synced.then(|| "[00:01.00] a".to_string()),
            plain_lyrics: Some("a".to_string()),
        }
    }

    #[test]
    fn the_closest_length_wins_and_synced_breaks_ties() {
        let query = Query {
            artist: "Artist".into(),
            title: "Song".into(),
            album: String::new(),
            duration_ms: 200_000,
        };
        let picked = pick(
            vec![
                record("Song", "Artist", 260.0, true),
                record("Song", "Artist", 201.0, false),
                record("Song", "Artist", 202.0, true),
                record("Other", "Artist", 200.0, true),
            ],
            &query,
        )
        .unwrap();
        assert_eq!(picked.duration, Some(202.0));
        assert!(pick(vec![record("Song", "Artist", 400.0, true)], &query).is_none());
    }

    #[test]
    fn lrc_lines_parse_and_sort() {
        let lines = parse_lrc(
            "[ar:Someone]\n[00:12.50]First\n[00:05]Early\n[01:00.1][02:00.123]Twice\n\nNo stamp\n",
        );
        let times: Vec<u32> = lines.iter().filter_map(|line| line.at_ms).collect();
        assert_eq!(times, vec![5_000, 12_500, 60_100, 120_123]);
        assert_eq!(lines[0].text, "Early");
        assert_eq!(lines[2].text, "Twice");
        assert_eq!(lines[3].text, "Twice");
    }

    #[test]
    fn the_active_line_is_the_last_one_started() {
        let lyrics = Lyrics {
            lines: parse_lrc("[00:05]a\n[00:10]b\n[00:15]c"),
            synced: true,
            instrumental: false,
        };
        assert_eq!(lyrics.active_line(0), None);
        assert_eq!(lyrics.active_line(5_000), Some(0));
        assert_eq!(lyrics.active_line(12_000), Some(1));
        assert_eq!(lyrics.active_line(99_000), Some(2));
        let plain = Lyrics {
            lines: vec![Line::default()],
            synced: false,
            instrumental: false,
        };
        assert_eq!(plain.active_line(5_000), None);
    }

    #[test]
    fn records_turn_into_lyrics() {
        let mut instrumental = record("Song", "Artist", 100.0, false);
        instrumental.instrumental = true;
        assert!(instrumental.lyrics().unwrap().instrumental);
        let synced = record("Song", "Artist", 100.0, true).lyrics().unwrap();
        assert!(synced.synced);
        let plain = record("Song", "Artist", 100.0, false).lyrics().unwrap();
        assert!(!plain.synced);
        assert_eq!(plain.lines.len(), 1);
        let nothing = Record::default();
        assert!(nothing.lyrics().is_none());
    }

    #[test]
    fn ttml_parses_syllables_translations_and_transliterations() {
        let xml = r#"<tt xmlns="http://www.w3.org/ns/ttml" xml:lang="ja"><head><metadata><iTunesMetadata><translations><translation xml:lang="en"><text for="L1">Hello world</text></translation></translations><transliterations><transliteration xml:lang="ja-Latn"><text for="L1">kon nichiwa</text></transliteration></transliterations></iTunesMetadata></metadata></head><body dur="12.0"><div>
<p begin="1.0" end="3.0" itunes:key="L1"><span begin="1.0" end="1.5">When </span><span begin="1.5" end="2.5">you're</span><span ttm:role="x-bg"><span begin="2.5" end="3.0">(oh)</span></span></p>
<p begin="4.0" end="5.0" itunes:key="L2">Line two</p></div></body></tt>"#;
        let src = parse_ttml_source(LyricsProvider::BetterLyrics, xml).expect("ttml");
        assert_eq!(src.sync, SyncKind::Syllable);
        assert_eq!(src.language.as_deref(), Some("ja"));
        assert_eq!(src.lines.len(), 2);
        assert_eq!(src.lines[0].parts.len(), 3);
        assert_eq!(src.lines[0].parts[0].start_ms, 1000);
        assert_eq!(src.lines[0].parts[0].dur_ms, 500);
        assert!(src.lines[0].parts[2].bg);
        assert_eq!(src.lines[0].translation.as_deref(), Some("Hello world"));
        assert_eq!(src.lines[0].romanization.as_deref(), Some("kon nichiwa"));
        assert_eq!(src.lines[1].text, "Line two");
    }

    #[test]
    fn parse_sse_extracts_better_lyrics_and_binilyrics_and_lrclib() {
        let sse = concat!(
            "event: metadata\n",
            "data: {\"duration\":120,\"song\":\"Song\",\"artist\":\"Artist\"}\n\n",
            "event: lyrics\n",
            "data: {\"provider\":\"golyrics\",\"results\":{\"lyrics\":{\"ttml\":\"<tt><body dur=\\\"10.0\\\"><div><p begin=\\\"1.0\\\" end=\\\"2.0\\\"><span begin=\\\"1.0\\\" end=\\\"1.5\\\">Hi </span><span begin=\\\"1.5\\\" end=\\\"2.0\\\">all</span></p></div></body></tt>\"}}}\n\n",
            "event: lyrics\n",
            "data: {\"provider\":\"lrclib\",\"results\":{\"synced\":\"[00:01.00] Hi all\"}}\n\n",
            "event: done\n",
            "data: {}\n\n",
        );
        let parsed = parse_better_lyrics_sse(sse);
        assert!(parsed.iter().any(|s| s.provider == LyricsProvider::BetterLyrics && s.sync == SyncKind::Syllable));
        assert!(
            parsed
                .iter()
                .any(|s| s.provider == LyricsProvider::Lrclib && s.sync == SyncKind::Line)
        );
    }
}

// ---- Multi-provider & TTML / Translation helpers ----------------------------

const BETTER_LYRICS_PROXY: &str = "https://ytm-rs-lyrics.grapedjuice.workers.dev/v2/lyrics";
const UNISON_LYRICS_URL: &str = "https://unison.betterlyrics.org/lyrics";
const UNISON_TRANSLATE_URL: &str = "https://unison.betterlyrics.org/translate";
const GOOGLE_TRANSLATE_ENDPOINTS: [(&str, &str); 2] = [
    ("https://translate.googleapis.com/translate_a/single", "gtx"),
    (
        "https://clients5.google.com/translate_a/single",
        "dict-chrome-ex",
    ),
];
const TRANSLATE_SEP: &str = "\n\n;\n\n";

#[derive(Serialize, Deserialize)]
struct CachedSources {
    sources: Vec<LyricsSource>,
}

/// Fetches all available lyrics providers for a track (Better Lyrics, BiniLyrics,
/// Unison, LRCLib, YouTube Music), sorted best sync first and cached on disk.
pub async fn fetch_all_sources(
    http: &reqwest::Client,
    cache_dir: &Path,
    query: &Query,
    video_id: Option<&str>,
    youtube_plain: Option<String>,
) -> Vec<LyricsSource> {
    let key = format!("{}|{}", video_id.unwrap_or(""), cache_key(query));
    let cache_hash: String = Sha1::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let cache_path = cache_dir
        .join("sources_v2")
        .join(format!("{cache_hash}.json"));
    if let Ok(modified) = std::fs::metadata(&cache_path).and_then(|m| m.modified())
        && modified.elapsed().unwrap_or(CACHE_LIFETIME) < CACHE_LIFETIME
        && let Ok(text) = std::fs::read_to_string(&cache_path)
        && let Ok(cached) = serde_json::from_str::<CachedSources>(&text)
        && !cached.sources.is_empty()
    {
        return cached.sources;
    }

    let (sse_res, unison_res, lrc_res) = tokio::join!(
        fetch_better_lyrics_sse(http, query, video_id),
        fetch_unison_lyrics(http, query, video_id),
        fetch_from(http, API, cache_dir, query),
    );

    let mut sources: Vec<LyricsSource> = Vec::new();
    if let Ok(list) = sse_res {
        for s in list {
            push_best_provider(&mut sources, s);
        }
    }
    if let Ok(Some(unison)) = unison_res {
        push_best_provider(&mut sources, unison);
    }
    if !sources.iter().any(|s| s.provider == LyricsProvider::Lrclib)
        && let Ok(Some(lrc)) = lrc_res
        && let Some(src) = LyricsSource::from_legacy(LyricsProvider::Lrclib, &lrc)
    {
        push_best_provider(&mut sources, src);
    }
    if let Some(yt_text) = youtube_plain
        && !yt_text.trim().is_empty()
    {
        let lines: Vec<RichLine> = yt_text
            .trim()
            .lines()
            .map(|l| RichLine {
                at_ms: None,
                dur_ms: 0,
                text: l.trim_end().to_string(),
                parts: Vec::new(),
                instrumental: false,
                translation: None,
                romanization: None,
            })
            .collect();
        if !lines.is_empty() {
            push_best_provider(
                &mut sources,
                LyricsSource {
                    provider: LyricsProvider::YouTubeMusic,
                    sync: SyncKind::Unsynced,
                    language: None,
                    lines,
                },
            );
        }
    }

    sources.sort_by_key(|s| {
        let p_idx = LyricsProvider::ALL
            .iter()
            .position(|&p| p == s.provider)
            .unwrap_or(99);
        (s.sync, p_idx)
    });

    if !sources.is_empty() {
        if let Some(parent) = cache_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(&CachedSources {
            sources: sources.clone(),
        }) {
            let _ = std::fs::write(&cache_path, json);
        }
    }
    sources
}

fn push_best_provider(list: &mut Vec<LyricsSource>, candidate: LyricsSource) {
    if candidate.lines.is_empty() {
        return;
    }
    if let Some(existing) = list.iter_mut().find(|s| s.provider == candidate.provider) {
        if candidate.sync < existing.sync
            || (candidate.sync == existing.sync && candidate.lines.len() > existing.lines.len())
        {
            *existing = candidate;
        }
    } else {
        list.push(candidate);
    }
}

async fn fetch_better_lyrics_sse(
    http: &reqwest::Client,
    query: &Query,
    video_id: Option<&str>,
) -> Result<Vec<LyricsSource>> {
    let Some(vid) = video_id.filter(|v| !v.is_empty()) else {
        return Ok(Vec::new());
    };
    let mut form: Vec<(&str, String)> = vec![("videoId", vid.to_string())];
    let title = clean_title(&query.title);
    let artist = clean_artist(&query.artist);
    if !title.is_empty() {
        form.push(("song", title));
    }
    if !artist.is_empty() {
        form.push(("artist", artist));
    }
    if query.duration_ms > 0 {
        form.push(("duration", (query.duration_ms / 1000).to_string()));
    }
    if !query.album.trim().is_empty() {
        form.push(("album", query.album.trim().to_string()));
    }
    form.push(("alwaysFetchMetadata", "false".to_string()));

    let resp = http
        .post(BETTER_LYRICS_PROXY)
        .header(
            reqwest::header::USER_AGENT,
            concat!("Resonix/", env!("CARGO_PKG_VERSION")),
        )
        .form(&form)
        .timeout(Duration::from_secs(12))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok(Vec::new());
    }
    let body = resp.text().await?;
    Ok(parse_better_lyrics_sse(&body))
}

fn parse_better_lyrics_sse(body: &str) -> Vec<LyricsSource> {
    let mut out = Vec::new();
    for block in body.split("\n\n").flat_map(|b| b.split("\r\n\r\n")) {
        let mut data = String::new();
        for line in block.lines() {
            if let Some(d) = line.strip_prefix("data:") {
                data.push_str(d.trim());
            }
        }
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(&data) else {
            continue;
        };
        let r = &v["results"];
        match v["provider"].as_str().unwrap_or_default() {
            "golyrics" => {
                let ttml = r["lyrics"]
                    .as_str()
                    .map(|raw| {
                        serde_json::from_str::<serde_json::Value>(raw)
                            .ok()
                            .and_then(|j| j["ttml"].as_str().map(str::to_owned))
                            .unwrap_or_else(|| raw.to_string())
                    })
                    .or_else(|| r["lyrics"]["ttml"].as_str().map(str::to_owned));
                if let Some(xml) = ttml
                    && let Some(src) = parse_ttml_source(LyricsProvider::BetterLyrics, &xml)
                {
                    push_best_provider(&mut out, src);
                }
            }
            "binimum" => {
                if let Some(raw) = r["lyrics"].as_str()
                    && let Some(mut src) = parse_ttml_source(LyricsProvider::BiniLyrics, raw)
                {
                    if r["timingType"].as_str() == Some("line") && src.sync == SyncKind::Syllable {
                        src.sync = SyncKind::Line;
                    }
                    push_best_provider(&mut out, src);
                }
            }
            "lrclib" => {
                if let Some(t) = r["synced"].as_str().filter(|s| !s.trim().is_empty()) {
                    let parsed = parse_lrc(t);
                    if !parsed.is_empty() {
                        let legacy = Lyrics {
                            lines: parsed,
                            synced: true,
                            instrumental: false,
                        };
                        if let Some(src) =
                            LyricsSource::from_legacy(LyricsProvider::Lrclib, &legacy)
                        {
                            push_best_provider(&mut out, src);
                        }
                    }
                } else if let Some(t) = r["plain"].as_str().filter(|s| !s.trim().is_empty())
                    && let Some(legacy) = from_text(t)
                    && let Some(src) = LyricsSource::from_legacy(LyricsProvider::Lrclib, &legacy)
                {
                    push_best_provider(&mut out, src);
                }
            }
            _ => {}
        }
    }
    out
}

async fn fetch_unison_lyrics(
    http: &reqwest::Client,
    query: &Query,
    video_id: Option<&str>,
) -> Result<Option<LyricsSource>> {
    let Some(vid) = video_id.filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let mut params = vec![
        ("v", vid.to_string()),
        ("song", clean_title(&query.title)),
        ("artist", clean_artist(&query.artist)),
        ("duration", (query.duration_ms / 1000).to_string()),
    ];
    if !query.album.trim().is_empty() {
        params.push(("album", query.album.trim().to_string()));
    }
    let resp = http
        .get(UNISON_LYRICS_URL)
        .query(&params)
        .timeout(Duration::from_secs(8))
        .send()
        .await?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let v: serde_json::Value = resp.json().await?;
    let data = &v["data"];
    let (Some(format), Some(text)) = (data["format"].as_str(), data["lyrics"].as_str()) else {
        return Ok(None);
    };
    let parsed = match format {
        "ttml" => parse_ttml_source(LyricsProvider::Unison, text),
        "lrc" => {
            from_text(text).and_then(|l| LyricsSource::from_legacy(LyricsProvider::Unison, &l))
        }
        "plain" => from_text(text).and_then(|mut l| {
            l.synced = false;
            LyricsSource::from_legacy(LyricsProvider::Unison, &l)
        }),
        _ => None,
    };
    Ok(parsed)
}

pub fn parse_ttml_source(provider: LyricsProvider, raw: &str) -> Option<LyricsSource> {
    let src = raw.replace("\\\"", "\"");
    let language =
        find_tag_attr(&src, "tt", "lang").or_else(|| find_tag_attr(&src, "body", "lang"));
    let translations = parse_itunes_extras(&src, "translations", "translation");
    let transliterations = parse_itunes_extras(&src, "transliterations", "transliteration");

    let mut lines = Vec::new();
    let mut any_syllables = false;
    let mut rest = src.as_str();
    while let Some(p_start) = find_open_tag(rest, "p") {
        let after_lt = &rest[p_start..];
        let Some(gt) = after_lt.find('>') else {
            break;
        };
        let attrs = &after_lt[..gt];
        let body_start = &after_lt[gt + 1..];
        let Some(p_end) = find_close_tag(body_start, "p") else {
            break;
        };
        let inner = &body_start[..p_end];
        rest = &body_start[p_end..];

        let Some(begin_str) = extract_attr(attrs, "begin") else {
            continue;
        };
        let start_ms = parse_ttml_time(begin_str);
        let end_ms = extract_attr(attrs, "end").map_or(start_ms, parse_ttml_time);
        let key = extract_attr(attrs, "key");

        let (parts, text) = parse_p_inner(inner);
        let trimmed = text.trim();
        let placeholder_only = !trimmed.is_empty()
            && trimmed.chars().all(|c| {
                matches!(c, '.' | '·' | '•' | '-' | '_' | '~' | '*' | '\u{2026}')
                    || c.is_whitespace()
            });
        if trimmed.is_empty() || placeholder_only {
            if end_ms.saturating_sub(start_ms) >= 3_500 {
                lines.push(RichLine {
                    at_ms: Some(start_ms),
                    dur_ms: end_ms.saturating_sub(start_ms),
                    text: String::new(),
                    parts: Vec::new(),
                    instrumental: true,
                    translation: None,
                    romanization: None,
                });
            }
            continue;
        }
        let has_parts = parts.iter().any(|p| p.dur_ms > 0);
        any_syllables |= has_parts;
        let translation = key.and_then(|k| translations.get(k).cloned());
        let romanization = key.and_then(|k| transliterations.get(k).cloned());

        lines.push(RichLine {
            at_ms: Some(start_ms),
            dur_ms: end_ms.saturating_sub(start_ms),
            text: text.trim().to_string(),
            parts: if has_parts { parts } else { Vec::new() },
            instrumental: false,
            translation,
            romanization,
        });
    }

    if lines.is_empty() {
        return None;
    }
    fill_line_durations(&mut lines);
    Some(LyricsSource {
        provider,
        sync: if any_syllables {
            SyncKind::Syllable
        } else {
            SyncKind::Line
        },
        language,
        lines,
    })
}

fn fill_line_durations(lines: &mut [RichLine]) {
    for i in 0..lines.len() {
        if lines[i].dur_ms == 0
            && let Some(start) = lines[i].at_ms
        {
            let next = lines
                .get(i + 1)
                .and_then(|n| n.at_ms)
                .unwrap_or(start + 4000);
            lines[i].dur_ms = next.saturating_sub(start).clamp(500, 12_000);
        }
    }
}

fn parse_p_inner(inner: &str) -> (Vec<SyllablePart>, String) {
    let mut parts = Vec::new();
    let mut full_text = String::new();
    let mut bg_depth = 0usize;
    let mut span_stack: Vec<(Option<(u32, u32)>, bool)> = Vec::new();
    let mut i = 0;
    let bytes = inner.as_bytes();

    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(rel_end) = inner[i..].find('>')
        {
            let tag_str = &inner[i + 1..i + rel_end];
            let trimmed = tag_str.trim();
            if let Some(close_name) = trimmed.strip_prefix('/') {
                if local_tag_name(close_name) == "span"
                    && let Some((_, was_bg)) = span_stack.pop()
                    && was_bg
                {
                    bg_depth = bg_depth.saturating_sub(1);
                }
            } else {
                let name = local_tag_name(trimmed.split_whitespace().next().unwrap_or(""));
                let self_closing = trimmed.ends_with('/');
                if name == "span" && !self_closing {
                    let is_bg = extract_attr(trimmed, "role") == Some("x-bg");
                    if is_bg {
                        bg_depth += 1;
                    }
                    let timing = extract_attr(trimmed, "begin").map(|b| {
                        let start = parse_ttml_time(b);
                        let end = extract_attr(trimmed, "end").map_or(start, parse_ttml_time);
                        (start, end.saturating_sub(start))
                    });
                    span_stack.push((timing, is_bg));
                } else if name == "br" {
                    full_text.push(' ');
                }
            }
            i += rel_end + 1;
            continue;
        }
        let next_tag = inner[i..].find('<').map_or(inner.len(), |n| i + n);
        let raw_seg = &inner[i..next_tag];
        i = next_tag;
        let decoded = unescape_xml(raw_seg);
        let cleaned = if decoded.contains('\n') || decoded.contains('\r') {
            if decoded.trim().is_empty() {
                " ".to_string()
            } else {
                decoded.split_whitespace().collect::<Vec<_>>().join(" ")
            }
        } else {
            decoded
        };
        if cleaned.is_empty() {
            continue;
        }
        full_text.push_str(&cleaned);
        if let Some((Some((start_ms, dur_ms)), _)) = span_stack.last().copied() {
            parts.push(SyllablePart {
                start_ms,
                dur_ms,
                text: cleaned,
                bg: bg_depth > 0,
            });
        } else if let Some(prev) = parts.last_mut()
            && cleaned.trim().is_empty()
        {
            prev.text.push_str(&cleaned);
        }
    }
    (parts, full_text)
}

fn parse_itunes_extras(
    src: &str,
    container_tag: &str,
    item_tag: &str,
) -> std::collections::HashMap<String, String> {
    let mut map = std::collections::HashMap::new();
    let Some(c_start) = find_open_tag(src, container_tag) else {
        return map;
    };
    let slice = &src[c_start..];
    let Some(c_end) = find_close_tag(slice, container_tag) else {
        return map;
    };
    let mut area = &slice[..c_end];
    while let Some(i_start) = find_open_tag(area, item_tag) {
        let item_area = &area[i_start..];
        let Some(i_end) = find_close_tag(item_area, item_tag) else {
            break;
        };
        let block = &item_area[..i_end];
        area = &item_area[i_end..];
        let mut t_rest = block;
        while let Some(t_start) = find_open_tag(t_rest, "text") {
            let t_slice = &t_rest[t_start..];
            let Some(gt) = t_slice.find('>') else {
                break;
            };
            let t_attrs = &t_slice[..gt];
            let after_gt = &t_slice[gt + 1..];
            let Some(t_end) = find_close_tag(after_gt, "text") else {
                break;
            };
            if let Some(key) = extract_attr(t_attrs, "for") {
                let plain = strip_xml_tags(&after_gt[..t_end]);
                if !plain.is_empty() {
                    map.entry(key.to_string()).or_insert(plain);
                }
            }
            t_rest = &after_gt[t_end..];
        }
    }
    map
}

fn find_open_tag(src: &str, tag: &str) -> Option<usize> {
    let mut idx = 0;
    while let Some(pos) = src[idx..].find('<') {
        let abs = idx + pos;
        let rest = &src[abs + 1..];
        if !rest.starts_with('/') && !rest.starts_with('?') && !rest.starts_with('!') {
            let name_token = rest
                .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .next()
                .unwrap_or("");
            if local_tag_name(name_token) == tag {
                return Some(abs);
            }
        }
        idx = abs + 1;
    }
    None
}

fn find_close_tag(src: &str, tag: &str) -> Option<usize> {
    let mut idx = 0;
    while let Some(pos) = src[idx..].find("</") {
        let abs = idx + pos;
        let rest = &src[abs + 2..];
        let name_token = rest
            .split(|c: char| c.is_whitespace() || c == '>')
            .next()
            .unwrap_or("");
        if local_tag_name(name_token) == tag {
            return Some(abs);
        }
        idx = abs + 2;
    }
    None
}

fn find_tag_attr(src: &str, tag: &str, attr_name: &str) -> Option<String> {
    let start = find_open_tag(src, tag)?;
    let end = src[start..].find('>')?;
    extract_attr(&src[start..start + end], attr_name).map(str::to_string)
}

fn extract_attr<'a>(attrs: &'a str, name: &str) -> Option<&'a str> {
    let mut rest = attrs;
    while let Some(eq) = rest.find('=') {
        let before = rest[..eq].trim_end();
        let attr_token = before
            .rsplit(|c: char| c.is_whitespace() || c == '<')
            .next()
            .unwrap_or("");
        let after_eq = rest[eq + 1..].trim_start();
        if let Some(quote) = after_eq.chars().next().filter(|&q| q == '"' || q == '\'') {
            let val_start = &after_eq[1..];
            if let Some(close) = val_start.find(quote) {
                let val = &val_start[..close];
                if local_tag_name(attr_token) == name {
                    return Some(val);
                }
                rest = &val_start[close + 1..];
                continue;
            }
        }
        rest = after_eq;
    }
    None
}

fn local_tag_name(s: &str) -> &str {
    s.rsplit(':').next().unwrap_or(s).trim()
}

fn strip_xml_tags(raw: &str) -> String {
    let mut out = String::new();
    let mut inside = false;
    for ch in raw.chars() {
        match ch {
            '<' => inside = true,
            '>' => inside = false,
            _ if !inside => out.push(ch),
            _ => {}
        }
    }
    unescape_xml(&out)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn unescape_xml(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&#39;", "'")
}

fn parse_ttml_time(raw: &str) -> u32 {
    let t = raw.trim();
    if t.is_empty() {
        return 0;
    }
    if let Some(ms) = t.strip_suffix("ms") {
        return ms.trim().parse::<f64>().unwrap_or(0.0).max(0.0) as u32;
    }
    if let Some(secs) = t.strip_suffix('s') {
        return (secs.trim().parse::<f64>().unwrap_or(0.0) * 1000.0).max(0.0) as u32;
    }
    let parts: Vec<&str> = t.split(':').collect();
    let secs = match parts.as_slice() {
        [s] => s.parse::<f64>().unwrap_or(0.0),
        [m, s] => m.parse::<f64>().unwrap_or(0.0) * 60.0 + s.parse::<f64>().unwrap_or(0.0),
        [h, m, s] => {
            h.parse::<f64>().unwrap_or(0.0) * 3600.0
                + m.parse::<f64>().unwrap_or(0.0) * 60.0
                + s.parse::<f64>().unwrap_or(0.0)
        }
        _ => 0.0,
    };
    (secs * 1000.0).max(0.0) as u32
}

/// Fetches translation and/or romanization strings aligned with `lines`.
pub async fn fetch_line_extras(
    http: &reqwest::Client,
    lines: &[String],
    target_lang: &str,
    want_trans: bool,
    want_roman: bool,
) -> (Vec<Option<String>>, Vec<Option<String>>) {
    let n = lines.len();
    let mut trans = vec![None; n];
    let mut roman = vec![None; n];
    if n == 0 || (!want_trans && !want_roman) {
        return (trans, roman);
    }

    let mut uniq: Vec<String> = Vec::new();
    let mut idx_map: Vec<Option<usize>> = Vec::with_capacity(n);
    for l in lines {
        let trimmed = l.trim();
        if trimmed.is_empty() || trimmed == "\u{266a}" {
            idx_map.push(None);
        } else if let Some(pos) = uniq.iter().position(|u| u == trimmed) {
            idx_map.push(Some(pos));
        } else {
            idx_map.push(Some(uniq.len()));
            uniq.push(trimmed.to_string());
        }
    }
    if uniq.is_empty() {
        return (trans, roman);
    }

    let mut uniq_trans: Vec<Option<String>> = vec![None; uniq.len()];
    let mut uniq_roman: Vec<Option<String>> = vec![None; uniq.len()];

    if let Ok(resp) = http
        .post(UNISON_TRANSLATE_URL)
        .json(&serde_json::json!({ "lines": uniq, "target": target_lang }))
        .timeout(Duration::from_secs(6))
        .send()
        .await
        && resp.status().is_success()
        && let Ok(v) = resp.json::<serde_json::Value>().await
        && let Some(arr) = v["results"].as_array().or_else(|| v["data"].as_array())
    {
        for (i, row) in arr.iter().enumerate().take(uniq.len()) {
            if want_trans
                && let Some(t) = row["translation"].as_str().map(str::trim)
                && !t.is_empty()
                && !t.eq_ignore_ascii_case(&uniq[i])
            {
                uniq_trans[i] = Some(t.to_string());
            }
            if want_roman
                && let Some(r) = row["romanization"].as_str().map(str::trim)
                && !r.is_empty()
                && !r.eq_ignore_ascii_case(&uniq[i])
            {
                uniq_roman[i] = Some(r.to_string());
            }
        }
    }

    if want_trans && uniq_trans.iter().any(Option::is_none) {
        let batch = uniq.join(TRANSLATE_SEP);
        if let Some(got) = google_translate_batch(http, &batch, target_lang, "t").await {
            for (i, piece) in got.split(TRANSLATE_SEP).enumerate().take(uniq.len()) {
                let t = piece.trim();
                if uniq_trans[i].is_none() && !t.is_empty() && !t.eq_ignore_ascii_case(&uniq[i]) {
                    uniq_trans[i] = Some(t.to_string());
                }
            }
        }
    }
    if want_roman && uniq_roman.iter().any(Option::is_none) {
        let batch = uniq.join(TRANSLATE_SEP);
        if let Some(got) = google_translate_batch(http, &batch, target_lang, "rm").await {
            for (i, piece) in got.split(TRANSLATE_SEP).enumerate().take(uniq.len()) {
                let r = piece.trim();
                if uniq_roman[i].is_none() && !r.is_empty() && !r.eq_ignore_ascii_case(&uniq[i]) {
                    uniq_roman[i] = Some(r.to_string());
                }
            }
        }
    }

    for (orig_idx, slot) in idx_map.into_iter().enumerate() {
        if let Some(u) = slot {
            trans[orig_idx] = uniq_trans[u].clone();
            roman[orig_idx] = uniq_roman[u].clone();
        }
    }
    (trans, roman)
}

async fn google_translate_batch(
    http: &reqwest::Client,
    text: &str,
    target_lang: &str,
    dt: &str,
) -> Option<String> {
    for (url, client) in GOOGLE_TRANSLATE_ENDPOINTS {
        let resp = http
            .post(url)
            .query(&[
                ("client", client),
                ("sl", "auto"),
                ("tl", target_lang),
                ("dt", dt),
            ])
            .form(&[("q", text)])
            .timeout(Duration::from_secs(6))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            continue;
        }
        let v: serde_json::Value = resp.json().await.ok()?;
        if let Some(segs) = v.get(0).and_then(|x| x.as_array()) {
            let idx = if dt == "rm" { 3 } else { 0 };
            let joined: String = segs
                .iter()
                .filter_map(|s| s.get(idx).or_else(|| s.get(0)).and_then(|x| x.as_str()))
                .collect();
            if !joined.trim().is_empty() {
                return Some(joined);
            }
        }
    }
    None
}
