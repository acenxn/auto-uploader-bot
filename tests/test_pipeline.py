from types import SimpleNamespace as NS
from unittest.mock import AsyncMock

import pytest

from autoposter.controls import Controls
from autoposter.releases import discover, parse


def media(name, mid=1):
    return NS(
        chat=NS(id=-2),
        id=mid,
        caption="",
        video=NS(file_name=name, file_size=1000, file_unique_id=str(mid)),
        document=None,
    )


@pytest.mark.asyncio
async def test_pipeline(app, monkeypatch):
    name = "River.2026.Tamil.720p.mkv"
    magnet = "magnet:?xt=urn:btih:" + "a" * 40 + "&dn=" + name
    feed = b'<rss version="2.0"><channel><item><link>https://example.org/thread</link></item></channel></rss>'
    fetch = AsyncMock(side_effect=[feed, f'<a href="{magnet}">Download</a>'.encode()])
    monkeypatch.setattr("autoposter.releases.fetch", fetch)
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
