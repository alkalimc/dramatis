"""Existing corpora are edited only after checking their release and format."""
from dataclasses import replace

import pytest
from typer.testing import CliRunner

from persona_support import ENDPOINTS
from sermo_forge import cli, corpus
from sermo_forge.folio import Folio
from sermo_forge.pack import Publication
from sermo_forge.persona import command


@pytest.mark.parametrize("key,value", [
    ("format_version", 89), ("pack", "other"), ("pack_version", "9.9.9"),
])
def test_mismatch_blocks_updates_and_network(built, pack, monkeypatch, key, value):
    with Folio(built.folio) as f:
        f.set_meta(key, value)
    monkeypatch.setattr(cli, "_resolve", lambda *_: (pack, built))
    before = built.folio.read_bytes()
    for action in ["wording", "extensions"]:
        res = CliRunner().invoke(cli.app, [action])
        assert res.exit_code == 1 and "mismatch" in res.output
    endpoint = built.home / "endpoints.toml"
    endpoint.write_text(ENDPOINTS.format(wire="responses"), encoding="utf-8")
    with pytest.raises(command.UsageError, match="mismatch"):
        command.execute(pack, built, endpoints_path=endpoint,
                        lookup=lambda *_: pytest.fail("unexpected key lookup"))
    assert built.folio.read_bytes() == before


@pytest.mark.parametrize("stale", [True, False])
def test_wording_is_atomic_and_only_reuses_matching_postings(built, pack, monkeypatch, stale):
    with Folio(built.folio) as f:
        f.set_meta("credits", {"by": "old"})
        f.set_meta("holidays", [{"date": "2001-01-01"}])
        old = corpus._fingerprint(f)
        f.set_meta("build_fingerprint", old)
        f.db.execute("CREATE TABLE lexical_meta(fingerprint TEXT)")
        f.db.execute("INSERT INTO lexical_meta VALUES (?)", ("stale" if stale else old,))
        f.db.execute("INSERT INTO prompts(subject, slot, body) VALUES ('p','system','keep')")
    updated = replace(pack, wording={"host.name": "new"}, holidays=(),
                      publication=Publication(project_url="", licence=""))
    monkeypatch.setattr(cli, "_resolve", lambda *_: (updated, built))

    def fail(_):
        raise ValueError("interrupted")

    with monkeypatch.context() as m:
        m.setattr(corpus, "_fingerprint", fail)
        assert CliRunner().invoke(cli.app, ["wording"]).exit_code == 1
    with Folio(built.folio, readonly=True) as f:
        assert f.get_meta("credits") == {"by": "old"}
        assert f.get_meta("build_fingerprint") == corpus._fingerprint(f) == old
    assert CliRunner().invoke(cli.app, ["wording"]).exit_code == 0
    with Folio(built.folio, readonly=True) as f:
        assert f.get_meta("wording") == updated.wording
        assert not {"credits", "holidays"} & f.manifest().keys()
        current = corpus._fingerprint(f)
        assert f.get_meta("build_fingerprint") == current != old
        cached = f.db.execute("SELECT fingerprint FROM lexical_meta").fetchone()[0]
        assert cached == ("stale" if stale else current)
        assert f.db.execute("SELECT body FROM prompts WHERE subject='p'").fetchone()[0] == "keep"
