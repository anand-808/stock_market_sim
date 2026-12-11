"""A saved session from older code must load when newer code adds a field to a frozen dataclass (Settings)."""
import dataclasses

from optionselling.config import DEFAULT
from optionselling.session_store import backfill


def test_frozen_settings_from_an_older_session_get_the_new_field():
    old = dataclasses.replace(DEFAULT)
    del old.__dict__["record_interval_minutes"]          # as unpickled from before the field existed
    holder = {"cfg": old}
    backfill(holder)
    assert old.record_interval_minutes == DEFAULT.record_interval_minutes
