use super::*;
use config::render;
use std::collections::BTreeSet;

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn post_key(src: i64, dest: i64, m: &Meta) -> String {
    let season = m
        .season
        .map(|v| v.to_string())
        .unwrap_or_else(|| "None".into());
    format!(
        "[{src}, {dest}, '{}', '{}', {season}, '{}']",
        m.slug(),
        m.year,
        m.language
    )
}

fn metadata(j: &Document) -> Result<Meta> {
    Ok(bson::from_document(j.get_document("meta")?.clone())?)
}

impl App {
    pub async fn enqueue(&self, source: &str, mut data: Document) -> Result<bool> {
        data.insert("source", source);
        data.insert("token", token());
        data.insert("created", now());
        let result = self
            .col("jobs")
            .update_one(doc! {"source":source}, doc! {"$setOnInsert":data})
            .upsert(true)
            .await?;
        Ok(result.upserted_id.is_some())
    }

    pub async fn submit(
        &self,
        key: &str,
        name: &str,
        link: &str,
        site: &str,
        state: &str,
    ) -> Result<bool> {
        self.enqueue(
            key,
            doc! {"name":name,"kind":"release","link":link,"state":state,"site":site,
            "meta":bson::to_document(&Meta::parse(name,""))?},
        )
        .await
    }

    async fn patch(&self, id: ObjectId, changes: Document) -> Result<()> {
        self.col("jobs")
            .update_one(doc! {"_id":id}, doc! {"$set":changes})
            .await?;
        Ok(())
    }

    pub async fn step(&self) -> Result<bool> {
        if self.config(0).await?.paused {
            return Ok(false);
        }
        let Some(j) = self
            .col("jobs")
            .find_one_and_update(
                doc! {"state":"ready","after":{"$not":{"$gt":now()}}},
                doc! {"$set":{"state":"sending"}},
            )
            .sort(doc! {"created":1})
            .await?
        else {
            return Ok(false);
        };
        let id = j.get_object_id("_id")?;
        if let Err(e) = self.process(&j).await {
            if let Some(telegram::Retry(wait)) = e.downcast_ref::<telegram::Retry>() {
                self.col("posts")
                    .update_many(
                        doc! {"pending":id,"sending":true,"uncertain":{"$ne":true}},
                        doc! {"$set":{"sending":false}},
                    )
                    .await?;
                self.patch(id, doc! {"state":"ready","after":now()+*wait as f64})
                    .await?;
            } else {
                let reason = e
                    .downcast_ref::<&'static str>()
                    .copied()
                    .unwrap_or("Operation failed. Check Telegram before retry.");
                self.patch(id, doc! {"state":"review","reason":reason})
                    .await?;
                self.notify(&format!("{reason}\n{id}\n/queue")).await;
            }
        }
        Ok(true)
    }

    async fn match_job(&self, j: &Document, m: &Meta) -> Result<Bson> {
        if let Some(id) = j.get("match") {
            return Ok(id.clone());
        }
        let mut cursor = self
            .col("jobs")
            .find(doc! {"state":"sent","kind":"release","meta.episode":&m.episode})
            .await?;
        let mut found = None;
        let mut near = false;
        while let Some(other) = cursor.try_next().await? {
            let o = metadata(&other)?;
            if o.slug() != m.slug() {
                continue;
            }
            near = true;
            if o.year == m.year
                && o.season == m.season
                && o.language == m.language
                && o.quality == m.quality
            {
                ensure!(found.is_none(), "Multiple matches. Use /match");
                found = Some(other.get_object_id("_id")?);
            }
        }
        ensure!(!near || found.is_some(), "Inexact match. Use /match");
        let result = found.map(Bson::ObjectId).unwrap_or(Bson::Null);
        self.patch(j.get_object_id("_id")?, doc! {"match":result.clone()})
            .await?;
        Ok(result)
    }

    async fn link(&self, code: &str, c: &Config) -> String {
        let direct = format!("https://t.me/{}?start={code}", self.username);
        if !c.shortener.is_empty() {
            let attempt = async {
                let mut url = reqwest::Url::parse(&c.shortener).ok()?;
                url.query_pairs_mut()
                    .append_pair("api", &env::var("SHORTENER_KEY").ok()?)
                    .append_pair("url", &direct);
                let data: Value =
                    serde_json::from_slice(&release::fetch(&self.http, url).await.ok()?).ok()?;
                let short = reqwest::Url::parse(data["shortenedUrl"].as_str()?).ok()?;
                (short.scheme() == "https" && short.host().is_some()).then(|| short.to_string())
            }
            .await;
            if let Some(url) = attempt {
                return url;
            }
        }
        direct
    }

