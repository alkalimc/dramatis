-- World database, schema 10: memory classes, plans that get finished, no daily events.
--
-- What the step does to a player's data:
--   fact      rebuilt (a CHECK cannot be altered). kind commitment becomes plan (owner both,
--             outcome kept -> raised); a commitment with no due time can never be raised, so it
--             becomes an event. kind fact stays a fact when it is about the user (or has no
--             subject and was written by the user or the host) and becomes an event otherwise.
--             about -> subject: user stays, person -> 'person:<id>', anything else -> none.
--             hurt stays. The world facts that told of a daily event go.
--   daily_event  dropped, with the seeds of kind event.
--   seed, session  rebuilt with the kind / cause plan in place of commitment.

-- The facts that told everyone about a daily event until its day ended (they carry an end),
-- and the ones the event table still points at.
DELETE FROM fact
 WHERE audience_kind = 'world'
   AND (expires IS NOT NULL OR id IN (SELECT fact FROM daily_event WHERE fact IS NOT NULL));

DROP INDEX idx_daily_event_day;
DROP TABLE daily_event;

CREATE TABLE seed_new (
    id           INTEGER PRIMARY KEY,
    person       TEXT    NOT NULL CHECK (person NOT IN ('user', 'host')),
    kind         TEXT    NOT NULL CHECK (kind IN (
                     'plan', 'birthday', 'memory', 'words', 'visit')),
    ref          TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    delivered_at INTEGER,
    channel      INTEGER REFERENCES channel(id) ON DELETE SET NULL,
    message      INTEGER REFERENCES message(id) ON DELETE SET NULL,
    material     TEXT    NOT NULL DEFAULT '[]' CHECK (json_valid(material) AND json_type(material) = 'array'),
    UNIQUE (person, kind, ref)
) STRICT;
INSERT INTO seed_new
    SELECT id, person, CASE kind WHEN 'commitment' THEN 'plan' ELSE kind END, ref, created_at,
           delivered_at, channel, message, material
      FROM seed WHERE kind <> 'event';
DROP TABLE seed;
ALTER TABLE seed_new RENAME TO seed;
CREATE INDEX idx_seed_delivered ON seed(delivered_at);

CREATE TABLE session_new (
    id           INTEGER PRIMARY KEY,
    channel      INTEGER NOT NULL REFERENCES channel(id) ON DELETE CASCADE,
    person       TEXT    NOT NULL CHECK (person NOT IN ('user', 'host')),
    cause        TEXT    NOT NULL CHECK (cause IN (
                     'addressed', 'join', 'plan', 'opening')),
    replies_left INTEGER CHECK (replies_left IS NULL OR replies_left >= 0),
    opened_at    INTEGER NOT NULL,
    last_at      INTEGER NOT NULL,
    closed_at    INTEGER
) STRICT;
INSERT INTO session_new
    SELECT id, channel, person, CASE cause WHEN 'commitment' THEN 'plan' ELSE cause END,
           replies_left, opened_at, last_at, closed_at
      FROM session;
DROP TABLE session;
ALTER TABLE session_new RENAME TO session;
CREATE INDEX idx_session_open ON session(closed_at, channel);

CREATE TABLE fact_new (
    id            INTEGER PRIMARY KEY,
    author        TEXT    NOT NULL,                               -- actor
    audience_kind TEXT    NOT NULL CHECK (audience_kind IN ('world', 'participants', 'self')),
    audience_ref  TEXT,
    kind          TEXT    NOT NULL CHECK (kind IN ('fact', 'plan', 'event', 'hurt')),
    subject       TEXT    NOT NULL DEFAULT 'none'
                  CHECK (subject IN ('none', 'user') OR (subject LIKE 'person:_%')),
    owner         TEXT    CHECK (owner IN ('user', 'person', 'both')),
    due           INTEGER,
    delivered     INTEGER NOT NULL DEFAULT 0 CHECK (delivered IN (0, 1)),
    outcome       TEXT    CHECK (outcome IN ('raised', 'done', 'dropped', 'lapsed')),
    text          TEXT    NOT NULL,
    retracted     INTEGER NOT NULL DEFAULT 0 CHECK (retracted IN (0, 1)),
    created_at    INTEGER NOT NULL,
    trust_delta   REAL,
    CHECK ((audience_kind = 'world') = (audience_ref IS NULL)),
    CHECK ((kind = 'plan') = (owner IS NOT NULL)),
    CHECK (kind = 'plan' OR (due IS NULL AND outcome IS NULL))
) STRICT;
INSERT INTO fact_new(id, author, audience_kind, audience_ref, kind, subject, owner, due,
                     delivered, outcome, text, retracted, created_at, trust_delta)
    SELECT id, author, audience_kind, audience_ref,
           CASE
               WHEN kind = 'commitment' AND due IS NOT NULL THEN 'plan'
               WHEN kind = 'commitment' THEN 'event'
               WHEN kind = 'fact' AND (about_kind = 'user'
                    OR (about_kind IS NULL AND author IN ('user', 'host'))) THEN 'fact'
               WHEN kind = 'fact' THEN 'event'
               ELSE kind
           END,
           CASE
               WHEN about_kind = 'user' THEN 'user'
               WHEN about_kind IS NULL AND kind = 'fact' AND author IN ('user', 'host') THEN 'user'
               WHEN about_kind = 'person' AND about_ref <> '' THEN 'person:' || about_ref
               ELSE 'none'
           END,
           CASE WHEN kind = 'commitment' AND due IS NOT NULL THEN 'both' END,
           CASE WHEN kind = 'commitment' AND due IS NOT NULL THEN due END,
           delivered,
           CASE
               WHEN kind <> 'commitment' OR due IS NULL THEN NULL
               WHEN outcome = 'kept' OR (outcome IS NULL AND delivered = 1) THEN 'raised'
               WHEN outcome = 'lapsed' THEN 'lapsed'
           END,
           text, retracted, created_at, trust_delta
      FROM fact;
DROP TABLE fact;
ALTER TABLE fact_new RENAME TO fact;
CREATE INDEX idx_fact_audience ON fact(audience_kind, audience_ref);
CREATE INDEX idx_fact_due ON fact(kind, delivered, due);
