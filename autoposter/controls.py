import asyncio
import re
import time
from html import escape

from bson import ObjectId
from wzgram import enums
from wzgram.types import InlineKeyboardButton as Button
from wzgram.types import InlineKeyboardMarkup as Keys

from .engine import button
from .releases import extract, parse
from .settings import DEFAULTS, FIELDS, HELP, SCOPED, SECTIONS, validate, value


def btn(text, data, style="PRIMARY"):
    return Button(text, callback_data=data, style=getattr(enums.ButtonStyle, style))


def rows(buttons):
    return [buttons[i : i + 2] for i in range(0, len(buttons), 2)]


class Controls:
    def __init__(self, e):
        self.e = e
        self.pending = None
        self.scope = "global"
        self.delivery_lock = asyncio.Lock()

    async def menu(self, section="Home"):
        c = await self.e.config(self.scope)
        keys = []
        text = f"⚙️ {section} · {self.scope}\n"
        if section == "Home":
            keys = rows(
                [
                    btn(s, "menu:" + s)
                    for s in SECTIONS
                    if self.scope == "global"
                    or SCOPED.intersection(SECTIONS[s].split())
                ]
            )
            keys += rows(
                [btn("Global", "scope:global")]
                + [btn(str(i), "scope:" + str(i)) for i in c["dumps"]]
            )
            keys += [
                [btn("Queue", "queue"), btn("Statistics", "stats", "SUCCESS")],
                [btn("Reset overrides", "reset", "DANGER")],
            ]
            text += "Choose a section or switch between global and dump settings."
        else:
            for k in SECTIONS[section].split():
                if self.scope != "global" and k not in SCOPED:
                    continue
                v = c[k]
                text += f"\n{k} = {str(v)[:250]}"
                keys.append(
                    [
                        btn(
                            k.replace("_", " ").title() + (" ✓" if v is True else ""),
                            "set:" + k,
                            "SUCCESS" if v is True else "PRIMARY",
                        )
                    ]
                )
            keys.append([btn("Back", "menu:Home")])
        return text, Keys(keys)

    async def save(self, k, v):
        col = self.e.db.settings
        doc = await col.find_one({"_id": "config"}) or {"_id": "config"}
        if k is None:
            doc.pop(self.scope, None)
        elif v is None:
            doc.setdefault(self.scope, {}).pop(k, None)
        else:
            doc.setdefault(self.scope, {})[k] = v
        validate(doc)
        await col.replace_one({"_id": "config"}, doc, upsert=True)
        self.e.wake.set()

    async def queue(self, query, page=0):
        col = self.e.db.jobs
        filt = {"state": {"$in": ["approval", "review", "ready", "sent", "skipped"]}}
        if query:
            if query.startswith("#"):
                filt = {"state": query[1:]}
            else:
                filt = {"name": {"$regex": re.escape(query), "$options": "i"}}
        keys = []
        lines = ["Jobs · newest first"]
        async for j in col.find(filt).sort("created", -1).skip(page * 10).limit(10):
            i = str(j["_id"])
            lines.append(
                f"{i} · {j['state']}\n{j['name'][:130]} {j.get('reason', '')[:80]}"
            )
            if j["state"] in ("review", "approval", "filtered", "ready"):
                keys.append(
                    [
                        btn("Run " + i[-5:], "run:" + i, "SUCCESS"),
                        btn("Skip " + i[-5:], "skip:" + i, "DANGER"),
                    ]
                )
        if not query or (query.startswith("#") and len(query) < 25):
            if page:
                keys.append([btn("Previous", f"queue:{page - 1}:{query}")])
            if await col.count_documents(filt) > (page + 1) * 10:
                keys.append([btn("Next", f"queue:{page + 1}:{query}")])
        await self.e.bot.send_message(
            self.e.owner, "\n\n".join(lines), reply_markup=Keys(keys) if keys else None
        )

    async def action(self, i, state, **fields):
        result = await self.e.db.jobs.update_one(
            {
                "_id": ObjectId(i),
                "state": {
                    "$in": ["review", "approval", "filtered", "ready", "skipped"]
                },
            },
            {"$set": dict(state=state, reason="", after=0, **fields)},
        )
        if not result.matched_count:
            raise ValueError

    async def stats(self):
        jobs = self.e.db.jobs
        counts = [
            f"{s} · {await jobs.count_documents({'state': s})}"
            for s in (
                "filtered",
                "approval",
                "ready",
                "sending",
                "sent",
                "review",
                "complete",
                "published",
            )
        ]
        await self.e.notify(
            "\n".join(counts)
            + f"\nFeed errors {self.e.errors}\nPaused {(await self.e.config())['paused']}"
        )

    async def callback(self, _, q):
        data = q.data
        if not q.message or q.message.chat.id != q.from_user.id:
            return await q.answer()
        if data.startswith(("page:", "batch:")):
            await q.answer()
            _, t, p = data.split(":")
            return await self.deliver(
                q.from_user.id, t, int(p), data.startswith("batch:")
            )
        if q.from_user.id != self.e.owner:
            return await q.answer("Owner only")
        await q.answer()
        async with self.e.lock:
            op, _, k = data.partition(":")
            self.pending = None
            section = "Home"
            if op == "menu":
                section = k
            elif op == "scope":
                self.scope = k
            elif op == "stats":
                return await self.stats()
            elif op == "queue":
                number, _, query = k.partition(":")
                return await self.queue(query, int(number or 0))
            elif op in ("run", "skip"):
                await self.action(k, "ready" if op == "run" else "skipped")
                return await self.queue("")
            elif op == "reset":
                return await q.message.edit_text(
                    f"Reset {self.scope} settings?",
                    reply_markup=Keys(
                        [
                            [
                                btn("Confirm", "confirm:" + self.scope, "DANGER"),
                                btn("Cancel", "menu:Home"),
                            ]
                        ]
                    ),
                )
            elif op == "confirm" and k == self.scope:
                await self.save(None, None)
            elif op == "set":
                if self.scope != "global" and k not in SCOPED:
                    return
                section = next(
                    s for s, fields in SECTIONS.items() if k in fields.split()
                )
                if isinstance(DEFAULTS[k], bool):
                    await self.save(k, not (await self.e.config(self.scope))[k])
                else:
                    self.pending = k
                    hint = HELP.get(k, "Channel ID")
                    if k in FIELDS:
                        hint = " ".join("{" + x + "}" for x in FIELDS[k].split())
                    return await q.message.edit_text(
                        f"Enter {k} · {self.scope}\n{hint}\nSend - to reset.",
                        reply_markup=Keys([[btn("Cancel", "menu:" + section)]]),
                    )
            text, keys = await self.menu(section)
            if q.message.text != text:
                await q.message.edit_text(text, reply_markup=keys)

    async def message(self, _, m):
        cmd, _, arg = m.text.strip().partition(" ")
        uid = m.from_user.id
        if cmd == "/start" and arg:
            return await self.deliver(uid, arg)
        if uid != self.e.owner:
            return await m.reply_text("Open a Get File link from a poster.")
        async with self.e.lock:
            if self.pending and cmd not in (
                "/settings",
                "/cancel",
                "/pause",
                "/resume",
            ):
                k = self.pending
                v = None if m.text.strip() == "-" else value(k, m.text.strip())
                if k in FIELDS and v:
                    await m.reply_text(
                        "Preview\n"
                        + v.format(
                            title="Sample",
                            year="2026",
                            name="Sample.mkv",
                            languages="Tamil",
                            quality="1080p",
                            size="800 MiB",
                            heading="Sample 2026",
                            links="Get File",
                            season=1,
                            episode="01",
                        )
                    )
                await self.save(k, v)
                self.pending = None
                return await m.reply_text("Saved")
            self.pending = None
            if cmd in ("/settings", "/botsettings", "/start", "/cancel"):
                self.scope = "global"
                text, keys = await self.menu()
                return await m.reply_text(text, reply_markup=keys)
            if cmd in ("/status", "/stats"):
                return await self.stats()
            if cmd in ("/queue", "/search"):
                return await self.queue(arg)
            if cmd == "/submit":
                if not arg.startswith("magnet:?") or any(x.isspace() for x in arg):
                    raise ValueError
                found = list(extract(f'<a href="{escape(arg)}"></a>'))
                if not found:
                    raise ValueError
                key, name, link = found[0]
                i = await self.e.enqueue(
                    key,
                    "release",
                    name or key,
                    "approval",
                    meta=parse(name),
                    link=link,
                    site="manual",
                )
                return await m.reply_text(
                    "Queued for /queue approval" if i else "Already recorded"
                )
            if cmd == "/check":
                self.e.wake.set()
            elif cmd in ("/pause", "/resume"):
                self.scope = "global"
                await self.save("paused", cmd == "/pause")
            elif cmd == "/sent":
                i, mid = arg.split()
                res = await self.e.db.jobs.update_one(
                    {"_id": ObjectId(i), "kind": "release", "state": "review"},
                    {"$set": {"state": "sent", "command_id": int(mid), "reason": ""}},
                )
                if not res.matched_count:
                    raise ValueError
            elif cmd == "/retry":
                await self.action(arg, "ready")
            elif cmd in ("/fix", "/match"):
                i, a, *rest = arg.split(" ", 2)
                j = await self.e.db.jobs.find_one(
                    {"_id": ObjectId(i), "kind": "file", "state": "review"}
                )
                if not j:
                    raise ValueError
                if cmd == "/fix":
                    meta = parse(rest[0]) if rest else j["meta"]
                    await self.action(i, "ready", meta=meta, tmdb=int(a))
                else:
                    match = None if a == "-" else ObjectId(a)
                    if match and not await self.e.db.jobs.find_one(
                        {"_id": match, "kind": "release"}
                    ):
                        raise ValueError
                    await self.action(i, "ready", match=match)
            elif cmd == "/resolve":
                i, mid, mode = arg.split()
                if mode not in ("photo", "text") or int(mid) < 0:
                    raise ValueError
                res = await self.e.db.posts.update_one(
                    {"_id": ObjectId(i), "sending": True},
                    {
                        "$set": {
                            "message": int(mid),
                            "photo": mode == "photo",
                            "sending": False,
                            "uncertain": False,
                        }
                    },
                )
                if not res.matched_count:
                    raise ValueError
            elif cmd == "/pending":
                lines = [
                    f"{p['_id']} · {p['chat']}"
                    async for p in self.e.db.posts.find({"sending": True}).limit(30)
                ]
                return await m.reply_text("\n".join(lines) or "No interrupted posts")
            else:
                return await m.reply_text(
                    "/settings /status /queue /submit /search /check /pause /resume /retry /fix /match /pending /resolve"
                )
            await m.reply_text("Done")

    async def deliver(self, uid, t, page=0, batch=False):
        e = self.e
        post = await e.db.posts.find_one({"token": t})
        if post:
            items = post["items"][page * 8 : page * 8 + 8]
            if len(post["items"]) > 1 and not batch:
                keys = [
                    [
                        button(
                            " ".join([x["episode"], x["quality"], x["size"]]), x["url"]
                        )
                    ]
                    for x in items
                ]
                keys.append([btn("Get this page", f"batch:{t}:{page}", "SUCCESS")])
                if page:
                    keys.append([btn("Previous", f"page:{t}:{page - 1}")])
                if (page + 1) * 8 < len(post["items"]):
                    keys.append([btn("Next", f"page:{t}:{page + 1}")])
                return await e.bot.send_message(
                    uid, "Choose a file", reply_markup=Keys(keys)
                )
            jobs = [await e.db.jobs.find_one({"_id": x["id"]}) for x in items]
        else:
            jobs = [
                await e.db.jobs.find_one(
                    {"token": t, "kind": "file", "state": "published"}
                )
            ]
        async with self.delivery_lock:
            for j in jobs:
                if not j:
                    return await e.bot.send_message(uid, "File unavailable")
                chat, mid = j.get("delivery", (j["chat"], j["message"]))
                sent = await e.bot.copy_message(uid, chat, mid, caption=j["caption"])
                ttl = (await e.config(j["chat"]))["delete_seconds"]
                if ttl:
                    await e.db.expiry.insert_one(
                        {"chat": uid, "message": sent.id, "due": time.time() + ttl}
                    )
