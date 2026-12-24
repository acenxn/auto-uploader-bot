"""Feed extraction, filtering and media identity."""

import asyncio
import re
from urllib.parse import parse_qs, urljoin, urlsplit

import feedparser
from aiohttp import ClientError
from bs4 import BeautifulSoup

LANGS = {
    "tam": "tamil",
    "tel": "telugu",
    "mal": "malayalam",
    "kan": "kannada",
    "hin": "hindi",
    "eng": "english",
    "ben": "bengali",
    "mar": "marathi",
    "kor": "korean",
    "jpn": "japanese",
}
LANGS.update({v: v for v in LANGS.values()})
AUDIO = r"\b(?:" + "|".join(LANGS) + r"|multi|dual)\b"
QUALITY = r"\b(?:\d{3,4}p|4k|web[ .-]?(?:dl|rip)|blu[ .-]?ray|b[dr]rip|hd(?:rip|cam|ts)?|cam(?:rip)?|pre[ .-]?dvd|predvdrip|dvd(?:scr|rip)|x26[45]|hevc)\b"
EP = r"\b(?:s(\d{1,2})[ ._-]*)?ep?\s*\(?(\d{1,3})(?:\s*[-–]\s*(?:ep?)?(\d{1,3}))?\b"
YEAR = r"\b(?:19|20)\d{2}\b"


def parse(name, caption=""):
    name = re.sub(
        r"\.(mkv|mp4|avi|mov|torrent|webm|m4v|ts)$", "", name, flags=re.IGNORECASE
    )

    def clean(s):
        return (
            re.sub(
                r"^(?:@\w+|(?:www\.)?1?tamil(?:mv|blasters)\.\w+|tmv|tbl)\s*[-:]*\s*",
                "",
                s.strip(),
                flags=re.IGNORECASE,
            )
            .replace("_", " ")
            .replace(".", " ")
        )

    line = clean(name)
    text = line + " " + clean(caption)
    year = re.search(YEAR, text)
    ep = re.search(EP, text, re.IGNORECASE)
    title = re.split(f"{YEAR}|{EP}|{QUALITY}", line, 1, flags=re.IGNORECASE)[0].strip(
        " -[({|"
    )
    title = re.sub(
        r"(?:[ +,|(\[\-]+(?:" + AUDIO + r")[\])]?)+$", "", title, flags=re.IGNORECASE
    ).strip(" -[({|")
    if not title and line:
        title = re.split(QUALITY + "|" + EP, line, 1, flags=re.IGNORECASE)[0].strip(
            " -[({|"
        )
    languages = sorted(
        {LANGS[x] for x in re.findall(AUDIO, text.lower()) if x in LANGS}
    )
    multi = len(languages) > 1 or bool(
        re.search(r"\b(multi|dual)\b", text, re.IGNORECASE)
    )
    quality = list(
        dict.fromkeys(
            re.sub("[ .-]", "", x.lower())
            for x in re.findall(QUALITY, text, re.IGNORECASE)
        )
    )
    season = int(ep[1] or 1) if ep else None
    episode = (ep[2].zfill(2) + ("-" + ep[3].zfill(2) if ep[3] else "")) if ep else ""
    return {
        "title": title,
        "year": year[0] if year else "",
        "season": season,
        "episode": episode,
        "languages": languages,
        "language": "multi" if multi else next(iter(languages), "unknown"),
        "quality": " ".join(quality) or "unknown",
    }


def allowed(m, c):
    q = m["quality"]
    if not c["cam"] and re.search("cam|hdts", q):
        return False
    if not c["predvd"] and "predvd" in q:
        return False
    if c["languages"] and m["language"] not in c["languages"]:
        return False
    return not c["qualities"] or any(x in q.split() for x in c["qualities"])


def identity(m):
    return (
        re.sub(r"\W+", "", m["title"].casefold()),
        m["year"],
        m["season"],
        m["episode"],
    )


def extract(page):
    soup = BeautifulSoup(page, "lxml")
    torrents = soup.select('a[data-fileext="torrent"][href]')
    magnets = soup.select('a[href^="magnet:?"]')
    for i, a in enumerate(magnets):
        link = a["href"].strip()
        params = parse_qs(urlsplit(link).query)
        key = next(
            (
                x[9:].lower()
                for x in params.get("xt", [])
                if x.lower().startswith("urn:btih:")
            ),
            None,
        )
        if not key or not re.fullmatch("[a-f0-9]{40}|[a-z2-7]{32}", key):
            continue
        name = next(iter(params.get("dn", [])), "")
        if not name and len(torrents) == len(magnets):
            name = torrents[i].get_text(strip=True) or torrents[i].get("title", "")
        yield key, name, link


async def fetch(http, url):
    async with http.get(url, allow_redirects=False) as r:
        if r.status != 200:
            raise ValueError(f"HTTP {r.status}")
        data = bytearray()
        async for chunk in r.content.iter_chunked(65536):
            data.extend(chunk)
            if len(data) > 6_000_000:
                raise ValueError("Page too large")
        return bytes(data)


async def discover(http, base):
    url = base if ".xml" in base else base.rstrip("/") + "/index.php?/discover/all.xml/"
    feed = await asyncio.to_thread(feedparser.parse, await fetch(http, url))
    if not feed.version:
        raise ValueError("Invalid RSS")
    failures = 0
    seen = set()
    for entry in feed.entries[:25]:
        thread = urljoin(url, entry.get("link", ""))
        if urlsplit(thread)[:2] != urlsplit(url)[:2] or thread in seen:
            continue
        seen.add(thread)
        try:
            page = await fetch(http, thread)
        except (ClientError, OSError, ValueError):
            failures += 1
            continue
        for key, name, link in extract(page):
            yield key, name or entry.get("title", ""), link
    if failures:
        raise ValueError(f"{failures} unreachable threads")
