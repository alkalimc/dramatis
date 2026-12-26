# Corpus pack developer guide

[Client setup](../README.md) · [Development](development.md) · [Plugins](plugins.md)

A **corpus pack** teaches `sermo` how to turn a MediaWiki site into a `.folio` database for the desktop and terminal clients. Start with the [source checkout](../README.md#source-checkout) and the [toy pack](../forge/tests/toypack/packs/toy/__init__.py).

| Layer | Responsibility |
| --- | --- |
| `forge/compiler/origo_compiler/` | MediaWiki harvesting, sync watermarks, record storage, build guards, indexing, `.folio` generation, benchmarks and reports |
| `forge/src/sermo_forge/` | Product configuration, CLI extensions, wording keys, model clients and persona synthesis |
| Your pack | Page selection and parsing, character identities, chunk headers, wording and optional persona prompts |
| `engine/core/folio` and `engine/core/index` | Read and search the compiled corpus. Neither client executes the Python pack. |

Always import `sermo_forge` in a product pack. The [Forge build](development.md#forge-and-ui) exposes the same namespace in an editable checkout and an installed wheel. The host takes its compiler from the pinned source tree.

## 1. Pack layout and discovery

A pack is a Python package at `packs/<name>/` exporting `PACK = Pack(...)` (`forge/compiler/origo_compiler/pack.py`):

```text
my-packs/
  packs/
    mywiki/
      __init__.py       # required: PACK = Pack(...)
      persona.py        # optional: GENERATOR = Generator(...)
      templates/*.md    # optional: NOTICE.md / ATTRIBUTION.md templates
```

From the product root, point `SERMO_PACKS` at the parent directory containing `packs/`. Run subsequent `./forge` examples from `forge/`.

```sh
cd forge
make install                              # Python 3.15 venv + editable install
export SERMO_PACKS=/path/to/my-packs
export SERMO_PACK=mywiki               # or pass --pack mywiki per command
./forge --help
```

The wrapper adds the pack parent to the Python path. Forge looks for `packs.<name>`, `sermo_packs.<name>` and `<name>` in that order. It reuses an existing `sermo-artifacts` directory in the workspace or creates one beside the product checkout. Use `--home` or `SERMO_FORGE_HOME` to select a different output root.

For an offline smoke test, run `make -C forge contract` from the product root. This builds the toy corpus and exercises both Rust readers. It requires `engine/core` in addition to the compiler checkout.

## 2. Minimal starter pack & workflow

Save this starter in `packs/mywiki/__init__.py`. Replace the example site, contact and category before syncing. The parser explicitly keeps short sections for the [offline test](#testing-parsers-offline).

```python
from collections.abc import Iterator
from sermo_forge.pack import (
    ChunkPolicy, ChunkTemplate, IdentityRules, InlineRules,
    Pack, PageContext, Route, SeedSet, WikiConfig,
)
from sermo_forge.records import Lore, Record


def parse_article(ctx: PageContext) -> Iterator[Record]:
    warnings: list[str] = []
    sections = ctx.clean.split_sections(ctx.wikitext, warnings, min_chars=1)
    if not sections:
        ctx.empty("page has no prose sections")
    for sec in sections:
        yield Lore(page=ctx.title, path=sec["path"], text=sec["text"], revid=ctx.revid)
    for w in warnings:
        ctx.warn(w)


PACK = Pack(
    name="mywiki",
    version="0.1.0",
    wiki=WikiConfig(
        api="https://wiki.example.org/api.php",
        contact="you@example.org",                  # sent in User-Agent; use a real contact
        source_url="https://wiki.example.org/wiki/{page}",
        revision_url="https://wiki.example.org/wiki/{page}?oldid={revid}",
    ),
    seeds=(
        SeedSet("articles", "Articles", "Category:Lore",
                enumerate=lambda wiki, _ctx: wiki.categorymembers("Category:Lore")),
    ),
    routes=(Route("articles", parse_article, label="lore", min_yield=0.4),),
    followups=(),
    inline=InlineRules(drop=frozenset({"navbox", "stub"})),
    identity=IdentityRules(resolve=lambda _pages, _roster: {}),
    chunking=ChunkPolicy(
        templates=(ChunkTemplate("lore", sources=("lore",), max_chars=900),),
        headers={"lore": "[lore] {page}{path}"},
    ),
)
```

### Standard development loop

```sh
./forge sync --dry-run                # 1. preview seed enumeration without fetching bodies
./forge sync                          # 2. fetch pages into .rawcache and run first build
./forge report inspect "Some Page"    # 3. inspect raw wikitext -> records -> units for one page
./forge build --no-samples            # 4. iterate quickly offline after editing parser rules
./forge build                         # 5. full offline build with samples/INDEX.md
./forge baseline accept               # 6. lock reviewed counts after reading samples/INDEX.md
./forge persona --probe               # 7. (if roster exists) generate & inspect 5 sample personas
./forge persona                       # 8. generate & gate all personas
```

Return to the product root in a separate shell and test the resulting `.folio` with the CLI.

```sh
export SERMO_FOLIO=/path/to/sermo-artifacts/mywiki/mywiki.folio
cargo run --locked --manifest-path engine/Cargo.toml --release -p sermo-cli -- inspect
cargo run --locked --manifest-path engine/Cargo.toml --release -p sermo-cli -- search "query terms" --top-k 6
cargo run --locked --manifest-path engine/Cargo.toml --release -p sermo-cli -- chat
```

## 3. `Pack` fields overview

| Field | Type | Purpose | Toy pack (`packs/toy`) |
| --- | --- | --- | --- |
| `name`, `version` | `str`, `str` | Pack identifier and `major.minor.patch` version (`pack_version` in manifest). Bump `version` on user-visible corpus changes. | `"toy"`, `"1.0.0"` |
| `wiki` | `WikiConfig` | MediaWiki API endpoint, `contact` for `User-Agent`, rate limit, and URL templates. | `https://toy.invalid/...` |
| `seeds` | `tuple[SeedSet, ...]` | Closed sets of page titles to enumerate or hand-list (`roster=True` marks character pages). | `story`, `people` |
| `routes` | `tuple[Route, ...]` | Dispatches pages (by `seed`, plus optional `title` / `title_prefix`) to parser callables. | `parse_story`, `parse_prose` |
| `followups` | `tuple[Followup, ...]` | Discovers transcluded subpages whose titles are only known after reading a parent page. | `()` |
| `inline` | `InlineRules` | Deterministic template/macro flattening rules; unknown templates raise Guard G2 warnings. | `drop`, `text_param`, `content`, `literal`, `macros` |
| `identity` | `IdentityRules` | Maps alternate-form pages to canonical characters using explicit site signals. | `{{AltForm\|Alice}}` |
| `chunking` | `ChunkPolicy` | Retrieval unit templates, character budgets, context headers, labels, and separators. | `lore`, `dialogue`, `profile` |
| `roster` | `RosterRules` | Derives `birthday`, `topic_terms`, `faction`, and `reason` from merged dossier records. | `born`, `home`, `role` |
| `extensions` | `Mapping[str, Extension]` | Optional, public metadata for [plugin consumers](plugins.md#context). | Empty by default |
| `wording` | `Mapping[str, str]` | Overrides UI, CLI, harness, and tool strings (`wording_keys.txt`). | `host.name`, `user.title` |
| `holidays` | `tuple[Holiday, ...]` | Real-calendar dates (`YYYY-MM-DD`) mentioned in the per-turn context line and chat footer. | `New Day`, `Mid Day` |
| `scene_marker`, `year_offset`, `user_placeholder`, `stopwords` | runtime settings | Action-line delimiters (default `("*","*")`), `local_year - year_offset`, user name token (default `"{user}"`), query-side BM25 stopwords. | `("*","*")`, `100`, `"{user}"`, `("the","a")` |
| `tables`, `alias_pages`, `coverage` | harvest & report | Cargo table specs (`table -> fields`), dictionary-only pages (`title -> alias_kind`), `COVERAGE.md` rows. | unset |
| `figures`, `finding_notes`, `audit`, `tokenizer` | quality gates | `FIGURES.md` specs/targets, reviewed G1–G5 low-severity explanations, `figures --check` settings, token-count tokenizer. | 13 figures, 1 note |
| `publication`, `text` | provenance & l10n | App `credits` and notice metadata (`Publication`), plus localized report headings (`forge/compiler/origo_compiler/text.py`). | 2 `text` keys |

## 4. Harvesting: `WikiConfig`, `SeedSet`, `Followup`, and `tables`

### URL placeholders (`WikiConfig`)

- `source_url`, `history_url`: `{page}` is replaced with the page title.
- `revision_url`: `{page}` and `{revid}` are replaced.
- `avatar_url`: `{page}` (spaces replaced by `_`), plus `{md5_1}` and `{md5_2}` for MediaWiki hashed upload directories (first 1 and 2 hex digits of the MD5 of the final filename segment, e.g. `https://media.example.org/{md5_1}/{md5_2}/Avatar_{page}.png`). `player_avatar_url` and `host_avatar_url` support `{md5_1}`/`{md5_2}` without `{page}`.
- For content-addressed uploads or rectangular portraits, set `extensions={"sermo-avatars": Extension(1, persons={"Alice": {"url": "https://media.example.org/card.png", "crop": [20, 20, 160]}})}`. Each roster ID may supply a direct HTTPS URL and an optional square crop in source pixels `[left, top, side]` (side 1–2048). The client caches the crop as a PNG for both chat and notifications. Omit `crop` to keep the original. People without a valid override and clients without this extension use `avatar_url`. Builds require only the metadata. First display needs access to the image host.

### Enumerating pages (`SeedSet` and `Wiki`)

A `SeedSet` either lists `fixed=("Page A", ...)` (evaluated offline) or provides `enumerate=lambda wiki, ctx: ...`. Built-in `Wiki` helpers handle batching, `continue` cursors, `maxlag`, retries, and rate limiting:

- `wiki.categorymembers("Category:...")` -> `Iterator[str]`
- `wiki.embeddedin("Template:...", ns=0)` -> `Iterator[str]` (fast lookup of pages transcluding a template)
- `wiki.allpages(ns=0, redirects="only" | "nonredirects" | None)` -> `Iterator[str]`
- `wiki.cargo(table, fields)` -> `list[dict]` (or declare `Pack.tables={"story": "_pageName=page,arc"}` once so `forge` populates `ctx.rows("story")` for both enumerators and parsers)
- `wiki.paged(**params)` / `wiki.get(**params)` for custom MediaWiki API queries.

Key `SeedSet` flags:

- `roster=True`: pages represent character entries passed to `IdentityRules`.
- `fetch=False, corpus=False, alias_kind="redirect"` (or `"disambig"`): resolves redirects or disambiguation links during `scope` into `Alias` records without fetching page bodies.
- `discovered=True`: populated dynamically during fetch by a `Followup(of_seed="parent", seed="subpages", discover=fn)` when parent pages transclude content from uncategorized subpages.

## 5. Parsing pages: `Record` vocabulary, `PageContext`, and `InlineRules`

Parsers are pure functions `Callable[[PageContext], Iterable[Record]]` — no network or database access — so editing a parser only requires an offline `forge build`.

### The 10 record kinds (`sermo_forge.records`)

Every wiki decomposes into these fixed dataclasses:

| Record (`KIND`) | Key fields | Consumed by |
| --- | --- | --- |
| `Scene` (`"scene"`) | `page`, `category=""`, `group=""`, `source_ref=""`, `revid=None`, `source_page=""`, `title=""` | Metadata header for `dialogue` units (`scene == page`) |
| `Line` (`"line"`) | `scene`, `seq`, `text`, `kind="speech"`, `speaker=None`, `portrait=None`, `branch=None`, `brk=False` | `dialogue` chunk builder |
| `Choice` (`"choice"`) | `scene`, `seq`, `options=()`, `values=()`, `branch=None` | `dialogue` chunk builder (player replies / branch markers) |
| `Dossier` (`"dossier"`) | `page`, `fields={}`, `sections=()`, `items={}`, `revid=None` | `profile` chunk builder + `RosterRules` (`sections` = `({"title": ..., "text": ...},)`) |
| `Voice` (`"voice"`) | `page`, `subject`, `idx`, `text`, `title=""`, `trigger=""`, `condition=""`, `variant=""` | `voice` chunk builder + persona synthesis |
| `Lore` (`"lore"`) | `page`, `path` (`tuple[str, ...]`), `text`, `revid=None` | `lore` chunk builder |
| `Letter` (`"letter"`) | `page`, `body`, `sender=""`, `date=""`, `title=""` | `letter` chunk builder |
| `CharRef` (`"char_ref"`) | `page`, `name`, `description`, `group=""`, `source=""` | Coverage & character reference archive |
| `Term` (`"term"`) | `page`, `term`, `translations={}`, `category=""` | Glossary archive & query normalization |
| `Alias` (`"alias"`) | `alias`, `target`, `kind` | Folio `aliases` table + structural eval suite |

### `PageContext` and `Cleaner` helpers

Inside `def parse_xyz(ctx: PageContext)`:

- **Page data**: `ctx.title`, `ctx.wikitext`, `ctx.revid`, `ctx.seed`.
- **Empty pages**: call `ctx.empty("reason")` when a page legitimately produces zero records (e.g. a hub or no-script stub). Yielding nothing *without* calling `ctx.empty(...)` triggers a Guard G3 failure. Also list pure alias/glossary pages in `Pack.alias_pages={"Glossary": "term"}` and set `Route(..., names=True)`.
- **Warnings & Cargo rows**: `ctx.warn(detail, high=False)` logs Guard G2 findings; `ctx.rows(table)` / `ctx.row(table)` reads structured Cargo rows captured for `ctx.title`.
- **Wikitext cleaning (`ctx.clean`)**:
  - `ctx.clean.text(raw, warnings, lists=True)` — strips comments, tables, `<gallery>`, `<ref>`, parser functions (`{{#if:...}}`), resolves links and `InlineRules` templates, and appends any unknown template names to `warnings`. Pass `lists=False` on script lines where leading `*`/`#`/`:`/`;` are literal punctuation.
  - `ctx.clean.split_sections(wikitext, warnings, min_chars=1)` — splits wikitext by headings into `[{"path": ("Heading", "Subheading"), "text": "...", "at": offset}, ...]`, skipping subtrees in `InlineRules.drop_sections`.
  - `ctx.clean.tabs(wikitext)` — extracts `<div id="TabName" class="...">` panes when `InlineRules.tab_class` is set.
  - `ctx.clean.heading(raw, warnings)` and `ctx.clean.headings_at(body, offset)`.

### `InlineRules`

`InlineRules` is a closed template table:

- `drop`: `frozenset` of lowercase template names removed completely (`cite`, `navbox`).
- `text_param`: `{lowercase_name: index}` keeping one positional parameter (`{"ruby": 0, "color": -1}`).
- `content`: `{ExactOrCaseName: ContentSpec(positional=(1,), named=("body",), prefix=(0,))}` for templates that carry body prose with an optional qualifier prefix.
- `literal`: `{lowercase_name: "replacement" | callable(named_params_dict)}` for fixed expansions.
- `macros`: `((compiled_regex, replacement), ...)` run after template expansion (e.g. turning `${player}` into `"{user}"`), paired with `macro_shape` regex to catch leftover unexpanded macros.
- `letters`: character-class regex (e.g. `r"[\u4e00-\u9fff]"` or `r"[A-Za-z]"`) so Guard G3's `min_yield` measures prose letters in the target language rather than markup or filenames.

## 6. Identity, roster, and chunking

### `IdentityRules` and `RosterRules`

- `IdentityRules.resolve(pages, roster_titles)` returns `{alt_page_title: (canonical_title, form_kind)}`. Use **only explicit site signals** (templates, infobox links), never fuzzy string similarity.
- Optional `IdentityRules` hooks: `form_order={"alt": 1}`, `display_facet` (dossier field holding display name), `excluded(pages, roster, evidence)` (removes non-character pages unless they speak lines), and `portrait_key` / `portrait_loose` (links script sprite IDs to roster pages).
- `RosterRules` derives per-person metadata from `PersonSource` (merged `Dossier` fields/sections across forms): `birthday` (`"MM-DD"` or `None`), `topic_terms`, `faction`, and `reason` (a one-line quote from their material).

### `ChunkPolicy` and `ChunkTemplate`

Each `ChunkTemplate(name, sources, max_chars=900, target=0, max_span=0, shape="")` invokes one of five built-in builders (`shape`, defaulting to `name`): `"lore"`, `"dialogue"`, `"profile"`, `"voice"`, or `"letter"`.

- **`headers`**: per-template context line prepended to every unit for BM25 indexing and citations (e.g. `"[scene] {group} · {scene}{speakers}"`, `"[lore] {page}{path}"`, `"[file] {person}{section}"`).
- **`labels` and `separators`**: localized words (`subtitle`, `options`, `reply`, `card`, `branch`, `merge`, ...) and punctuation (`label`, `list`, `mark`, `form`, `quote`), falling back to `LABELS` and `SEPARATORS` in `pack.py`.
- **`kinds` trap**: `ChunkPolicy.kinds` maps `"speech"`, `"subtitle"`, and `"memoir"` to the exact strings your parsers write into `Line.kind` / `Dossier.items`. If your parser writes `kind="caption"` instead of `"subtitle"`, set `kinds={"subtitle": "caption"}` or caption formatting will never trigger.

## 7. Wording, holidays, and credits

### `Pack.wording`

`Pack.wording` overrides UI, CLI, agent harness, and tool-schema text; missing keys fall back to neutral English. Start with the core in-world nouns:

- `host.name`, `org.name`, `person.noun`, `person.noun_plural`
- `user.title`, `user.you`, `pronoun.*`, `clock.in_world`

The [generated wording list](development.md#generated-contracts) lives in `forge/src/sermo_forge/wording_keys.txt`. Its test reads `frontend/ui/src/i18n/en.ts`, `engine/crates/prompt/src/text.rs`, `engine/bins/sermo-cli/src/chat/text.rs`, `engine/crates/api/src/tools.rs` and the tool schema snapshot. Use the source templates to check English defaults and placeholders.

- Every UI template automatically resolves `{host}`, `{org}`, `{person}`, and `{people}`.
- Every `harness.*` and `host.*` template resolves `{user}` and `{host}`.
- Keep `user_placeholder` (default `"{user}"`) unexpanded inside corpus text and personas; the engine substitutes the player's current name at assembly/render time.
- Write model-facing strings (`harness.*`, `tool.*`) as calm, positive descriptions of the situation — avoid numeric rules or negative imperatives ("do not", "never", "must").

### Fast wording refresh (`forge wording`)

Editing `wording`, `holidays`, `publication` (`credits`), or `wiki.host_avatar_url` does **not** require `forge build` (which clears personas). Stamp them into an existing `.folio` in place:

```sh
./forge wording
```

To preview pack wording in the browser, export it from `forge/` to the ignored UI file. Keep pack text out of commits.

```sh
./forge report wording ../frontend/ui/wording.local.json
(cd ../frontend/ui && pnpm install --frozen-lockfile && pnpm dev)
```

### Extension data

A pack can publish independent namespaces for consumers such as a voice selector, a captioner or a presentation controller. A namespace defines the meaning of its own data. Several plugins can read the same namespace. No plugin has to be installed to build, open or search the corpus.

For example, add the following after defining the toy `PACK`.

```python
from dataclasses import replace
from sermo_forge.pack import Extension

PACK = replace(PACK, extensions={
    "voice": Extension(
        version=1,
        defaults={"locale": "en"},
        persons={"Alice": {"profile": "keeper"}},
    ),
    "captions": Extension(
        version=1,
        defaults={"style": "plain"},
        persons={"Bob": {"label": "Harbour"}},
    ),
})
```

Use canonical roster IDs such as `Alice`. A display name or alternate page such as `Alice (Winter)` can change or refer to the same person. Forge rejects unknown IDs. For a large roster, `persons` also accepts a build-time function of [PersonSource](../forge/compiler/origo_compiler/pack.py). Return a small JSON object, or `None` to skip the person.

```python
def profile(person):
    if person.facets.get("home") == "North Cape":
        return {"profile": "coastal"}
    return None

voice = Extension(version=1, persons=profile)
```

- Names use `[a-z0-9][a-z0-9-]{0,31}`. Each namespace has a positive schema version (1 to 65535). Add optional fields compatibly. When their meaning changes, choose a new namespace version. The pack release and file format are independent.
- Each `defaults` object and each person object may occupy up to 4,096 bytes in the compiler's UTF-8 JSON encoding. The entire `extensions` entry is limited to 2 MiB. Use string keys, arrays, finite numbers, booleans, strings and null, with depth up to 12 below the object root. Encode integers outside the safe range ±(2^53 − 1) as strings.
- All records ship in the public artifact. Use logical IDs for locally installed resources. Exclude secrets, executable commands, media bytes and machine-specific paths. Treat values from downloaded corpora as untrusted data. The host never runs these values or adds them to model prompts or tool schemas automatically.
- A plugin requesting `extension = "voice"` receives `context.extension` with `namespace`, `version`, `defaults` and just the current person's `person` record. The two objects stay separate so the consumer defines fallback behavior. A missing person yields `person: null`. Missing or invalid data yields `extension: null`. See [context and usage examples](plugins.md#context).

A normal `./forge build` validates the data against the newly built roster. For static maps only, close clients using the file and run `./forge extensions` from `forge/` to replace the extension entry in an existing file of the same format, pack name and release. An empty mapping removes it. The update preserves personas and units, refreshes the build fingerprint and keeps a matching lexical cache usable. An error rolls back the change. A new fingerprint invalidates the derived model log cache on reopen. Stored messages and saves keep their format. `./forge wording` leaves extension data alone. Older files need no conversion.

### Replacing an open corpus

Publish a completed file by atomic replacement and reopen it in the app. Each open connection holds a read snapshot. Lazy readers check file identity, release and build fingerprint against the original selection and refuse a different build. Avoid editing an open SQLite file in place. A reader can hold a lock while it uses the old build.

### Chat and save compatibility

Pack identity, content release, chat client release and SQLite layout have separate meanings. Keep the pack name stable across releases. A pack may add either or both rules when its authors know the supported releases.

```python
from dataclasses import replace

PACK = replace(PACK, requires_app=">=1.2.0, <2.0.0", save_versions=">=1.0.0, <2.0.0")
```

Forge accepts up to 16 comma-separated comparisons using `=`, `>`, `>=`, `<` or `<=` and three unsigned decimal components. Each rule fits in 256 bytes. All comparisons must hold. The pack's own release must satisfy `save_versions`. Use `./forge build` to change these rules. A metadata refresh only replaces extension data.

The compiler writes the supplied rules as `chat_versions.app` and `chat_versions.saves` plus the `chat_versions` entry in the required capabilities list. Readers predating this capability refuse constrained packs. Unconstrained packs keep their existing format. Search has no chat session or save, so the shared reader checks the declaration and leaves client release matching to chat hosts.

| Check | Behavior |
| --- | --- |
| Client release outside `requires_app` | Refuse the pack in chat, including when the agent loads its own index. |
| Different save database schema | Require migration or a newer client. |
| Save bound to a different named pack | Reject the switch. Open the matching corpus or create a new save. |
| Pack release outside the saved range, or saved release outside the pack's range | Reject the switch. Both directions matter for downgrades. |
| Compatible release change or fingerprint change within a release | Offer a warning before loading. |
| Unbound save or missing historical fingerprint | Bind on successful use. A missing fingerprint alone causes no warning. |
| Optional plugin missing or incompatible | Continue without the plugin. See [plugin dependencies](plugins.md#release-dependencies). |

The version record in `save_meta` includes `app_version`, `pack`, `pack_version`, and optional `pack_range` and `pack_fingerprint`. The range is retained when opening with an allowed release lacking its own policy. A save stores no required plugin installation, executable path or secret. Names and fingerprints support compatibility decisions and cannot authenticate a publisher.

## 8. Guards, reports, and unit testing

Every `forge build` runs five automated guards; any **high-severity** finding or missed `FigureSpec.target` exits with status `1`:

| Guard | Catches |
| --- | --- |
| **G1** | Seed-set shrinkage against `BASELINES.json`, or stored vs produced record mismatches |
| **G2** | Unhandled templates, unexpanded macros, or parser `ctx.warn(...)` calls |
| **G3** | Silent zero-record pages (no `ctx.empty(...)`) or pages below `Route.min_yield` |
| **G4** | Identity resolution violations or roster shrinkage against `BASELINES.json` |
| **G5** | Unconsumed record kinds, empty/oversized chunks, or duplicate chunk spans |

Explain expected low-severity findings once with `FindingNote(guard, pattern, reason, page="")` so `guards.unattributed` stays at `0`.

### Testing parsers offline

Write fast `pytest` suites against representative wikitext snippets by constructing a `PageContext` directly (or seeding `FakeWiki` as in `forge/tests/conftest.py`):

```python
from sermo_forge.pack import PageContext
from sermo_forge.wikitext import Cleaner
from packs.mywiki import PACK, parse_article

def test_parse_article():
    ctx = PageContext(
        title="Harbour", wikitext="Lead text.\n== History ==\nFounded early.",
        revid=42, seed="articles", clean=Cleaner(PACK.inline), tables={},
    )
    records = list(parse_article(ctx))
    assert [r.text for r in records] == ["Lead text.", "Founded early."]
    assert records[1].path == ("History",)
    assert ctx.drain_warnings() == []
```

## 9. Personas (`persona.py`)

A roster character becomes interactive once the `.folio` `prompts` table holds a `system` slot for them (plus optional `tone`, `capability`, and picked `lines` slots). Characters with fewer than `persona.min_own_units` (default `1`) voice/dialogue units are skipped so the generator never invents a voice from third-person prose alone.

`./forge persona` calls the `persona` role in `$SERMO_HOME/endpoints.toml` (never falling back to `chat`), checks each reply against three gates (**meta leak**, **schema/token budget & user placeholder**, and **prescriptive capability/ignorance claims**), and caches raw replies in `<home>/<pack>/persona/raw/`. A full `forge build` recreates the prompt table. A subsequent `./forge persona` can restore matching cached entries and may make paid calls for missing or changed entries. Use `./forge persona --stale` to review changes offline.

To customize prompts, section labels, gate lexicons (`meta_terms`, `meta_patterns`, `prescriptive_patterns`, `user_name_patterns`), unit filters (`title_kinds`, `line_drops`), or per-character `Correction` overrides, define `GENERATOR = Generator(...)` in `packs/<name>/persona.py` (`sermo_forge.persona.Generator`; prompt placeholders: `{name}`, `{forms}`, `{material}`, `{prompt_tokens}`, `{prompt_chars}`, `{capability_chars}`, `{tone_min}`, `{tone_max}`, `{user_rule}`, `{user_placeholder}`).

For quick local experiments without rebuilding a `.folio`, the runtime also loads `$SERMO_HOME/prompts/<subject>.yaml` (`system`, `tone`, `capability`), overriding the `.folio` slots locally.

## 10. Reference: `.folio` format & optionality

The writer in `forge/compiler/origo_compiler/folio.py` creates a SQLite `.folio` with `format_version = 2`. `Folio::open` in `engine/core/folio` opens the file read-only. `engine/core/index` uses FTS5 BM25 over pre-segmented text and chooses the tokenizer named in `manifest.segmenter`. For a minimal corpus, implement the required row below and add optional data as needed.

| Requirement | Tables / keys | Without optional parts |
| --- | --- | --- |
| **Required** | `manifest` (`format_version = 2`), any listed `requires` (`neighbor_expand`), `chunks` (`id`, `ord`, `template`, `page`, `text`), `chunks_fts` (rowid = `ord`) | File is refused with an explicit error naming the missing part. |
| **Roster & personas** | `persons`, `unit_persons`, `prompts` (`system`, `tone`, `capability`, `lines`, host `in_world`/`meta`/`coldstart`) | Empty roster or read-only library entries; search and neutral host still work. |
| **Retrieval enrichment** | `aliases`, `cooccur`, `knowledge_scope`, `topic_terms`, `template_stats`, `chunks.span_*` | Plain global BM25 without alias expansion, first-hand boosts, or neighbor widening. |
| **Plugin data** | `extensions` | Plugins use their local defaults. |
| **Presentation** | `wording`, `holidays`, `credits`, `*_url_pattern`, `scene_marker`, `user_placeholder`, `clock.year_offset` | Neutral English defaults, initials instead of avatars, citations without links. |

## 11. Licence and distribution

- **Framework vs corpus**: `sermo` is Apache-2.0, which covers code only. Compiled `.folio` files inherit the copyright and licence obligations of their source material.
- **When in doubt, ship rules only**: if a source's text may not be redistributed, publish your Python pack (`packs/<name>/`) without `.folio`, `.archive`, or `.rawcache` so users run `forge sync` themselves. Never distribute `*.rawcache`.
- **Attribution and credits** come from your pack. Supply `packs/<name>/templates/{ATTRIBUTION,NOTICE}.md` and run `./forge report attribution`. Check `forge/compiler/origo_compiler/report/attribution.py` for placeholders such as `{SITE}`, `{PAGE_ROWS}` and `{BUILD_FINGERPRINT}`. Populate `Pack.publication` (`credit_by`, `credit_url`, `project_url`, `licence`) to display corpus credits on the app's About screen.

## Public catalogues

Use stable IDs for actions, locations, events, guest descriptions or outfits. The optional helper emits an ordinary `Extension`, so an existing folio and reader need no schema conversion.

```python
from sermo_forge.catalog import Entry, catalog

locations = catalog(1, [
    Entry("dock", "location", "North landing", {"floor": 1}),
], persons={"Alice": ["dock"]})
# Include {"locations": locations} in Pack.extensions.
```

The helper validates tokens, duplicates, references and the normal record size limits. The build checks person IDs against the shipped roster. `defaults.items` maps stable IDs to `{kind,name,fields}` and `persons[id].items` lists associated IDs. The catalogue is small public metadata. Keep executable content, asset files, user preferences and secrets out. Use a new extension version for incompatible field meanings. Plugins may require an exact schema set and request one approved [catalogue lookup](plugin-exchanges.md#events-and-scoped-queries).
