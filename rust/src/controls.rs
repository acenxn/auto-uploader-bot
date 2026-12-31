use super::*;

fn split(text: &str) -> (&str, &str) {
    let (a, b) = text
        .trim()
        .split_once(char::is_whitespace)
        .unwrap_or((text.trim(), ""));
    (a, b.trim())
}

fn permitted(uid: i64, owner: i64, cmd: &str) -> bool {
    uid == owner || cmd == "/start"
}

impl App {
    pub async fn updates(&self) {
        let mut offset = 0_i64;
        loop {
            let result = self
                .api(
                    "getUpdates",
                    json!({"offset":offset,"timeout":20,
                "allowed_updates":["message","callback_query","channel_post"]}),
                )
                .await;
            let Ok(list) = result else {
                eprintln!("Telegram polling failed. Check for a webhook or another poller.");
                sleep(Duration::from_secs(5)).await;
                continue;
            };
            for update in list.as_array().into_iter().flatten() {
                let Some(id) = update["update_id"].as_i64() else {
                    continue;
                };
                offset = id + 1;
                if let Some(post) = update.get("channel_post") {
                    if self.channel_post(post).await.is_err() {
                        eprintln!("Channel update failed. History scan will retry.");
                    }
                    continue;
                }
                let q = &update["callback_query"];
                let msg = if q.is_null() {
                    &update["message"]
                } else {
                    &q["message"]
                };
                if msg["chat"]["type"] != "private" {
                    continue;
                }
                let Some(uid) = msg["chat"]["id"].as_i64() else {
                    continue;
                };
                let result = if q.is_null() {
                    if msg["from"]["id"] != uid {
                        continue;
                    }
                    let Some(text) = msg["text"].as_str() else {
                        continue;
                    };
                    self.command(uid, text).await
                } else {
                    if q["from"]["id"] != uid {
                        continue;
                    }
                    let _ = self
                        .api("answerCallbackQuery", json!({"callback_query_id":q["id"]}))
                        .await;
                    self.callback(uid, q["data"].as_str().unwrap_or("")).await
                };
                if result.is_err() {
                    let _ = self
                        .send(
                            uid,
                            "Request failed. Check the command, job state or file link.",
                        )
                        .await;
                }
            }
        }
    }

    async fn callback(&self, uid: i64, data: &str) -> Result<()> {
        let fields: Vec<_> = data.split(':').collect();
        match fields.as_slice() {
            [action @ ("page" | "batch"), code, page] => {
                self.deliver(uid, code, page.parse()?, *action == "batch")
                    .await
            }
            [action @ ("retry" | "skip"), id] if uid == self.owner => {
                self.command(uid, &format!("/{action} {id}")).await
            }
            ["queue", offset] if uid == self.owner => self.queue("", offset.parse()?).await,
            ["set", key, value] if uid == self.owner => {
                self.command(uid, &format!("/set {key} {value}")).await
            }
            _ => bail!("Expired action"),
        }
    }

    async fn settings(&self, scope: &str) -> Result<()> {
        let chat = if scope.is_empty() {
            0
        } else {
            scope.parse::<i64>()?
        };
        let c = self.config(chat).await?;
        let mut rows = Vec::new();
        if chat == 0 {
            for key in ["paused", "approval", "cam", "predvd", "tmdb", "autosend"] {
                let enabled = serde_json::to_value(&c)?[key].as_bool().unwrap_or(false);
                rows.push(json!([{"text":format!("{key} = {enabled}"),"callback_data":format!("set:{key}:{}",!enabled)}]));
            }
        }
        let text = format!(
            "Use /set KEY VALUE or /set DUMP_ID KEY VALUE. Use - to reset.\n{}",
            serde_json::to_string_pretty(&c)?
        );
        let mut data =
            json!({"chat_id":self.owner,"text":text.chars().take(4000).collect::<String>()});
        if !rows.is_empty() {
            data["reply_markup"] = json!({"inline_keyboard":rows});
        }
        self.api("sendMessage", data).await?;
        Ok(())
    }