    async fn artwork(&self, c: &Config, m: &Meta, id: Option<i64>) -> Result<Option<String>> {
        let Ok(key) = env::var("TMDB_API_KEY") else {
            return Ok(None);
        };
        if !c.tmdb || key.is_empty() || id == Some(0) {
            return Ok(None);
        }
        let kind = if m.season.is_some() { "tv" } else { "movie" };
        let path = id.map_or_else(|| format!("search/{kind}"), |v| format!("{kind}/{v}"));
        let mut url = reqwest::Url::parse(&format!("https://api.themoviedb.org/3/{path}"))?;
        url.query_pairs_mut().append_pair("api_key", &key);
        if id.is_none() {
            url.query_pairs_mut().append_pair("query", &m.title);
            if !m.year.is_empty() {
                url.query_pairs_mut().append_pair(
                    if kind == "movie" {
                        "year"
                    } else {
                        "first_air_date_year"
                    },
                    &m.year,
                );
            }
        }
        let data: Value = match release::fetch(&self.http, url).await {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(_) if id.is_none() => return Ok(None),
            Err(_) => bail!("Check TMDB ID"),
        };
        let art = if id.is_some() {
            &data
        } else {
            let list = data["results"].as_array().context("Missing results")?;
            if list.is_empty() {
                return Ok(None);
            }
            let matches: Vec<_> = list
                .iter()
                .filter(|x| {
                    ["name", "title", "original_name", "original_title"]
                        .iter()
                        .any(|k| {
                            x[*k]
                                .as_str()
                                .is_some_and(|s| s.to_lowercase() == m.title.to_lowercase())
                        })
                })
                .collect();
            ensure!(matches.len() == 1, "Ambiguous TMDB match. Use /fix");
            matches[0]
        };
        let path = if c.landscape {
            art["backdrop_path"].as_str()
        } else {
            None
        };
        Ok(path
            .or_else(|| art["poster_path"].as_str())
            .map(|p| format!("https://image.tmdb.org/t/p/w780{p}")))
    }

    async fn process(&self, j: &Document) -> Result<()> {
        let id = j.get_object_id("_id")?;
        if j.get_str("kind")? == "release" {
            let c = self.config(0).await?;
            ensure!(
                c.group != 0 && !c.dumps.is_empty(),
                "Configure group and dumps"
            );
            let link = j.get_str("link")?;
            ensure!(release::magnet(link).is_some(), "Invalid magnet");
            let mid = self
                .dispatch(c.group, &format!("{} {link}", c.command))
                .await?;
            return self
                .patch(id, doc! {"state":"sent","command_id":mid,"group":c.group})
                .await;
        }
        let chat = int(j, "chat")?;
        let c = self.config(chat).await?;
        ensure!(c.dumps.contains(&chat), "Dump removed");
        let m = metadata(j)?;
        ensure!(!m.title.is_empty(), "Set title with /fix");
        let targets = c.routes.get(&m.language).unwrap_or(&c.posters);
        ensure!(!targets.is_empty(), "Configure poster destinations");
        ensure!(!c.autosend || c.files != 0, "Configure file channel");
        let matched = self.match_job(j, &m).await?;
        let art = self.artwork(&c, &m, int(j, "tmdb").ok()).await?;
        let langs = if m.languages.is_empty() {
            m.language.clone()
        } else {
            m.languages.join(", ")
        };
        let season = m.season.unwrap_or_default().to_string();
        let caption: String = render(
            &c.file,
            &[
                ("name", j.get_str("name")?),
                ("size", j.get_str("size")?),
                ("title", &m.title),
                ("year", &m.year),
                ("season", &season),
                ("episode", &m.episode),
                ("quality", &m.quality),
                ("languages", &langs),
            ],
        )?
        .chars()
        .take(1000)
        .collect();
        self.patch(id, doc! {"caption":&caption}).await?;
        let mut copies = j.get_document("copies").cloned().unwrap_or_default();
        for dest in [if c.autosend { c.files } else { 0 }, c.backup] {
            if dest == 0 || copies.contains_key(dest.to_string()) {
                continue;
            }
            let mid = self.copy(dest, chat, int(j, "message")?, &caption).await?;
            copies.insert(dest.to_string(), mid);
            self.patch(id, doc! {"copies":copies.clone()}).await?;
        }
        if c.autosend {
            self.patch(
                id,
                doc! {"delivery":[c.files,int(&copies,&c.files.to_string())?]},
            )
            .await?;
        }
        let url = match j.get_str("url") {
            Ok(v) => v.to_string(),
            Err(_) => {
                let url = self.link(j.get_str("token")?, &c).await;
                self.patch(id, doc! {"url":&url}).await?;
                url
            }
        };
        for dest in targets.iter().copied().collect::<BTreeSet<_>>() {
            self.publish(dest, j, &m, &c, &url, art.as_deref()).await?;
        }
        if let Bson::ObjectId(other) = matched {
            self.patch(other, doc! {"state":"complete"}).await?;
        }
        self.patch(id, doc! {"state":"published","reason":""}).await
    }

