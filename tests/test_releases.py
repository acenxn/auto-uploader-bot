from autoposter.releases import allowed, parse
from autoposter.settings import DEFAULTS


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
