use anyhow::{Result, ensure};
use regex::Regex;
use reqwest::{Client, Url};
use scraper::{Html, Selector};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};

macro_rules! re {
    ($pattern:literal) => {{
        static RE: std::sync::LazyLock<Regex> =
            std::sync::LazyLock::new(|| Regex::new($pattern).unwrap());
        &*RE
    }};
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub title: String,
    pub year: String,
    pub season: Option<i32>,
    pub episode: String,
    pub languages: Vec<String>,
    pub language: String,
    pub quality: String,
}

impl Meta {
    pub fn parse(name: &str, caption: &str) -> Self {
        let name = re!(r"(?i)\.(mkv|mp4|avi|mov|torrent|webm|m4v|ts)$").replace(name, "");
        let clean = |s: &str| {
            re!(r"(?i)^(?:@\w+|(?:www\.)?1?tamil(?:mv|blasters)\.\w+|tmv|tbl)\s*[-:]*\s*")
                .replace(s.trim(), "")
                .replace(['_', '.'], " ")
        };
        let line = clean(&name);
        let text = format!("{} {}", line, clean(caption)).to_lowercase();
        let yr = re!(r"\b(?:19|20)\d{2}\b");
        let ep = re!(
            r"(?i)\b(?:s(\d{1,2})[ ._-]*)?ep?\s*\(?(\d{1,3})(?:\s*[-–]\s*(?:ep?)?(\d{1,3}))?\b"
        );
        let quality = re!(
            r"(?i)\b(?:\d{3,4}p|4k|web[ .-]?(?:dl|rip)|blu[ .-]?ray|b[dr]rip|hd(?:rip|cam|ts)?|cam(?:rip)?|pre[ .-]?dvd|predvdrip|dvd(?:scr|rip)|x26[45]|hevc)\b"
        );
        let audio = re!(
            r"(?i)\b(?:tam(?:il)?|tel(?:ugu)?|mal(?:ayalam)?|kan(?:nada)?|hin(?:di)?|eng(?:lish)?|ben(?:gali)?|mar(?:athi)?|kor(?:ean)?|jpn|japanese|multi|dual)\b"
        );
        let cut = [ep, quality]
            .iter()
            .filter_map(|r| r.find(&line))
            .map(|m| m.start())
            .min()
            .unwrap_or(line.len());
        let end = yr.find(&line[..cut]).map_or(cut, |m| m.start());
        let trim = &[' ', '-', '[', '(', '{', '|'][..];
        let mut title = line[..end].trim_matches(trim);
        while let Some(m) = audio.find_iter(title).last() {
            if m.start() == 0 || !title[m.end()..].trim_matches([']', ')', ' ']).is_empty() {
                break;
            }
            title = title[..m.start()].trim_end_matches([' ', '+', ',', '|', '(', '[', '-']);
        }
        if title.is_empty() {
            title = line[..cut].trim_matches(trim);
        }
        let mut multi = false;
        let mut langs = BTreeSet::new();
        for m in audio.find_iter(&text) {
            langs.insert(
                match m.as_str() {
                    "tam" => "tamil",
                    "tel" => "telugu",
                    "mal" => "malayalam",
                    "kan" => "kannada",
                    "hin" => "hindi",
                    "eng" => "english",
                    "ben" => "bengali",
                    "mar" => "marathi",
                    "kor" => "korean",
                    "jpn" => "japanese",
                    "dual" | "multi" => {
                        multi = true;
                        continue;
                    }
                    other => other,
                }
                .to_owned(),
            );
        }
        let mut tags = Vec::new();
        for m in quality.find_iter(&text) {
            let tag = m.as_str().replace([' ', '.', '-'], "");
            if !tags.contains(&tag) {
                tags.push(tag);
            }
        }
        let mut season = None;
        let mut episode = String::new();
        if let Some(c) = ep.captures(&text) {
            season = Some(c.get(1).and_then(|v| v.as_str().parse().ok()).unwrap_or(1));
            episode = format!("{:0>2}", &c[2]);
            if let Some(v) = c.get(3) {
                episode.push_str(&format!("-{:0>2}", v.as_str()));
            }
        }
        let language = if multi || langs.len() > 1 {
            "multi".into()
        } else {
            langs.first().cloned().unwrap_or_else(|| "unknown".into())
        };
        Self {
            title: title.into(),
            year: yr.find(&text).map_or("", |v| v.as_str()).into(),
            season,
            episode,
            language,
            languages: langs.into_iter().collect(),
            quality: if tags.is_empty() {
                "unknown".into()
            } else {
                tags.join(" ")
            },
        }
    }

    pub fn slug(&self) -> String {
        re!(r"\W+")
            .replace_all(&self.title.to_lowercase(), "")
            .into_owned()
    }