    async fn publish(
        &self,
        dest: i64,
        j: &Document,
        m: &Meta,
        c: &Config,
        url: &str,
        art: Option<&str>,
    ) -> Result<()> {
        let posts = self.col("posts");
        let key = post_key(int(j, "chat")?, dest, m);
        let p = posts
            .find_one_and_update(
                doc! {"key":&key},
                doc! {"$setOnInsert":{
                "chat":dest,"token":token(),"items":[]}},
            )
            .upsert(true)
            .return_document(mongodb::options::ReturnDocument::After)
            .await?
            .context("Missing poster")?;
        ensure!(
            !p.get_bool("sending").unwrap_or(false),
            "Check interrupted poster with /pending"
        );
        let pid = p.get_object_id("_id")?;
        let id = j.get_object_id("_id")?;
        let mut items: Vec<Document> = p
            .get_array("items")?
            .iter()
            .filter_map(Bson::as_document)
            .filter(|d| d.get_object_id("id").ok() != Some(id))
            .cloned()
            .collect();
        let langs = if m.languages.is_empty() {
            vec![m.language.clone()]
        } else {
            m.languages.clone()
        };
        items.push(doc!{"id":id,"episode":&m.episode,"quality":&m.quality,"url":url,"size":j.get_str("size")?,"languages":langs});
        items.sort_by_key(|x| {
            (
                x.get_str("episode")
                    .unwrap_or("")
                    .split('-')
                    .next()
                    .and_then(|n| n.parse::<i32>().ok())
                    .unwrap_or(0),
                x.get_str("quality").unwrap_or("").to_owned(),
            )
        });
        let mut languages = BTreeSet::new();
        let mut lines = Vec::new();
        for x in &items {
            languages.extend(x.get_array("languages")?.iter().filter_map(Bson::as_str));
            let ep = x.get_str("episode")?;
            let prefix = if ep.is_empty() {
                String::new()
            } else {
                format!("EP {ep} · ")
            };
            let label = format!("{prefix}{} · {}", x.get_str("quality")?, x.get_str("size")?);
            lines.push(format!(
                "<a href=\"{}\">{}</a>",
                escape(x.get_str("url")?),
                escape(&label)
            ));
        }
        let heading = render(
            if m.season.is_some() {
                &c.series
            } else {
                &c.movie
            },
            &[
                ("title", &m.title),
                ("year", &m.year),
                ("season", &m.season.unwrap_or_default().to_string()),
            ],
        )?;
        let languages = languages.into_iter().collect::<Vec<_>>().join(", ");
        let body = |links: &str| {
            render(
                &escape(&c.poster),
                &[
                    ("heading", &escape(&heading)),
                    ("languages", &escape(&languages)),
                    ("links", links),
                ],
            )
        };
        let mut caption = body(&lines.join("\n"))?;
        if caption.chars().count() > 1000 {
            caption = body(&format!("{} files · Choose below", items.len()))?;
        }
        let label = if items.len() == 1 {
            "Get File".to_string()
        } else {
            format!("Choose files ({})", items.len())
        };
        let link = self.link(p.get_str("token")?, c).await;
        let mut data = json!({"chat_id":dest,"parse_mode":"HTML","reply_markup":{"inline_keyboard":[[{"text":label,"url":link}]]}});
        let photo = p.get_bool("photo").unwrap_or(art.is_some());
        if photo {
            data["caption"] = json!(caption);
        } else {
            data["text"] = json!(caption);
            data["disable_web_page_preview"] = json!(true);
        }
        let mid = if let Some(mid) = int(&p, "message").ok().filter(|v| *v != 0) {
            data["message_id"] = json!(mid);
            self.api(
                if photo {
                    "editMessageCaption"
                } else {
                    "editMessageText"
                },
                data,
            )
            .await?;
            mid
        } else {
            if photo {
                data["photo"] = json!(art.context("Missing photo")?);
            }
            posts
                .update_one(
                    doc! {"_id":pid},
                    doc! {"$set":{"sending":true,"pending":id}},
                )
                .await?;
            self.api(if photo { "sendPhoto" } else { "sendMessage" }, data)
                .await?["message_id"]
                .as_i64()
                .context("Missing poster ID")?
        };
        posts
            .update_one(
                doc! {"_id":pid},
                doc! {"$set":{"message":mid,"photo":photo,"items":items,"sending":false}},
            )
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn python_poster_keys() {
        let a = Meta::parse("A Film 2025 Tamil 720p", "");
        assert_eq!(
            post_key(-2, -3, &a),
            "[-2, -3, 'afilm', '2025', None, 'tamil']"
        );
        let b = Meta::parse("A Film 2025 Tamil 1080p", "");
        assert_eq!(post_key(-2, -3, &a), post_key(-2, -3, &b));
    }
    #[test]
    fn markup() {
        assert_eq!(escape("<a&\""), "&lt;a&amp;&quot;");
    }
}
