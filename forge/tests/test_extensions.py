"""Refresh static pack metadata without rebuilding personas or losing an index."""

from dataclasses import replace

from typer.testing import CliRunner

from sermo_forge import cli, corpus
from sermo_forge.folio import Folio
from sermo_forge.pack import Extension


def test_refresh_extensions(built, pack, monkeypatch):
    with Folio(built.folio) as f:
        original = f.get_meta("build_fingerprint")
        f.db.execute("INSERT INTO prompts(subject, slot, body) VALUES ('p','system','keep')")
        f.db.execute("CREATE TABLE lexical_meta(fingerprint TEXT)")
        f.db.execute("INSERT INTO lexical_meta VALUES (?)", (original,))

    def run(pk, success):
        monkeypatch.setattr(cli, "_resolve", lambda *_: (pk, built))
        out = CliRunner().invoke(cli.app, ["extensions"])
        assert (out.exit_code == 0) == success, (out.output, out.exception)

    updated = replace(pack, extensions={"voice": Extension(1, persons={"Alice": {"id": "a"}})})
    run(updated, True)
    run(replace(pack, version="wrong"), False)
    run(replace(pack, extensions={"voice": Extension(1, persons={"wrong": {}})}), False)
    run(replace(pack, extensions={"voice": Extension(1, persons=lambda p: {})}), False)
    with Folio(built.folio, readonly=True) as f:
        assert f.get_meta("extensions")["voice"]["persons"] == {"Alice": {"id": "a"}}
        assert f.get_meta("build_fingerprint") == corpus._fingerprint(f) != original
        assert f.db.execute("SELECT fingerprint FROM lexical_meta").fetchone()[0] == corpus._fingerprint(f)
        assert f.db.execute("SELECT body FROM prompts WHERE subject='p'").fetchone()[0] == "keep"

    with monkeypatch.context() as m:
        def fail(_):
            raise ValueError("interrupted")
        m.setattr(corpus, "_fingerprint", fail)
        run(pack, False)
    with Folio(built.folio, readonly=True) as f:
        assert "voice" in f.get_meta("extensions")
    run(pack, True)
    with Folio(built.folio, readonly=True) as f:
        assert "extensions" not in f.manifest()
        assert f.get_meta("build_fingerprint") == original


def test_extensions_without_roster(built, pack, monkeypatch):
    with Folio(built.folio) as f:
        f.db.execute("DROP TABLE persons")

    def run(extensions):
        pk = replace(pack, extensions=extensions)
        monkeypatch.setattr(cli, "_resolve", lambda *_: (pk, built))
        return CliRunner().invoke(cli.app, ["extensions"]).exit_code

    assert run({"voice": Extension(1, defaults={"locale": "en"})}) == 0
    assert run({"voice": Extension(1, persons={"unknown": {}})}) != 0
    with Folio(built.folio, readonly=True) as f:
        assert f.get_meta("extensions")["voice"]["defaults"] == {"locale": "en"}
    assert run({}) == 0
    with Folio(built.folio, readonly=True) as f:
        assert "extensions" not in f.manifest()
