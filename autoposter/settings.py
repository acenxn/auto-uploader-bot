import json
import re
from string import Formatter
from urllib.parse import urlsplit

DEFAULTS = {
    "tmv": "",
    "tbl": "",
    "interval": 120,
    "paused": False,
    "approval": False,
    "languages": [],
    "qualities": [],
    "cam": False,
    "predvd": False,
    "group": 0,
    "command": "/qbleech",
    "dumps": [],
    "posters": [],
    "routes": {},
    "files": 0,
    "backup": 0,
    "autosend": False,
    "tmdb": True,
    "landscape": False,
    "shortener": "",
    "delete_seconds": 0,
    "movie": "🎬 {title} {year}",
    "series": "📺 {title} · Season {season}",
    "poster": "{heading}\n🔊 {languages}\n{links}",
    "file": "{name}\n{quality} · {size}",
}
SECTIONS = {
    "Sources": "tmv tbl interval paused approval",
    "Filters": "languages qualities cam predvd",
    "WZML-X": "group command",
    "Channels": "dumps posters routes files backup autosend",
    "Artwork": "tmdb landscape",
    "Captions": "movie series poster file",
    "Delivery": "shortener delete_seconds",
}
SCOPED = {
    "posters",
    "routes",
    "files",
    "backup",
    "autosend",
    "tmdb",
    "landscape",
    "movie",
    "series",
    "poster",
    "file",
    "shortener",
    "delete_seconds",
}
FIELDS = {
    "movie": "title year",
    "series": "title year season",
    "poster": "heading languages links",
    "file": "name title year season episode quality languages size",
}
HELP = {
    "tmv": "HTTPS site root or RSS XML URL",
    "tbl": "HTTPS site root or RSS XML URL",
    "routes": 'JSON mapping, e.g. {"tamil":[-100123],"multi":[-100456]}',
    "languages": "Comma separated, e.g. tamil,multi or empty for all",
    "qualities": "Comma separated, e.g. 720p,1080p,webdl,bluray",
    "shortener": "HTTPS API endpoint accepting api and url",
    "command": "Command only, e.g. /qbleech or /qbleech@MyBot",
    "interval": "Polling seconds, minimum 30",
    "delete_seconds": "0 disables deletion",
    "dumps": "Comma separated source channel IDs",
    "posters": "Comma separated poster channel IDs",
}


def render(key, template, values):
    for _, field, fmt, conv in Formatter().parse(template):
        if field is not None and (field not in FIELDS[key].split() or fmt or conv):
            raise ValueError
    return template.format_map(values)


def value(key, s):
    if s == "-":
        return DEFAULTS[key]
    if key in FIELDS:
        render(key, s, {x: x for x in FIELDS[key].split()})
        if len(s) > 450 or (key == "poster" and "{links}" not in s):
            raise ValueError
        return s
    if key in ("group", "files", "backup"):
        if int(s) >= 0:
            raise ValueError
        return int(s)
    if key in ("interval", "delete_seconds"):
        if int(s) < (30 if key == "interval" else 0):
            raise ValueError
        return int(s)
    if key in ("tmv", "tbl", "shortener"):
        u = urlsplit(s)
        if (
            u.scheme != "https"
            or not u.hostname
            or u.username
            or (key == "shortener" and u.query)
        ):
            raise ValueError
        return s
    if key == "command":
        if not re.fullmatch(r"/\w+(?:@\w+)?", s):
            raise ValueError
        return s
    if key == "routes":
        d = json.loads(s.lower())
        if not isinstance(d, dict) or any(
            not isinstance(v, list) or any(type(i) != int or i >= 0 for i in v)
            for v in d.values()
        ):
            raise ValueError
        return d
    items = [x.strip().lower() for x in s.split(",") if x.strip()]
    if key in ("dumps", "posters"):
        items = list(map(int, items))
        if any(i >= 0 for i in items):
            raise ValueError
    return list(dict.fromkeys(items))


def scoped(doc, chat=0):
    return DEFAULTS | doc.get("global", {}) | doc.get(str(chat), {})


def validate(doc):
    g = scoped(doc)
    for chat in g["dumps"]:
        c = scoped(doc, chat)
        targets = {c["files"], c["backup"], *c["posters"]}
        for ids in c["routes"].values():
            targets.update(ids)
        if targets.intersection(g["dumps"]):
            raise ValueError("Channel loop")
