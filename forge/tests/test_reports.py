"""Product commands for refreshing metadata on a corpus with personas."""

from sermo_forge.folio import Folio


def test_wording_command_refreshes_the_folio_in_place(built, pack):
    from typer.testing import CliRunner

    from sermo_forge.cli import app

    with Folio(built.folio) as folio:
        folio.set_meta("wording", {"stale.key": "x"})
        before = folio.get_meta("build_fingerprint")
        folio.db.execute("INSERT INTO prompts(subject,slot,body,generator_version) VALUES('p','system','keep',1)")
    out = CliRunner().invoke(app, ["wording", "--pack", "toy", "--home", str(built.home)])
    assert out.exit_code == 0, out.output
    with Folio(built.folio, readonly=True) as folio:
        assert folio.get_meta("wording") == dict(pack.wording)
        assert folio.get_meta("build_fingerprint") == before
        assert folio.db.execute("SELECT body FROM prompts WHERE subject='p'").fetchone()[0] == "keep"


def test_the_host_picture_is_stamped_by_wording_and_stays_out_of_the_fingerprint(built, pack):
    from dataclasses import replace

    from typer.testing import CliRunner

    import sermo_forge.cli as cli

    changed = replace(pack, wiki=replace(pack.wiki, host_avatar_url="https://toy.invalid/file/other.png"))
    with Folio(built.folio) as folio:
        before = folio.get_meta("build_fingerprint")
    real = cli._resolve
    cli._resolve = lambda p, h: (changed, real(p, h)[1])
    try:
        out = CliRunner().invoke(cli.app, ["wording", "--pack", "toy", "--home", str(built.home)])
    finally:
        cli._resolve = real
    assert out.exit_code == 0, out.output
    with Folio(built.folio, readonly=True) as folio:
        assert folio.get_meta("host_avatar_url") == "https://toy.invalid/file/other.png"
        assert folio.get_meta("build_fingerprint") == before


def test_credits_go_into_the_folio_without_moving_the_fingerprint(built, pack):
    from dataclasses import replace

    from typer.testing import CliRunner

    import sermo_forge.cli as cli
    from sermo_forge.pack import Publication

    credited = replace(pack, publication=Publication(credit_by="someone", credit_url="https://example.org/someone",
                                                     project_url="https://example.org/tool", licence="CC BY-SA 4.0"))
    expected = {"by": "someone", "url": "https://example.org/someone", "project": "https://example.org/tool",
                "licence": "CC BY-SA 4.0"}
    assert credited.publication.credits() == expected
    assert Publication(credit_by="a").credits() == {"by": "a"}
    with Folio(built.folio) as folio:
        before = folio.get_meta("build_fingerprint")
    real = cli._resolve
    cli._resolve = lambda p, h: (credited, real(p, h)[1])
    try:
        out = CliRunner().invoke(cli.app, ["wording", "--pack", "toy", "--home", str(built.home)])
    finally:
        cli._resolve = real
    assert out.exit_code == 0, out.output
    with Folio(built.folio, readonly=True) as folio:
        assert folio.get_meta("credits") == expected
        # Who is credited is not part of what the corpus is.
        assert folio.get_meta("build_fingerprint") == before
