import os
from types import SimpleNamespace as NS
from unittest.mock import AsyncMock
from uuid import uuid4

import pytest
from mongomock_motor import AsyncMongoMockClient
from pymongo import AsyncMongoClient
from wzgram import Client

from autoposter.engine import Engine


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
