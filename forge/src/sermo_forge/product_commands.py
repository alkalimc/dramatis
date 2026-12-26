"""Desktop-only metadata and persona commands."""
import json
from pathlib import Path
from typing import Annotated

import typer

from . import corpus as corpus_mod
from .folio import Folio
from .persona import cli as persona_cli


def register_commands(cli):
    PackOpt, HomeOpt = cli.PackOpt, cli.HomeOpt

    @cli.app.command()
    def wording(pack: PackOpt = "", home: HomeOpt = None) -> None:
        """Stamp the pack's current wording (and its credits, holidays and host picture) into the existing folio, without a rebuild.

        A rebuild empties the persona table; wording is only text, so it can be refreshed in
        place. The fingerprint is recomputed because the manifest is part of what it covers.
        """
        pk, paths = cli._resolve(pack, home)
        cli._need(paths.folio, "folio")
        with Folio(paths.folio) as folio:
            folio.set_meta("wording", dict(pk.wording))
            if credits := pk.publication.credits():
                folio.set_meta("credits", credits)
            if pk.holidays:
                folio.set_meta("holidays", [h.as_json() for h in pk.holidays])
            folio.set_meta("host_avatar_url", pk.wiki.host_avatar_url)
            folio.set_meta("build_fingerprint", corpus_mod._fingerprint(folio))
        cli.console.print(f"[green]{paths.folio}[/green]  {len(pk.wording)} wording keys")


    @cli.report_app.command("wording")
    def report_wording(
        out: Annotated[Path, typer.Argument(help="JSON file to write.")],
        pack: PackOpt = "",
        home: HomeOpt = None,
    ) -> None:
        """Export the pack's wording as JSON, for the UI's browser preview (dev only)."""
        pk, _ = cli._resolve(pack, home)
        out.write_text(json.dumps(dict(pk.wording), ensure_ascii=False, indent=1, sort_keys=True)
                       + "\n", encoding="utf-8")
        cli.console.print(f"[green]{out}[/green]  {len(pk.wording)} keys")


    persona_cli.register(cli.app, resolve=cli._resolve, die=cli._die, console=cli.console)
