"""One source revision may contain several unrelated conversations."""

from dataclasses import replace

from conftest import build

from dramatis_forge import chunk
from dramatis_forge.archive import Archive
from dramatis_forge.folio import Folio
from dramatis_forge.pack import ChunkPolicy, ChunkTemplate
from dramatis_forge.records import Dossier, Letter, Line, Scene, Voice
from dramatis_forge.report import inspect, samples


def test_one_citation_many_independent_scenes(tmp_path, pack):
    with Archive(tmp_path / "story.archive") as a:
        a.put_page("Inbox", "text", 12, "now")
        for i, name in enumerate(("Lunch", "Travel")):
            scene = f"Inbox#{i}"
            a.insert_records([Scene(scene, title=name, source_page="Inbox", revid=12)])
            a.insert_records([Line(scene, 0, name, speaker="Ann")])
        units = list(chunk.build(a, pack, only="dialogue"))
        assert [c.span_of for c in units] == ["Inbox#0", "Inbox#1"]
        assert {(c.page, c.revid) for c in units} == {("Inbox", 12)}
        records = inspect.collect(a, "Inbox", pack)
        assert units[0].id != units[1].id
        assert [s["lines"][0]["text"] for s in records["scenes"]] == ["Lunch", "Travel"]
        assert samples._records_per_page(a)[0]["Inbox"] == 4
        view = inspect.render(pack, "Inbox", a.page("Inbox"), records)
        assert "Lunch" in view and "Travel" in view


def test_independent_letters_only_when_requested(tmp_path, pack):
    with Archive(tmp_path / "mail.archive") as a:
        a.put_page("Mail", "text", 19, "now")
        a.insert_records([Letter("Mail", "one", seq=0), Letter("Mail", "two", seq=1)])
        policy = replace(pack.chunking, templates=(ChunkTemplate("letter", ("letter",)),))
        for spans, expected in (((), ["Mail", "Mail"]), ((("^Mail$", 0),), ["Mail#0", "Mail#1"])):
            p = replace(pack, chunking=replace(policy, lore_spans=spans))
            assert [c.span_of for c in chunk.build(a, p)] == expected


def test_context_of_independent_voice_lines(tmp_path, pack):
    with Archive(tmp_path / "lines.archive") as a:
        a.put_page("Voices", "text", 20, "now")
        a.insert_records([Voice("Voices", "Ann", i, txt, seq=i) for i, txt in enumerate(("Hi", "Bye"))])
        a.insert_records([Voice("Voices", "Ann", 0, "Hello", variant="alt", seq=2)])
        policy = replace(pack.chunking, templates=(ChunkTemplate("voice", ("voice",)),),
                         headers={"voice": "{person}"})
        base = list(chunk.build(a, replace(pack, chunking=policy)))
        split = list(chunk.build(a, replace(pack, chunking=replace(policy, independent_voices=True))))
        assert base[0].span_of == base[1].span_of and len({u.span_of for u in split}) == 3
        assert [u.id for u in base] == [u.id for u in split]


def test_only_unique_references_and_declared_roster_subjects(built, pack):
    class Policy(ChunkPolicy):
        def reference_keys(self, unit):
            if unit.template == "lore":
                yield "Shared"
                if "youngest" in unit.text:
                    yield "Early-Life"
                    yield "early life"

        def lore_subjects(self, page, path, text):
            return ("Alice (Winter)", "Alice", "Bob", "Unknown")

    with Folio(built.folio, readonly=True) as f:
        assert "reference_keys" not in f.manifest()
        old = f.manifest()["build_fingerprint"]
    policy = Policy(**vars(pack.chunking))
    build(replace(pack, chunking=policy), built)
    with Folio(built.folio, readonly=True) as f:
        key, pos = f.db.execute("SELECT id,ord FROM chunks WHERE text LIKE '%youngest%'").fetchone()
        assert f.manifest()["reference_keys"]["terms"] == {"earlylife": pos}
        assert f.manifest()["build_fingerprint"] != old
        assert {r[0] for r in f.db.execute(
            "SELECT person_id FROM unit_persons WHERE chunk_id=?", (key,))} == {"Alice", "Bob"}


def test_complete_form_cards_quote_only_fields_present_on_that_page(tmp_path, pack):
    with Archive(tmp_path / "cards.archive") as a:
        a.write_identity({"Ann": [("Ann", "canonical", 0), ("Winter", "alt", 1)]})
        a.insert_records([Dossier("Ann", fields={"home": "Cape", "name": "Ann", "age": "29"}),
                          Dossier("Winter", fields={"home": "Cape", "name": "Winter"})])
        _, partial = chunk.build(a, pack, only="profile")
        assert "Cape" not in partial.text
        full = replace(pack, chunking=replace(pack.chunking, complete_form_cards=True))
        base, form = chunk.build(a, full, only="profile")
        assert "Cape" in form.text and "age" not in form.text
        assert form.page == "Winter" and form.span_of != base.span_of
