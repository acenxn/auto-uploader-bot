import asyncio
import logging
import os
import time
from contextlib import AsyncExitStack

from aiohttp import ClientSession, ClientTimeout, web
from bson.errors import InvalidId
from dotenv import load_dotenv
from pymongo import AsyncMongoClient
from pymongo.errors import PyMongoError
from wzgram import Client, enums, filters, idle
from wzgram.errors import RPCError
from wzgram.handlers import CallbackQueryHandler, MessageHandler

from controls import Controls
from engine import Engine

logger = logging.getLogger(__name__)


async def worker(e):
    while True:
        if not await e.step():
            await asyncio.sleep(1)
        else:
            await asyncio.sleep(0.5)


async def cleanup(e):
    while True:
        async for item in e.db.expiry.find({"due": {"$lte": time.time()}}).limit(50):
            try:
                await e.bot.delete_messages(item["chat"], item["message"])
                await e.db.expiry.delete_one({"_id": item["_id"]})
            except (RPCError, OSError, ValueError):
                await e.db.expiry.update_one(
                    {"_id": item["_id"]}, {"$set": {"due": time.time() + 300}}
                )
                logger.warning("Deletion deferred")
        await asyncio.sleep(10)


async def catchup(e):
    # The user account can read channel history missed while the bot was offline.
    while True:
        for chat in (await e.config())["dumps"]:
            try:
                cursor = await e.db.offsets.find_one({"_id": chat})
                last = cursor["last"] if cursor else 0
                high = last
                async for msg in e.user.get_chat_history(
                    chat, limit=0 if cursor else 25, min_id=last
                ):
                    if msg.id <= last:
                        break
                    high = max(high, msg.id)
                    await e.ingest(msg)
                await e.db.offsets.update_one(
                    {"_id": chat}, {"$max": {"last": high}}, upsert=True
                )
                e.errors.pop(str(chat), None)
            except (RPCError, OSError, ValueError, PyMongoError) as err:
                e.errors[str(chat)] = type(err).__name__
        await asyncio.sleep(60)


async def health(e):
    async def check(_):
        ok = e.bot.is_connected and e.user.is_connected
        try:
            await e.db.command("ping")
        except PyMongoError:
            ok = False
        return web.json_response(
            {"connected": bool(ok), "source_errors": len(e.errors)},
            status=200 if ok else 503,
        )

    app = web.Application()
    app.router.add_get("/health", check)
    runner = web.AppRunner(app)
    await runner.setup()
    await web.TCPSite(runner, "0.0.0.0", int(os.getenv("PORT", "3000"))).start()
    return runner


def register(e):
    ui = Controls(e)

    def guard(fn):
        async def handle(client, update):
            try:
                await fn(client, update)
            except (InvalidId, ValueError, KeyError, IndexError, TypeError):
                await client.send_message(
                    update.from_user.id,
                    "Invalid value or expired action. Check /settings or /queue.",
                )
            except (RPCError, OSError, PyMongoError) as exc:
                logger.warning("Telegram request failed (%s)", type(exc).__name__)
                await client.send_message(
                    update.from_user.id, "Request failed. Please try again later."
                )

        return handle

    async def channel(_, m):
        await e.ingest(m)

    e.bot.add_handler(
        MessageHandler(
            guard(ui.message), filters.private & filters.text & filters.incoming
        )
    )
    e.bot.add_handler(CallbackQueryHandler(guard(ui.callback)))
    e.bot.add_handler(
        MessageHandler(channel, filters.channel & (filters.video | filters.document))
    )


async def main():
    load_dotenv()
    logging.basicConfig(level=logging.INFO)
    logging.getLogger("pyrogram").setLevel(logging.WARNING)
    required = [
        "API_ID",
        "API_HASH",
        "OWNER_ID",
        "BOT_TOKEN",
        "USER_SESSION",
        "DATABASE_URL",
    ]
    missing = [k for k in required if not os.getenv(k)]
    if missing:
        raise SystemExit("Missing configuration: " + ", ".join(missing))
    args = {
        "api_id": int(os.environ["API_ID"]),
        "api_hash": os.environ["API_HASH"],
        "in_memory": True,
        "parse_mode": enums.ParseMode.DISABLED,
    }
    bot = Client("publisher", bot_token=os.environ["BOT_TOKEN"], **args)
    user = Client(
        "dispatcher", session_string=os.environ["USER_SESSION"], no_updates=True, **args
    )
    async with AsyncExitStack() as stack:
        mongo = AsyncMongoClient(
            os.environ["DATABASE_URL"], serverSelectionTimeoutMS=6000
        )
        stack.push_async_callback(mongo.close)
        http = await stack.enter_async_context(
            ClientSession(timeout=ClientTimeout(total=25))
        )
        e = Engine(
            mongo[os.getenv("DATABASE_NAME", "autoposter")],
            bot,
            user,
            http,
            int(os.environ["OWNER_ID"]),
        )
        await e.init()
        register(e)
        await stack.enter_async_context(user)
        if user.me.is_bot:
            raise SystemExit("USER_SESSION must belong to a user")
        # Refresh access hashes for private groups on an in-memory user session.
        async for _ in user.get_dialogs():
            pass
        await stack.enter_async_context(bot)
        runner = await health(e)
        stack.push_async_callback(runner.cleanup)
        async with asyncio.TaskGroup() as group:
            tasks = [
                group.create_task(fn(e))
                for fn in (worker, cleanup, catchup, Engine.poll)
            ]
            await idle()
            for task in tasks:
                task.cancel()


if __name__ == "__main__":
    asyncio.run(main())
