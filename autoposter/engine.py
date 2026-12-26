"""Durable orchestration. A single worker owns outbound sends."""

import asyncio
import logging
import os
import secrets
import time
from html import escape
from urllib.parse import urlsplit

from aiohttp import ClientError
from bson import ObjectId
from wzgram import enums
from wzgram.errors import FloodWait, MessageNotModified, RPCError
from wzgram.types import InlineKeyboardButton as Button
from wzgram.types import InlineKeyboardMarkup as Keys

from .releases import allowed, discover, identity, parse
from .settings import render, scoped

logger = logging.getLogger(__name__)
HTML = enums.ParseMode.HTML


def token():
    return secrets.token_urlsafe(16)


def button(text, url):
    return Button(text, url=url, style=enums.ButtonStyle.SUCCESS)


def size(n):
    return f"{n / 1048576:.1f} MiB"


class Engine:
    def __init__(self, db, bot, user, http, owner):
        self.db, self.bot, self.user, self.http, self.owner = db, bot, user, http, owner
        self.wake = asyncio.Event()
        self.errors = {}
        self.lock = asyncio.Lock()

    async def init(self):
        await self.db.jobs.create_index("source", unique=True)
        await self.db.jobs.create_index([("state", 1), ("created", 1)])
        await self.db.posts.create_index("key", unique=True)
        await self.db.jobs.update_many(
            {"state": "sending"},
            {
                "$set": {
                    "state": "review",
                    "reason": "Interrupted send. Check Telegram before retry.",
                }
            },
        )
        await self.db.posts.update_many(
            {"sending": True}, {"$set": {"uncertain": True}}
        )

    async def config(self, chat=0):
        return scoped(await self.db.settings.find_one({"_id": "config"}) or {}, chat)

    async def enqueue(self, source, kind, name, state="ready", **data):
        job = dict(
            source=source,
            kind=kind,
            name=name,
            state=state,
            created=time.time(),
            token=token(),
            **data,
        )
        return (
            await self.db.jobs.update_one(
                {"source": source}, {"$setOnInsert": job}, upsert=True
            )
        ).upserted_id

    async def patch(self, j, **fields):
        await self.db.jobs.update_one({"_id": j["_id"]}, {"$set": fields})
        j.update(fields)

    async def notify(self, text):
        try:
            await self.bot.send_message(self.owner, text[:3800])
        except (OSError, RPCError, ValueError):
            logger.warning("Owner notification failed")

    async def poll(self):
        while True:
            self.wake.clear()
            c = await self.config()
            for site in ("tmv", "tbl"):
                if c["paused"] or not c[site]:
                    continue
                try:
                    async for key, name, link in discover(self.http, c[site]):
                        m = parse(name)
                        state = (
                            "filtered"
                            if not allowed(m, c)
                            else "approval"
                            if c["approval"] or not m["title"]
                            else "ready"
                        )
                        new = await self.enqueue(
                            key, "release", name, state, meta=m, link=link, site=site
                        )
                        if new and state == "approval":
                            await self.notify(f"Review {name}\n/queue")
                    self.errors.pop(site, None)
                except (OSError, ClientError, ValueError) as e:
                    self.errors[site] = type(e).__name__
                    logger.warning("%s poll failed (%s)", site, type(e).__name__)
            try:
                await asyncio.wait_for(self.wake.wait(), c["interval"])
            except TimeoutError:
                pass

    async def ingest(self, msg):
        media = msg.video or msg.document
        if not media or msg.chat.id not in (await self.config())["dumps"]:
            return
        name = media.file_name or (msg.caption or "").split("\n")[0]
        if name.lower().endswith((".torrent", ".jpg", ".png", ".srt", ".nfo")):
            return
        return await self.enqueue(
            f"{msg.chat.id}/{media.file_unique_id or msg.id}",
            "file",
            name,
            chat=msg.chat.id,
            message=msg.id,
            size=size(media.file_size or 0),
            meta=parse(name, msg.caption or ""),
        )

    async def artwork(self, m, override):
        kind = "tv" if m["season"] is not None else "movie"
        path = f"{kind}/{override}" if override else f"search/{kind}"
        params = {"api_key": os.environ["TMDB_API_KEY"]}
        if not override:
            params["query"] = m["title"]
            if m["year"]:
                params["first_air_date_year" if kind == "tv" else "year"] = m["year"]
        async with self.http.get(
            "https://api.themoviedb.org/3/" + path, params=params
        ) as r:
            r.raise_for_status()
            data = await r.json()
        if override:
            return data
        results = data.get("results", [])
        if not results:
            return {}
        exact = [
            x
            for x in results
            if m["title"].casefold()
            in [
                x.get(k, "").casefold()
                for k in ("name", "title", "original_name", "original_title")
            ]
        ]
        if len(exact) == 1:
            return exact[0]
        return None

    async def link(self, t, c):
        raw = f"https://t.me/{self.bot.me.username}?start={t}"
        if c["shortener"] and os.getenv("SHORTENER_KEY"):
            try:
                async with self.http.get(
                    c["shortener"],
                    params={"api": os.environ["SHORTENER_KEY"], "url": raw},
                    allow_redirects=False,
                ) as r:
                    data = await r.json(content_type=None)
                    url = data["shortenedUrl"]
                    if urlsplit(url).scheme == "https" and urlsplit(url).hostname:
                        return url
            except (
                ClientError,
                OSError,
                ValueError,
                KeyError,
                TypeError,
                AttributeError,
            ):
                logger.warning("Shortener unavailable, using Telegram")
        return raw

    async def review(self, j, reason):
        await self.patch(j, state="review", reason=reason)
        await self.notify(f"{reason}\n{j['name']}\n/queue")

    async def process(self, j):
        c = await self.config(j.get("chat", 0))
        if j["kind"] == "release":
            if not c["group"] or not c["dumps"]:
                return await self.review(j, "Configure command group and dumps")
            if any(ch.isspace() for ch in j["link"]) or len(j["link"]) > 3900:
                return await self.review(j, "Invalid magnet URI")
            msg = await self.user.send_message(
                c["group"],
                c["command"] + " " + j["link"],
                disable_web_page_preview=True,
            )
            await self.patch(j, state="sent", command_id=msg.id, group=c["group"])
            return
        if j["chat"] not in c["dumps"]:
            return await self.review(j, "Dump removed")
        m = j["meta"]
        if not m["title"]:
            return await self.review(j, "Set a title with /fix")
        targets = c["routes"].get(m["language"], c["posters"])
        if not targets:
            return await self.review(j, "Configure poster destinations")
        if c["autosend"] and not c["files"]:
            return await self.review(j, "Configure file channel")
        if "match" not in j:
            matches = [
                x
                async for x in self.db.jobs.find({"state": "sent", "kind": "release"})
                if identity(x["meta"]) == identity(m)
                and x["meta"]["language"] == m["language"]
                and x["meta"]["quality"] == m["quality"]
            ]
            if not matches:
                candidates = [
                    x
                    async for x in self.db.jobs.find(
                        {"state": "sent", "kind": "release"}
                    )
                    if identity(x["meta"])[0] == identity(m)[0]
                    and x["meta"]["episode"] == m["episode"]
                ]
                if candidates:
                    return await self.review(
                        j, "Inexact release match. Use /match or mark manual"
                    )
            if len(matches) > 1:
                return await self.review(j, "Multiple release matches. Use /match")
            await self.patch(j, match=matches[0]["_id"] if matches else None)
        art = {}
        if c["tmdb"] and os.getenv("TMDB_API_KEY") and j.get("tmdb") != 0:
            try:
                art = await self.artwork(m, j.get("tmdb"))
            except (
                ClientError,
                OSError,
                ValueError,
                KeyError,
                TypeError,
                AttributeError,
            ):
                if j.get("tmdb"):
                    return await self.review(j, "Check TMDB ID")
                logger.warning("TMDB unavailable, using text")
            if art is None:
                return await self.review(j, "Ambiguous TMDB match. Use /fix")
        fields = m | {
            "name": j["name"],
            "size": j["size"],
            "languages": ", ".join(m["languages"]) or m["language"],
        }
        caption = render("file", c["file"], fields)[:1000]
        await self.patch(j, caption=caption)
        for dest in dict.fromkeys([c["files"] if c["autosend"] else 0, c["backup"]]):
            if dest and str(dest) not in j.get("copies", {}):
                copy = await self.bot.copy_message(
                    dest, j["chat"], j["message"], caption=caption
                )
                await self.patch(j, copies=j.get("copies", {}) | {str(dest): copy.id})
        if c["autosend"]:
            await self.patch(j, delivery=[c["files"], j["copies"][str(c["files"])]])
        if not j.get("url"):
            await self.patch(j, url=await self.link(j["token"], c))
        for chat in dict.fromkeys(targets):
            await self.publish(chat, j, c, art)
        if j["match"]:
            await self.db.jobs.update_one(
                {"_id": j["match"]}, {"$set": {"state": "complete"}}
            )
        await self.patch(j, state="published", reason="")

    async def publish(self, chat, j, c, art):
        m = j["meta"]
        key = [j["chat"], chat, *identity(m)[:3], m["language"]]
        posts = self.db.posts
        post = await posts.find_one({"key": str(key)})
        if not post:
            post = {
                "_id": ObjectId(),
                "key": str(key),
                "token": token(),
                "chat": chat,
                "items": [],
            }
            await posts.insert_one(post)
        if post.get("sending"):
            raise ValueError("Check interrupted poster")
        items = [x for x in post["items"] if x["id"] != j["_id"]]
        items.append(
            {
                "id": j["_id"],
                "episode": m["episode"],
                "quality": m["quality"],
                "url": j["url"],
                "size": j["size"],
                "languages": m["languages"] or [m["language"]],
            }
        )
        items.sort(key=lambda x: (int(x["episode"].split("-")[0] or 0), x["quality"]))
        heading = render(
            "series" if m["season"] is not None else "movie",
            c["series" if m["season"] is not None else "movie"],
            m,
        )
        languages = ", ".join(sorted({lang for x in items for lang in x["languages"]}))
        lines = []
        for x in items:
            label = (
                ("EP " + x["episode"] + " · " if x["episode"] else "")
                + x["quality"]
                + " · "
                + x["size"]
            )
            lines.append(f'<a href="{escape(x["url"])}">{escape(label)}</a>')
        url = await self.link(post["token"], c)

        def body(links):
            return render(
                "poster",
                escape(c["poster"]),
                {
                    "heading": escape(heading),
                    "languages": escape(languages),
                    "links": links,
                },
            )

        caption = body("\n".join(lines))
        if len(caption) > 1000:
            caption = body(f"{len(items)} files · Choose below")
        keys = Keys(
            [
                [
                    button(
                        "Get File"
                        if len(items) == 1
                        else f"Choose files ({len(items)})",
                        url,
                    )
                ]
            ]
        )
        path = art.get("backdrop_path" if c["landscape"] else "poster_path") or art.get(
            "poster_path"
        )
        photo = post.get("photo", bool(path))
        if post.get("message"):
            try:
                edit = (
                    self.bot.edit_message_caption
                    if photo
                    else self.bot.edit_message_text
                )
                await edit(
                    chat, post["message"], caption, parse_mode=HTML, reply_markup=keys
                )
            except MessageNotModified:
                pass
            mid = post["message"]
        else:
            await posts.update_one(
                {"_id": post["_id"]}, {"$set": {"sending": True, "pending": j["_id"]}}
            )
            if photo:
                try:
                    sent = await self.bot.send_photo(
                        chat,
                        "https://image.tmdb.org/t/p/w780" + path,
                        caption=caption,
                        parse_mode=HTML,
                        reply_markup=keys,
                    )
                except Exception as e:
                    if type(e).__name__ not in (
                        "WebpageCurlFailed",
                        "WebpageMediaEmpty",
                        "PhotoInvalidDimensions",
                        "MediaEmpty",
                    ):
                        raise
                    photo = False
            if not photo:
                sent = await self.bot.send_message(
                    chat,
                    caption,
                    parse_mode=HTML,
                    reply_markup=keys,
                    disable_web_page_preview=True,
                )
            mid = sent.id
        await posts.update_one(
            {"_id": post["_id"]},
            {
                "$set": {
                    "message": mid,
                    "photo": photo,
                    "items": items,
                    "sending": False,
                }
            },
        )

    async def step(self):
        if (await self.config())["paused"]:
            return False
        j = await self.db.jobs.find_one_and_update(
            {"state": "ready", "after": {"$not": {"$gt": time.time()}}},
            {"$set": {"state": "sending"}},
            sort=[("created", 1)],
        )
        if not j:
            return False
        try:
            await self.process(j)
        except FloodWait as e:
            # A rejected Telegram operation did not create a remote message.
            await self.db.posts.update_many(
                {"sending": True, "pending": j["_id"], "uncertain": {"$ne": True}},
                {"$set": {"sending": False}},
            )
            await self.patch(j, state="ready", after=time.time() + e.value)
        except Exception as e:  # noqa: BLE001 - preserve uncertain sends for owner review
            logger.warning("Job %s failed (%s)", j["_id"], type(e).__name__)
            await self.review(j, f"{type(e).__name__} — verify Telegram before retry")
        return True
