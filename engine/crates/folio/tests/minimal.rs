//! A corpus with only the required parts opens and reads; one missing a required part is
//! refused with a message naming it.

use folio::fixture::{Builder, UnitSpec};
use folio::{Error, Folio};

fn minimal() -> folio::fixture::TempFolio {
    let mut b = Builder::minimal();
    for (id, text) in [("a1", "alpha speaks first"), ("a2", "then beta answers")] {
        b.unit(UnitSpec {
            id,
            template: "note",
            page: "Page",
            text,
            ..Default::default()
        });
    }
    b.finish()
}

#[test]
fn a_corpus_of_only_the_required_parts_opens_and_every_optional_read_is_empty() -> anyhow::Result<()>
{
    let file = minimal();
    let folio = Folio::open(file.path())?;
    let m = folio.manifest();
    assert_eq!(
        (
            m.pack.as_str(),
            m.pack_version.as_str(),
            m.segmenter.as_str()
        ),
        ("", "", "")
    );
    assert_eq!((m.year_offset, m.unit_count), (0, 2));
    assert!(m.wording.is_empty() && m.credits == Default::default());
    assert_eq!(folio.unit_count()?, 2);

    let unit = folio.unit_by_id("a1")?.unwrap();
    assert_eq!(unit.chars, "alpha speaks first".chars().count() as i64);
    assert!(unit.title.is_empty() && unit.header.is_empty() && unit.persons.is_empty());
    assert_eq!(unit.revid, None);
    assert!(folio.neighbours(&unit, 1, 1)?.is_empty());
    assert_eq!(folio.units_by_ord(&[1, 0])?.len(), 2);

    assert!(folio.persons()?.is_empty() && folio.person("x")?.is_none());
    assert_eq!(folio.person_count()?, 0);
    assert!(folio.facets("x")?.is_empty() && folio.cooccur("x")?.is_empty());
    assert!(folio.resolve_alias("x")?.is_empty() && folio.exact_aliases()?.is_empty());
    assert!(folio.aliases_for_persons()?.is_empty() && folio.persons_for_alias("x")?.is_empty());
    assert!(folio.topic_terms("x")?.is_empty() && folio.template_stats()?.is_empty());
    assert!(folio.knowledge_scope("x", &["a1".to_string()])?.is_empty());
    assert_eq!(folio.prompt("host", "in_world")?, None);
    assert_eq!(folio.wording("host.name"), None);
    Ok(())
}

#[test]
fn a_roster_may_be_only_ids_and_the_rest_reads_as_defaults() -> anyhow::Result<()> {
    let file = minimal();
    {
        let conn = rusqlite::Connection::open(file.path())?;
        conn.execute_batch(
            "CREATE TABLE persons (person_id TEXT PRIMARY KEY); INSERT INTO persons VALUES ('ann');",
        )?;
    }
    let folio = Folio::open(file.path())?;
    let ann = folio.person("ann")?.unwrap();
    assert_eq!(
        (ann.display.as_str(), ann.primary_page.as_str()),
        ("ann", "ann")
    );
    assert!(ann.forms.is_empty() && ann.birthday.is_none());
    assert_eq!(ann.material, 0);
    assert!(folio.facets("ann")?.is_empty());
    assert_eq!(folio.person_count()?, 1);
    Ok(())
}

#[test]
fn a_corpus_without_a_required_part_is_refused_by_name() {
    let refused = |sql: &str| {
        let file = minimal();
        rusqlite::Connection::open(file.path())
            .unwrap()
            .execute_batch(sql)
            .unwrap();
        Folio::open(file.path()).err().map(|e| e.to_string())
    };
    let msg = refused("DROP TABLE chunks_fts").unwrap();
    assert!(msg.contains("chunks_fts"), "{msg}");
    let msg = refused("ALTER TABLE chunks DROP COLUMN page").unwrap();
    assert!(msg.contains("chunks") && msg.contains("page"), "{msg}");
    let msg = refused("DELETE FROM manifest").unwrap();
    assert!(msg.contains("format_version"), "{msg}");
    let msg = refused("DROP TABLE manifest").unwrap();
    assert!(msg.contains("manifest"), "{msg}");
    let msg = refused("CREATE TABLE persons (display TEXT)").unwrap();
    assert!(
        msg.contains("persons") && msg.contains("person_id"),
        "{msg}"
    );
}

#[test]
fn a_malformed_optional_manifest_key_reads_as_absent_but_the_format_stays_strict() {
    let file = minimal();
    rusqlite::Connection::open(file.path())
        .unwrap()
        .execute_batch(
            "INSERT INTO manifest VALUES ('wording', '[1]'), ('stopwords', '\"x\"'),
                ('clock.year_offset', '\"soon\"'), ('credits', '7');",
        )
        .unwrap();
    let folio = Folio::open(file.path()).unwrap();
    assert!(folio.manifest().wording.is_empty() && folio.manifest().stopwords.is_empty());
    assert_eq!(folio.manifest().year_offset, 0);

    rusqlite::Connection::open(file.path())
        .unwrap()
        .execute_batch("UPDATE manifest SET value = '\"2\"' WHERE key = 'format_version'")
        .unwrap();
    assert!(matches!(
        Folio::open(file.path()),
        Err(Error::Manifest { .. })
    ));
}
