import pytest
from aiohttp import ClientSession

from autoposter.app import health


@pytest.mark.asyncio
async def test_health(app, monkeypatch):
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
