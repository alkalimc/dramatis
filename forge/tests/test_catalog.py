import pytest

from sermo_forge.catalog import Entry, catalog
from sermo_forge.pack import extension_manifest


def test_catalog_lowers_to_pack_extension():
    entry = Entry("dock", "location", "Dock", {"floor": 1})
    locations = catalog(2, [entry], persons={"A": ["dock", "dock"]})
    result = extension_manifest({"map": locations}, {"A": None})["map"]
    assert result["version"] == 2
    assert result["persons"]["A"]["items"] == ["dock"]
    assert result["defaults"]["items"]["dock"]["fields"] == {"floor": 1}
    with pytest.raises(ValueError, match="unknown person"):
        extension_manifest({"map": locations}, {})
    with pytest.raises(ValueError, match="duplicate"):
        catalog(1, [entry, entry])
    with pytest.raises(ValueError, match="unknown catalog"):
        catalog(1, [entry], persons={"A": ["sea"]})
    with pytest.raises(ValueError, match="4096"):
        catalog(1, [Entry("large", "object", "x" * 4096)])
