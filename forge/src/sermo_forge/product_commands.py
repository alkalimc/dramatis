"""Desktop-only metadata and persona commands."""
import json
import sqlite3
from pathlib import Path
from typing import Annotated

import typer

from .corpus import refresh_metadata
from .persona import cli as persona_cli


def register_commands(cli):
    PackOpt, HomeOpt = cli.PackOpt, cli.HomeOpt

    def refresh(section: str, pack: str, home: Path | None) -> None:
        pk, paths = cli.resolve(pack, home)
        cli.need(paths.folio, "folio")
        try:
            refresh_metadata(paths.folio, pk, section)
        except (ValueError, sqlite3.Error) as exc:
            cli.die(str(exc), "run forge build")
        count = len(pk.wording) if section == "wording" else len(pk.extensions)
        label = "wording keys" if section == "wording" else "extensions"
        cli.console.print(f"[green]{paths.folio}[/green]  {count} {label}")

    @cli.app.command()
    def wording(pack: PackOpt = "", home: HomeOpt = None) -> None:
        """Refresh wording, credits, holidays and the host picture on a matching folio."""
        refresh("wording", pack, home)

    @cli.app.command()
    def extensions(pack: PackOpt = "", home: HomeOpt = None) -> None:
        """Replace static extension data on a matching folio, keeping its personas."""
        refresh("extensions", pack, home)

    @cli.report_app.command("wording")
    def report_wording(
        out: Annotated[Path, typer.Argument(help="JSON file to write.")],
        pack: PackOpt = "",
        home: HomeOpt = None,
    ) -> None:
        """Export the pack's wording as JSON, for the UI's browser preview (dev only)."""
        pk, _ = cli.resolve(pack, home)
        out.write_text(json.dumps(dict(pk.wording), ensure_ascii=False, indent=1, sort_keys=True)
                       + "\n", encoding="utf-8")
        cli.console.print(f"[green]{out}[/green]  {len(pk.wording)} keys")


    persona_cli.register(cli.app, resolve=cli.resolve, die=cli.die, console=cli.console)
