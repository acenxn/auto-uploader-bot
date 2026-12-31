# Rust publisher

This directory contains the Rust implementation of the Telegram publisher. The repository root still runs the Python implementation. WZML-X continues to download and upload media separately. The publisher only handles metadata, messages and links.

## Trial deployment

Use a dedicated Telegram bot token, a private test group, and test channels. A Telegram bot can have only one Bot API poller and must have no webhook. The user account must be authorized in WZML-X and able to read the dump history. Give the bot access to copy from the dumps and post and edit in destination channels.

From this directory, copy `.env.example` to `.env`, restrict its permissions, and fill in `API_ID`, `API_HASH`, `OWNER_ID` and `BOT_TOKEN`. The owner ID is the positive numeric ID of your personal Telegram account. Leave optional provider keys empty if unused. Keep session files and secrets private.

```sh
docker compose build
docker compose run --rm --no-deps publisher login
docker compose up -d
docker compose logs -f publisher
```

Enter the user account phone number, login code and optional two-step password in the interactive terminal. Grammers stores authorization in the private session volume. Python's WZGram session string cannot be used here. The Compose project uses its own MongoDB volume and overrides DATABASE_URL. The health check calls `/health` internally. No host ports are required. Use `docker compose down` to stop while retaining the volumes.

## Owner setup

Send these commands in a private chat with the bot. Replace the example IDs with your test channels.

```text
/pause
/set approval true
/set group -1001234567890
/set dumps -1001234567891
/set posters -1001234567892
/settings
/resume
```

- Use `/set KEY VALUE` for global settings and `/set DUMP_ID KEY VALUE` for overrides. A dash resets a value. Lists are comma separated, routes use JSON, and booleans accept true or false. Use `/settings DUMP_ID` to inspect the effective configuration. For example, `/set -1001234567891 landscape true` changes artwork for one dump.
- Configure `tmv` or `tbl` with a trusted HTTPS site root or XML feed URL. The first poll checks 25 entries. The first dump scan checks 25 messages, including preexisting media. Subsequent scans resume from MongoDB checkpoints. Pausing stops new worker claims and feed polls. History recording continues.
- Run `/submit MAGNET` with authorized test content and approve via `/queue`. Verify exactly one command, one upload, one poster and one private delivery. Then check that a second quality edits the same post and restarting does not duplicate it. Approval defaults to off for feeds.
- Use `/status`, `/check`, `/search NAME`, `/search #review`, `/retry ID`, or `/skip ID`. Check Telegram before retrying any interrupted operation. Use `/pending` and `/resolve POST MESSAGE_ID photo` or `text` before retrying interrupted posters. The [operations guide](../README.md#operations-and-recovery) covers `/match`, `/fix` and `/sent`.
- Anyone with a valid file link can request it. Deletion timers apply to private copies only.

## Differences and cutover

The Rust bot uses the Telegram Bot API for bot operations and Grammers MTProto for the user account. Owner settings use commands and quick toggles. The bot receives live channel posts and the user account checks history approximately every ten seconds to recover missed uploads. Bot API rate limits with retry delays are requeued. User-session errors that reach the worker go to review. Existing Python menu callbacks may need to be reopened.

Keep only one publisher active per bot token and database. For migration, stop the Python worker, back up MongoDB, and first verify settings, existing file links, deduplication, queue states and grouped posters on a **copy** with isolated test destinations. The Rust implementation targets the Python collection names and keys. Full compatibility with production data needs verification. A live copy can contain ready jobs and source URLs, so disable dispatch and remove production routes before connecting a test bot. Never run a second publisher against a live database. To roll back, stop Rust, reconcile any sends since cutover and restart Python with its original session.

## Local development

Use stable Rust with a C compiler, Clang, CMake and pkg-config. For native execution set DATABASE_URL and SESSION_PATH in the local environment. Run `cargo run --release -- login` once, then `cargo run --release`.

```sh
cargo fmt --check
cargo test --locked --all-targets
TEST_MONGO=mongodb://127.0.0.1:27017 cargo test --locked --bin autoposter -- --ignored
cargo clippy --locked --all-targets
```

The integration test creates and drops a random test database and uses a local simulated Bot API. It does not contact a Telegram account or WZML-X.
