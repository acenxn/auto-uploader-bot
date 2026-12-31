use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub tmv: String,
    pub tbl: String,
    pub interval: i64,
    pub paused: bool,
    pub approval: bool,
    pub languages: Vec<String>,
    pub qualities: Vec<String>,
    pub cam: bool,
    pub predvd: bool,
    pub group: i64,
    pub command: String,
    pub dumps: Vec<i64>,
    pub posters: Vec<i64>,
    pub routes: BTreeMap<String, Vec<i64>>,
    pub files: i64,
    pub backup: i64,
    pub autosend: bool,
    pub tmdb: bool,
    pub landscape: bool,
    pub shortener: String,
    pub delete_seconds: i64,
    pub movie: String,
    pub series: String,
    pub poster: String,
    pub file: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tmv: "".into(),
            tbl: "".into(),
            interval: 120,
            paused: false,
            approval: false,
            languages: Default::default(),
            qualities: Default::default(),
            cam: false,
            predvd: false,
            group: 0,
            command: "/qbleech".into(),
            dumps: Default::default(),
            posters: Default::default(),
            routes: Default::default(),
            files: 0,
            backup: 0,
            autosend: false,
            tmdb: true,
            landscape: false,
            shortener: "".into(),
            delete_seconds: 0,
            movie: "🎬 {title} {year}".into(),
            series: "📺 {title} · Season {season}".into(),
            poster: "{heading}\n🔊 {languages}\n{links}".into(),
            file: "{name}\n{quality} · {size}".into(),
        }
    }
}

pub fn render(template: &str, fields: &[(&str, &str)]) -> Result<String> {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(ch) = chars.next() {
        if matches!(ch, '{' | '}') && chars.peek() == Some(&ch) {
            chars.next();
            out.push(ch);
        } else if ch == '{' {
            let mut key = String::new();
            loop {
                match chars.next() {
                    Some('}') => break,
                    Some(c) => key.push(c),
                    None => bail!("Open placeholder"),
                }
            }
            out.push_str(
                fields
                    .iter()
                    .find(|(k, _)| *k == key)
                    .context("Unknown placeholder")?
                    .1,
            );
        } else {
            ensure!(ch != '}');
            out.push(ch);
        }
    }
    Ok(out)
}

impl Config {
    pub fn read(doc: &Document, chat: i64) -> Result<Self> {
        let mut all = doc.get_document("global").cloned().unwrap_or_default();
        if chat != 0
            && let Ok(local) = doc.get_document(chat.to_string())
        {
            all.extend(local.clone());
        }
        Ok(bson::from_document(all)?)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.interval >= 30 && self.delete_seconds >= 0);
        ensure!(self.group <= 0 && self.dumps.iter().all(|id| *id < 0));
        for id in self.posters.iter().chain(self.routes.values().flatten()) {
            ensure!(*id < 0 && !self.dumps.contains(id));
        }
        for id in [self.files, self.backup] {
            ensure!(id <= 0 && !self.dumps.contains(&id));
        }
        static COMMAND: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new(r"^/\w+(?:@\w+)?$").unwrap());
        ensure!(COMMAND.is_match(&self.command));
        for base in [&self.tmv, &self.tbl, &self.shortener] {
            if base.is_empty() {
                continue;
            }
            let u = reqwest::Url::parse(base)?;
            ensure!(
                u.scheme() == "https"
                    && u.host().is_some()
                    && u.username().is_empty()
                    && u.password().is_none()
            );
            ensure!(base != &self.shortener || u.query().is_none());
        }
        for (t, keys) in [
            (&self.movie, "title year"),
            (&self.series, "title year season"),
            (&self.poster, "heading languages links"),
            (
                &self.file,
                "name title year season episode quality languages size",
            ),
        ] {
            ensure!(t.chars().count() <= 450);
            render(
                t,
                &keys.split_whitespace().map(|k| (k, "")).collect::<Vec<_>>(),
            )?;
        }
        ensure!(self.poster.contains("{links}"));
        Ok(())
    }
}

impl App {
    pub async fn config(&self, chat: i64) -> Result<Config> {
        let doc = self
            .col("settings")
            .find_one(doc! {"_id":"config"})
            .await?
            .unwrap_or_default();
        let c = Config::read(&doc, chat)?;
        c.validate()?;
        Ok(c)
    }

    pub async fn set(&self, scope: &str, key: &str, raw: &str) -> Result<()> {
        let col = self.col("settings");
        let mut settings = col
            .find_one(doc! {"_id":"config"})
            .await?
            .unwrap_or_default();
        let global = Config::read(&settings, 0)?;
        if scope != "global" {
            let id = scope.parse::<i64>()?;
            ensure!(id.to_string() == scope && global.dumps.contains(&id));
            ensure!("posters routes files backup autosend tmdb landscape movie series poster file shortener delete_seconds"
                .split_whitespace().any(|k| k==key));
        }
        let defaults = bson::to_document(&Config::default())?;
        let default = defaults.get(key).context("Unknown setting")?;
        let mut local = settings.get_document(scope).cloned().unwrap_or_default();
        if raw == "-" {
            local.remove(key);
        } else {
            let val = match default {
                Bson::String(_) => Bson::String(raw.into()),
                Bson::Boolean(_) => Bson::Boolean(raw.parse()?),
                Bson::Int64(_) => Bson::Int64(raw.parse()?),
                Bson::Array(_) => {
                    let parts = raw.split(',').map(str::trim).filter(|x| !x.is_empty());
                    if matches!(key, "dumps" | "posters") {
                        bson::to_bson(
                            &parts
                                .map(str::parse::<i64>)
                                .collect::<std::result::Result<Vec<_>, _>>()?,
                        )?
                    } else {
                        bson::to_bson(&parts.map(str::to_lowercase).collect::<Vec<_>>())?
                    }
                }
                Bson::Document(_) => bson::to_bson(&serde_json::from_str::<
                    BTreeMap<String, Vec<i64>>,
                >(&raw.to_lowercase())?)?,
                _ => bail!("Unsupported setting"),
            };
            local.insert(key, val);
        }
        settings.insert(scope, local.clone());
        let c = Config::read(&settings, 0)?;
        c.validate()?;
        for id in c.dumps {
            Config::read(&settings, id)?.validate()?;
        }
        let mut patch = Document::new();
        patch.insert(scope, local);
        col.update_one(doc! {"_id":"config"}, doc! {"$set":patch})
            .upsert(true)
            .await?;
        self.wake.notify_one();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn local_override() {
        let d = doc! {"global":{"posters":[-2],"dumps":[-1]},"-1":{"posters":[-3]}};
        let mut c = Config::read(&d, -1).unwrap();
        assert_eq!(c.posters, vec![-3]);
        c.backup = -1;
        assert!(c.validate().is_err());
    }
    #[test]
    fn captions() {
        assert!(render("{name.__class__}", &[]).is_err());
        assert_eq!(
            render("{{{name}}}", &[("name", "{title}")]).unwrap(),
            "{\u{7b}title}}"
        );
        Config::default().validate().unwrap();
    }
}
