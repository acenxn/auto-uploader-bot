import os
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock
from uuid import uuid4

import pytest
from mongomock_motor import AsyncMongoMockClient
from pymongo import AsyncMongoClient
from wzgram import Client

from bot import register
from controls import Controls
from engine import Engine
from releases import allowed, discover, parse
from settings import DEFAULTS, validate, value


@pytest.fixture
async def app():
    bot = AsyncMock(spec=Client)
    bot.me = NS(username="test")
    bot.send_message.return_value = NS(id=9)
    bot.copy_message.return_value = NS(id=10)
    bot.send_photo.return_value = NS(id=11)
    user = AsyncMock(spec=Client)
    user.send_message.return_value = NS(id=3)
    client = (
        AsyncMongoClient(os.environ["TEST_MONGO"], serverSelectionTimeoutMS=4000)
        if os.getenv("TEST_MONGO")
        else AsyncMongoMockClient()
    )
    db = client["test_" + uuid4().hex]
    e = Engine(db, bot, user, None, 42)
    await e.init()
    await db.settings.insert_one(
        {
            "_id": "config",
            "global": {
                "group": -1,
                "dumps": [-2],
                "posters": [-3],
                "files": -4,
                "autosend": True,
                "tmdb": False,
            },
        }
    )
    yield e
    if os.getenv("TEST_MONGO"):
        await client.drop_database(db.name)
        await client.close()


def media(name, mid=1):
    return NS(
        chat=NS(id=-2),
        id=mid,
        caption="",
        video=NS(file_name=name, file_size=1000, file_unique_id=str(mid)),
        document=None,
    )


def test_parse():
    m = parse("Example.S01E21.1080p.[Tam + Tel].mkv")
    assert (m["title"], m["season"], m["episode"], m["language"]) == (
        "Example",
        1,
        "21",
        "multi",
    )
    assert parse("Series S02 EP (21-24) Tamil")["episode"] == "21-24"
    assert not allowed(parse("Example Tamil CAM 720p"), DEFAULTS)
    assert not allowed(parse("Example Tamil PreDVD"), DEFAULTS)
    assert allowed(m, DEFAULTS | {"languages": ["multi"], "qualities": ["1080p"]})
    assert not allowed(m, DEFAULTS | {"languages": ["tamil"]})


def test_config():
    with pytest.raises(ValueError):
        validate({"global": {"dumps": [-1]}, "-1": {"routes": {"multi": [-1]}}})
    with pytest.raises(ValueError):
        value("file", "{name.__class__}")
    with pytest.raises(ValueError):
        value("interval", "2")


@pytest.mark.asyncio
async def test_pipeline(app, monkeypatch):
    name = "River.2026.Tamil.720p.mkv"
    magnet = "magnet:?xt=urn:btih:" + "a" * 40 + "&dn=" + name
    feed = b'<rss version="2.0"><channel><item><link>https://example.org/thread</link></item></channel></rss>'
    fetch = AsyncMock(side_effect=[feed, f'<a href="{magnet}">Download</a>'.encode()])
    monkeypatch.setattr("releases.fetch", fetch)
    [(key, title, link)] = [r async for r in discover(None, "https://example.org")]
    for _ in range(2):
        await app.enqueue(key, "release", title, link=link, meta=parse(title))
    await app.step()
    app.user.send_message.assert_awaited_once_with(
        -1, "/qbleech " + magnet, disable_web_page_preview=True
    )
    await app.ingest(media(name))
    await app.step()
    assert await app.db.jobs.count_documents({"state": "complete"}) == 1
    post = await app.db.posts.find_one({})
    assert post["chat"] == -3
    await Controls(app).deliver(50, post["token"])
    assert app.bot.copy_message.await_args.args == (50, -4, 10)
    await app.init()
    await app.ingest(media(name))
    assert not await app.step()
    app.bot.send_message.assert_awaited_once()
    await app.ingest(media("River.2026.Tamil.1080p.mkv", 2))
    await app.step()
    app.bot.edit_message_text.assert_awaited_once()
    await Controls(app).deliver(50, post["token"], batch=True)
    assert app.bot.copy_message.await_count == 5


@pytest.mark.asyncio
async def test_photo_series(app, monkeypatch):
    monkeypatch.setenv("TMDB_API_KEY", "fixture")
    await app.db.settings.update_one(
        {},
        {"$set": {"-2": {"tmdb": True, "landscape": True, "routes": {"multi": [-9]}}}},
    )
    app.artwork = AsyncMock(return_value={"backdrop_path": "/art.jpg"})
    for ep in [2, 1]:
        await app.ingest(media(f"River S01E0{ep} [Tam + Tel] 1080p.mkv", ep))
        await app.step()
    assert app.bot.send_photo.await_args.args == (
        -9,
        "https://image.tmdb.org/t/p/w780/art.jpg",
    )
    text = app.bot.edit_message_caption.await_args.args[2]
    assert text.index("EP 01") < text.index("EP 02")