    async fn queue(&self, query: &str, offset: u64) -> Result<()> {
        let filter = if let Some(state) = query.strip_prefix('#') {
            doc! {"state":state}
        } else if query.is_empty() {
            doc! {"state":{"$in":["approval","review"]}}
        } else {
            doc! {"name":{"$regex":regex::escape(query),"$options":"i"}}
        };
        let mut cursor = self
            .col("jobs")
            .find(filter)
            .sort(doc! {"created":-1})
            .skip(offset)
            .limit(9)
            .await?;
        let mut rows = Vec::new();
        let mut lines = String::new();
        let mut n = 0;
        while let Some(j) = cursor.try_next().await? {
            if n == 8 {
                if query.is_empty() {
                    rows.push(
                        json!([{"text":"Next","callback_data":format!("queue:{}",offset+8)}]),
                    );
                } else {
                    lines.push_str(&format!("\n/searchpage {} {query}", offset + 8));
                }
                break;
            }
            n += 1;
            let id = j.get_object_id("_id")?;
            let state = j.get_str("state")?;
            let name: String = j.get_str("name")?.chars().take(140).collect();
            lines.push_str(&format!(
                "{n}. {state} {id}\n{name}\n{}\n",
                j.get_str("reason").unwrap_or("")
            ));
            if matches!(state, "review" | "approval" | "filtered" | "skipped") {
                rows.push(
                    json!([{"text":format!("Run {n}"),"callback_data":format!("retry:{id}")},
                    {"text":format!("Skip {n}"),"callback_data":format!("skip:{id}")}]),
                );
            }
        }
        if lines.is_empty() {
            return self.send(self.owner, "No jobs found").await;
        }
        self.api(
            "sendMessage",
            json!({"chat_id":self.owner,"text":lines,"reply_markup":{"inline_keyboard":rows}}),
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn command(&self, uid: i64, text: &str) -> Result<()> {
        let (cmd, arg) = split(text);
        let cmd = cmd.split('@').next().unwrap_or("");
        if !permitted(uid, self.owner, cmd) {
            return Ok(());
        }
        if cmd == "/start" && !arg.is_empty() {
            return self.deliver(uid, arg, 0, false).await;
        }
        if uid != self.owner {
            return self
                .send(uid, "Open a Get File link to request a file.")
                .await;
        }
        let jobs = self.col("jobs");
        match cmd {
            "/start"|"/settings"|"/botsettings"|"/cancel" => return self.settings(arg).await,
            "/set" => {
                let (first,rest) = split(arg);
                let (scope,key,value) = if first.starts_with('-') {
                    let (key,value) = split(rest);
                    (first,key,value)
                } else { ("global",first,rest) };
                ensure!(!value.is_empty());
                self.set(scope,key,value).await?;
            }
            "/check" => self.wake.notify_one(),
            "/pause"|"/resume" => self.set("global","paused",if cmd=="/pause" {"true"} else {"false"}).await?,
            "/status"|"/stats" => {
                let mut text = format!("Paused = {}\n",self.config(0).await?.paused);
                for state in ["ready","sending","approval","review","sent","filtered","complete","published","skipped"] {
                    text.push_str(&format!("{state} {}\n",jobs.count_documents(doc!{"state":state}).await?));
                }
                let mut errors = self.col("source_errors").find(doc!{}).await?;
                while let Some(err) = errors.try_next().await? {
                    text.push_str(&format!("Source unavailable {}\n",err.get_str("_id")?));
                }
                return self.send(uid,&text).await;
            }
            "/queue"|"/search" => return self.queue(arg,0).await,
            "/searchpage" => {
                let (pos,q) = split(arg);
                return self.queue(q,pos.parse()?).await;
            }
            "/submit" => {
                let (key,name) = release::magnet(arg).context("Invalid magnet")?;
                let new = self.submit(&key,&name,arg,"manual","approval").await?;
                return self.send(uid,if new {"Queued for /queue approval"} else {"Already recorded"}).await;
            }
            "/retry"|"/skip" => {
                let state = if cmd=="/retry" {"ready"} else {"skipped"};
                let r = jobs.update_one(doc!{"_id":ObjectId::parse_str(arg)?,
                    "state":{"$in":["approval","review","filtered","skipped"]}},
                    doc!{"$set":{"state":state,"reason":"","after":0}}).await?;
                ensure!(r.matched_count==1);
            }
            "/sent"|"/fix"|"/match"|"/resolve" => {
                let (id,rest) = split(arg);
                let id = ObjectId::parse_str(id)?;
                let (a,name) = split(rest);
                let mut patch = doc!{"state":"ready","reason":"","after":0};
                match cmd {
                    "/resolve" => {
                        let mid = a.parse::<i64>()?;
                        ensure!(mid>=0 && matches!(name,"photo"|"text"));
                        let r = self.col("posts").update_one(doc!{"_id":id,"sending":true},
                            doc!{"$set":{"message":mid,"photo":name=="photo","sending":false,"uncertain":false}}).await?;
                        ensure!(r.matched_count==1);
                        return self.send(uid,"Resolved. Check /queue before retrying.").await;
                    }
                    "/sent" => {
                        let mid = a.parse::<i64>()?;
                        ensure!(mid>0);
                        patch.insert("state","sent");
                        patch.insert("command_id",mid);
                    }
                    "/fix" => {
                        let tmdb = a.parse::<i64>()?;
                        ensure!(tmdb>=0);
                        patch.insert("tmdb",tmdb);
                        if !name.is_empty() { patch.insert("meta",bson::to_document(&Meta::parse(name,""))?); }
                    }
                    _ => {
                        let matched = if a=="-" { Bson::Null } else {
                            let other = ObjectId::parse_str(a)?;
                            ensure!(jobs.find_one(doc!{"_id":other,"kind":"release"}).await?.is_some());
                            Bson::ObjectId(other)
                        };
                        patch.insert("match",matched);
                    }
                }
                let kind = if cmd=="/sent" {"release"} else {"file"};
                let r = jobs.update_one(doc!{"_id":id,"state":"review","kind":kind},doc!{"$set":patch}).await?;
                ensure!(r.matched_count==1);
            }
            "/pending" => {
                let mut cursor = self.col("posts").find(doc!{"sending":true}).await?;
                let mut text = String::new();
                while let Some(p) = cursor.try_next().await? {
                    text.push_str(&format!("{} chat {}\n",p.get_object_id("_id")?,int(&p,"chat")?));
                }
                return self.send(uid,if text.is_empty() {"No interrupted posts"} else {&text}).await;
            }
            _ => return self.send(uid,"/settings /set /status /queue /submit /search /check /pause /resume /retry /skip /fix /match /sent /pending /resolve").await,
        }
        self.send(uid, "Done").await
    }

    async fn deliver(&self, uid: i64, code: &str, page: usize, batch: bool) -> Result<()> {
        ensure!(!code.is_empty() && code.len() <= 64);
        let mut filters = Vec::new();
        if let Some(post) = self.col("posts").find_one(doc! {"token":code}).await? {
            let items = post.get_array("items")?;
            let first = page.checked_mul(8).context("Page overflow")?;
            ensure!(first < items.len());
            let mut keys = vec![];
            for item in items.iter().skip(first).take(8) {
                let d = item.as_document().context("Missing file")?;
                filters.push(doc! {"_id":d.get_object_id("id")?});
                let title = format!(
                    "{} {} {}",
                    d.get_str("episode")?,
                    d.get_str("quality")?,
                    d.get_str("size")?
                );
                keys.push(json!([{"text":title,"url":d.get_str("url")?}]));
            }
            if items.len() > 1 && !batch {
                keys.push(json!([{"text":"Get this page","callback_data":format!("batch:{code}:{page}")}]));
                if page > 0 {
                    keys.push(json!([{"text":"Previous","callback_data":format!("page:{code}:{}",page-1)}]));
                }
                if first + 8 < items.len() {
                    keys.push(
                        json!([{"text":"Next","callback_data":format!("page:{code}:{}",page+1)}]),
                    );
                }
                self.api("sendMessage",json!({"chat_id":uid,"text":"Choose a file","reply_markup":{"inline_keyboard":keys}})).await?;
                return Ok(());
            }
        } else {
            filters.push(doc! {"token":code});
        }
        for mut filter in filters {
            filter.insert("kind", "file");
            filter.insert("state", "published");
            let job = self
                .col("jobs")
                .find_one(filter)
                .await?
                .context("File unavailable")?;
            let chat = int(&job, "chat")?;
            let (from, mid) = match job.get_array("delivery").map(Vec::as_slice) {
                Ok([a, b]) => (number(a)?, number(b)?),
                _ => (chat, int(&job, "message")?),
            };
            let sent = self.copy(uid, from, mid, job.get_str("caption")?).await?;
            let ttl = self.config(chat).await?.delete_seconds;
            if ttl > 0 {
                self.col("expiry")
                    .insert_one(doc! {"chat":uid,"message":sent,"due":now()+ttl as f64})
                    .await?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn owner_only() {
        assert!(!permitted(1, 2, "/pause"));
        assert!(permitted(1, 2, "/start"));
        assert!(permitted(2, 2, "/settings"));
    }
    #[test]
    fn multiline_template() {
        assert_eq!(
            split("poster Header\n{links}"),
            ("poster", "Header\n{links}")
        );
    }
}