    pub fn allowed(&self, c: &crate::Config) -> bool {
        let q = &self.quality;
        (c.cam || !(q.contains("cam") || q.contains("hdts")))
            && (c.predvd || !q.contains("predvd"))
            && (c.languages.is_empty() || c.languages.contains(&self.language))
            && (c.qualities.is_empty()
                || q.split_whitespace()
                    .any(|v| c.qualities.iter().any(|x| x == v)))
    }
}

pub fn magnet(link: &str) -> Option<(String, String)> {
    if !link.starts_with("magnet:?") || link.len() > 3900 || link.chars().any(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(link).ok()?;
    let mut pairs = url.query_pairs();
    let key = pairs
        .find(|(k, v)| k == "xt" && v.to_lowercase().starts_with("urn:btih:"))?
        .1[9..]
        .to_lowercase();
    if !re!(r"^(?:[a-f0-9]{40}|[a-z2-7]{32})$").is_match(&key) {
        return None;
    }
    let name = url
        .query_pairs()
        .find(|(k, _)| k == "dn")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default();
    Some((key, name))
}

pub async fn fetch(http: &Client, url: Url) -> Result<Vec<u8>> {
    ensure!(url.scheme() == "https" && url.username().is_empty() && url.password().is_none());
    let mut res = http.get(url).send().await?;
    ensure!(res.status() == 200);
    let mut bytes = vec![];
    while let Some(chunk) = res.chunk().await? {
        ensure!(bytes.len() + chunk.len() <= 6_000_000);
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn extract(bytes: &[u8], title: &str) -> Vec<(String, String, String)> {
    let html = Html::parse_document(&String::from_utf8_lossy(bytes));
    let magnets = Selector::parse("a[href^='magnet:?']").unwrap();
    let torrents = Selector::parse("a[data-fileext='torrent'][href]").unwrap();
    let files: Vec<_> = html.select(&torrents).collect();
    let count = html.select(&magnets).count();
    html.select(&magnets)
        .enumerate()
        .filter_map(|(i, a)| {
            let link = a.value().attr("href")?.trim();
            let (key, mut name) = magnet(link)?;
            if name.is_empty() && files.len() == count {
                name = files[i].text().collect::<String>().trim().into();
                if name.is_empty() {
                    name = files[i].value().attr("title").unwrap_or("").into();
                }
            }
            if name.is_empty() {
                name = title.into();
            }
            Some((key, name, link.into()))
        })
        .collect()
}

pub async fn poll(app: &crate::App, c: &crate::Config, site: &str, base: &str) -> Result<()> {
    let url = if base.contains(".xml") {
        Url::parse(base)?
    } else {
        Url::parse(&format!(
            "{}/index.php?/discover/all.xml/",
            base.trim_end_matches('/')
        ))?
    };
    let feed = feed_rs::parser::parse(fetch(&app.http, url.clone()).await?.as_slice())?;
    let mut seen = HashSet::new();
    let mut failed = false;
    for entry in feed.entries.into_iter().take(25) {
        let Some(link) = entry.links.first() else {
            continue;
        };
        let Ok(thread) = url.join(&link.href) else {
            continue;
        };
        if thread.origin() != url.origin() || !seen.insert(thread.clone()) {
            continue;
        }
        let Ok(bytes) = fetch(&app.http, thread).await else {
            failed = true;
            continue;
        };
        for (key, name, uri) in extract(&bytes, &entry.title.map(|v| v.content).unwrap_or_default())
        {
            let meta = Meta::parse(&name, "");
            let state = if !meta.allowed(c) {
                "filtered"
            } else if c.approval || meta.title.is_empty() {
                "approval"
            } else {
                "ready"
            };
            if app.submit(&key, &name, &uri, site, state).await? && state == "approval" {
                app.notify(&format!("Review {name}\n/queue")).await;
            }
        }
    }
    ensure!(!failed, "Unreachable thread");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn series() {
        let m = Meta::parse("Example.S01E21.1080p.[Tam + Tel].mkv", "");
        assert_eq!(
            (
                m.title.as_str(),
                m.season,
                m.episode.as_str(),
                m.language.as_str()
            ),
            ("Example", Some(1), "21", "multi")
        );
        assert_eq!(
            Meta::parse("Series S02 EP (21-24) Tamil", "").episode,
            "21-24"
        );
    }
    #[test]
    fn filtering() {
        let c = crate::Config::default();
        for tag in ["CAM", "PreDVD", "HDTS"] {
            assert!(!Meta::parse("Film", tag).allowed(&c));
        }
        assert!(Meta::parse("Film", "WEB-DL").allowed(&c));
    }
    #[test]
    fn hash_and_name() {
        let uri = format!("magnet:?xt=urn:btih:{}&dn=Test+File", "A".repeat(40));
        assert_eq!(magnet(&uri), Some(("a".repeat(40), "Test File".into())));
        assert!(magnet("magnet:?xt=urn:btih:abc").is_none());
        assert!(magnet(&(uri + " extra")).is_none());
    }
}
