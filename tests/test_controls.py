from types import SimpleNamespace as NS
from unittest.mock import AsyncMock

import pytest
from wzgram import Client

from autoposter.app import register
from autoposter.controls import Controls
from autoposter.engine import Engine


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
