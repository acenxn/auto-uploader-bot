import pytest

from autoposter.settings import validate, value


def test_config():
    with pytest.raises(ValueError):
        validate({"global": {"dumps": [-1]}, "-1": {"routes": {"multi": [-1]}}})
    with pytest.raises(ValueError):
        value("file", "{name.__class__}")
    with pytest.raises(ValueError):
        value("interval", "2")