@pytest.mark.asyncio
async def test_interruption(app):
    await app.enqueue("a", "release", "Movie", state="sending")
    await app.init()
    assert not await app.step()
    assert await app.db.jobs.count_documents({"state": "review"}) == 1
    app.user.send_message.assert_not_awaited()


@pytest.mark.asyncio
async def test_owner(app):
    ui = Controls(app)
    msg = NS(from_user=NS(id=3), text="/pause", reply_text=AsyncMock())
    await ui.message(None, msg)
    assert not (await app.config())["paused"]
    msg.from_user.id = 42
    await ui.message(None, msg)
    assert (await app.config())["paused"]
    register(Engine(app.db, Client("test", in_memory=True), app.user, None, 42))


@pytest.mark.asyncio
async def test_review_and_retry(app, monkeypatch):
    monkeypatch.setenv("TMDB_API_KEY", "test")
    await app.db.settings.update_one({}, {"$set": {"global.tmdb": True}})
    app.artwork = AsyncMock(return_value=None)
    job = await app.ingest(media("Example 2026 Tamil.mkv"))
    await app.step()
    app.bot.copy_message.assert_not_awaited()
    assert (await app.db.jobs.find_one({"_id": job}))["state"] == "review"
    ui = Controls(app)
    await ui.message(
        None, NS(from_user=NS(id=42), text=f"/fix {job} 0", reply_text=AsyncMock())
    )
    await app.step()
    assert await app.db.posts.count_documents({}) == 1


@pytest.mark.asyncio
async def test_uncertain_post(app):
    i = await app.ingest(media("Example 2026 Tamil.mkv"))
    app.bot.send_message.side_effect = [TimeoutError(), NS(id=5)]
    await app.step()
    p = await app.db.posts.find_one({})
    assert p["sending"]
    await app.init()
    ui = Controls(app)
    await ui.message(
        None,
        NS(
            from_user=NS(id=42),
            text=f"/resolve {p['_id']} 55 text",
            reply_text=AsyncMock(),
        ),
    )
    await ui.action(i, "ready")
    await app.step()
    assert app.bot.edit_message_text.await_args.args[:2] == (-3, 55)
    app.bot.copy_message.assert_awaited_once()


@pytest.mark.asyncio
async def test_wrong_year_and_pause(app):
    await app.enqueue(
        "r", "release", "Example", state="sent", meta=parse("Example 2025 Tamil")
    )
    await app.ingest(media("Example 2026 Tamil.mkv"))
    await Controls(app).save("paused", True)
    assert not await app.step()
    await Controls(app).save("paused", False)
    assert await app.step()
    assert await app.db.jobs.count_documents({"state": "review"}) == 1
    app.bot.copy_message.assert_not_awaited()


@pytest.mark.asyncio
async def test_manual_and_floodwait(app):
    from wzgram.errors import FloodWait

    ui = Controls(app)
    await ui.message(
        None,
        NS(
            from_user=NS(id=42),
            text="/submit magnet:?xt=urn:btih:" + "b" * 40 + "&dn=Example",
            reply_text=AsyncMock(),
        ),
    )
    j = await app.db.jobs.find_one({"state": "approval"})
    assert j["name"] == "Example"
    await ui.action(str(j["_id"]), "ready")
    app.user.send_message.side_effect = FloodWait(30)
    await app.step()
    assert not await app.step()
    app.user.send_message.assert_awaited_once()


@pytest.mark.asyncio
async def test_settings_menu(app):
    ui = Controls(app)
    msg = NS(text="", chat=NS(id=42), edit_text=AsyncMock())
    q = NS(message=msg, from_user=NS(id=42), data="scope:-2", answer=AsyncMock())
    for data in ["scope:-2", "menu:Artwork", "set:landscape"]:
        q.data = data
        await ui.callback(None, q)
    assert (await app.config(-2))["landscape"]
    assert not (await app.config())["landscape"]


@pytest.mark.asyncio
async def test_health(app, monkeypatch):
    from aiohttp import ClientSession

    from bot import health

    monkeypatch.setenv("PORT", "0")
    app.bot.is_connected = app.user.is_connected = True
    runner = await health(app)
    try:
        async with ClientSession() as http:
            url = f"http://127.0.0.1:{runner.addresses[0][1]}/health"
            async with http.get(url) as r:
                assert r.status == 200
                assert (await r.json())["connected"]
            app.user.is_connected = False
            async with http.get(url) as r:
                assert r.status == 503
    finally:
        await runner.cleanup()
