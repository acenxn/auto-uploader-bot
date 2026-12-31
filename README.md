# Auto Uploader & Poster Bot

A single owner manages feeds, WZML-X submissions and Telegram poster channels. WZML-X runs separately and owns the download, media processing and upload. This service never stores video bytes locally. Run **one publisher replica** per database.

## Rust implementation

See the [Rust publisher guide](rust/README.md) for setup, testing and migration. The Rust version has a separate Docker build, user session and Compose project. Use one publisher per bot token and database. The commands below apply to Python.

## Repository layout

Run commands from the repository root. With dependencies installed, a configured `.env` and MongoDB available, start the publisher with `python bot.py`.

| Path | Purpose |
| --- | --- |
| `bot.py` | Entry point for local runs and Docker |
| `autoposter/app.py` | Telegram clients, event handlers, background tasks and health endpoint |
| `autoposter/controls.py` | Owner commands, menus and file delivery |
| `autoposter/engine.py` | Job queue, dispatch, artwork and publishing |
| `autoposter/releases.py` | Feed discovery, filename parsing and filtering |
| `autoposter/settings.py` | Defaults, validation and template rendering |
| `tests/` | Tests by feature, with shared setup in `conftest.py` |

The root `requirements*.in` files list direct dependencies. Their generated `.txt` counterparts pin the runtime and development environments.

## Deploy

1. Copy `.env.example` to `.env`. Set API_ID and API_HASH from my.telegram.org, BOT_TOKEN from BotFather, your numeric OWNER_ID, and a WZGram USER_SESSION for the account authorized to command WZML-X. Keep credentials private. Replace any credentials exposed in older archives.
2. Optional TMDB_API_KEY enables TMDB v3 artwork. SHORTENER_KEY enables a configured HTTPS shortener that accepts GET parameters `api` and `url` and returns JSON with `shortenedUrl`. Otherwise the bot uses direct Telegram links. Anyone with a valid link can request the file.
3. Run `docker compose up -d --build` and check `docker compose logs -f publisher`. Compose starts MongoDB 8 on its internal network with a persistent volume and overrides DATABASE_URL. To use external MongoDB, run the image directly with `docker run --env-file .env autoposter:local` after `docker build -t autoposter:local .`. For a trusted build proxy use `docker build --secret id=proxy_ca,src=/etc/ssl/certs/ca-certificates.crt -t autoposter:local .`.
4. The host needs Telegram MTProto connectivity and HTTPS access to your sources, api.themoviedb.org, image.tmdb.org and optional shortener. The internal GET /health on PORT (default 3000) checks MongoDB and both clients. Feed errors appear separately. Docker checks this endpoint automatically.

To create a user session on a private computer with the dependencies installed, run the following in a Python file beside your .env. Sign in interactively. The string grants account access. Save it only in the secret configuration.

```python
import os
from dotenv import load_dotenv
from wzgram import Client

load_dotenv()
with Client(
    "setup",
    api_id=int(os.environ["API_ID"]),
    api_hash=os.environ["API_HASH"],
    in_memory=True,
) as user:
    print(user.export_session_string())
```

## Telegram setup

- Give the user account access to the WZML-X command group and dump history. Authorize it in WZML-X. Set WZML-X to upload into your dump channel. Add the publisher bot to dumps with read access and give it post and edit permissions in destinations. Use channels that permit copying.
- Start a private chat with the publisher. Send /pause before configuration. Open /settings, select WZML-X and set the negative group ID and command (default /qbleech). Commands are sent as the configured command followed by one magnet URI.
- In Channels enter comma-separated negative channel IDs for posters and dumps. Optional files and backup are single IDs. Enable autosend to deliver from the file channel. A dump cannot also be an output. The first history scan considers the most recent **25 messages** per dump, including preexisting files. Use a fresh test dump for initial setup. Later scans revisit messages since the last checkpoint.
- Set routes as JSON, for example `{"tamil":[-1001234567890],"multi":[-1009876543210]}`. Unmapped languages use posters. Select a dump on the home screen to override its destinations, captions, artwork or delivery options. Send a single dash to clear a text setting. Reset applies to the selected scope.
- In Filters use e.g. `tamil,multi` or clear for all. Qualities match any selected tag, such as `720p,1080p,webdl,bluray`. CAM and PreDVD start disabled. A short or missing filename can cause uncertain matches. Queue corrections are available below.
- Sources accepts current HTTPS TamilMV or TamilBlasters site roots or full XML feed URLs. Both use the supplied archives' forum feed format, same-origin thread links and magnet anchors. Use the final domain because redirects are disabled. Each poll inspects up to 25 recent entries, including the first poll. Polling defaults to 120 seconds, minimum 30. **Automatic dispatch is the default**. Enable approval before adding sources to review new matches. /resume starts processing. /pause stops new worker claims and polls while channel events are recorded. In-flight requests may finish.
- Templates use plain text with the displayed placeholders. Poster templates must retain {links}. A series is grouped per season, language category, source and destination. EP ranges stay together. Additional variants update the existing message. Large collections use an eight-file picker with page delivery. Set delete_seconds to 0 to keep delivered copies. Expiry only applies to private deliveries.

## Operations and recovery

| Command | Use |
| --- | --- |
| /status or /stats | Counts, pause state and source errors |
| /check | Request an immediate feed poll when active |
| /submit MAGNET | Queue a manual URI for approval |
| /queue | Review pending jobs and run or skip them |
| /search River | Search recent stored jobs by name, including filtered items |
| /search #review | Page through jobs in a state such as review, sent or filtered |
| /retry JOB | Requeue a reviewed, skipped, filtered or approval job |
| /sent JOB MESSAGE_ID | Mark an interrupted command as already sent after checking WZML-X |
| /fix JOB TMDB_ID [corrected filename] | Correct a review file and retry. Use 0 for text only |
| /match FILE_JOB RELEASE_JOB | Associate a review file with a release, or use - for a manual upload |
| /pending | List uncertain poster IDs and destination chats |
| /resolve POST MESSAGE_ID photo | Adopt an existing post before /retry. Use text for a text message or 0 text if no post exists |

Jobs use full IDs from the queue. Changing filters does not replay old entries. Submissions are deduplicated by magnet info hash and uploads by Telegram file identity per dump. A sent command only confirms Telegram accepted the message. WZML-X has no required callback here. A single exact metadata match completes a submission. Ambiguous or near matches go to review. Unrelated uploads are handled independently, so a completely renamed file may leave a submission marked sent. Check WZML-X directly for download errors. Confirm uncertain remote sends and copies before retrying. MongoDB and Telegram cannot commit atomically.

## Verification

Use Python 3.12 and install `python -m pip install -r requirements-dev.txt` in a virtual environment. Run `python -m pytest -q` or set TEST_MONGO to a disposable MongoDB URI to run against real storage. Each database test creates and removes its own random test database. Telegram, feed contents and artwork responses are simulated.

For the live smoke test, use private test destinations and approval mode. Submit a sample magnet you control, approve it, verify one command, one upload and one poster, open Get File, then restart the publisher. Check that replaying the same source produces no new command. Add a second quality to verify the post is edited. Verify TMDB attribution requirements for your deployment.
