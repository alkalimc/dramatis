-- World database, schema 11: the whole current layout, created in one go for a new save.
--
-- Everything that changes with play lives here; everything that changes with the corpus
-- lives in the .folio. This database may cite the corpus (person_id, Citation); the
-- corpus never cites this database.
--
-- The app opens only a save at exactly this schema. A save from an earlier release is
-- brought here by `sermo-migrate`, which keeps the steps that led to this layout; its
-- tests check that those steps and this file give the same tables. A change to the layout
-- edits this file, raises SCHEMA_VERSION in lib.rs and adds a step to the tool.
--
-- Conventions: STRICT tables; timestamps are INTEGER unix milliseconds; booleans are
-- INTEGER 0/1; enums are lowercase TEXT under a CHECK; JSON columns are TEXT under
-- json_valid. An actor is 'user', 'host' (the in-world assistant) or a person_id.
-- Foreign keys are enforced (the connection turns them on).

-- A relationship. a = 'user' or a person_id, b = a person_id. A person pair is stored
-- once, with a < b. The initial trust (user and person pairs differ) is written by
-- `world`, so there is no default here. Trust grows in fractions of a point while trust
-- is an integer: trust_exact accumulates the exact value and trust is its rounding.
CREATE TABLE bond (
    a           TEXT    NOT NULL,
    b           TEXT    NOT NULL,
    trust       INTEGER NOT NULL CHECK (trust BETWEEN 0 AND 200),
    mode        TEXT    NOT NULL DEFAULT 'frozen' CHECK (mode IN ('enabled', 'frozen', 'disabled')),
    last_seen   INTEGER,                -- latest message between the two; NULL = never
    trust_exact REAL    CHECK (trust_exact IS NULL OR trust_exact BETWEEN 0 AND 200),
    PRIMARY KEY (a, b),
    CHECK (a <> b AND a <> 'host'),
    CHECK (a = 'user' OR a < b),
    CHECK (b NOT IN ('user', 'host'))
) STRICT, WITHOUT ROWID;

-- A conversation. The user is implicitly in every channel; everyone else is listed in
-- channel_participant. log_segment is the segment currently appended to (NULL until the
-- first session opens).
--   read_up_to   the newest message id the user has seen here; NULL = none.
--   direct_with  whose direct channel this is (a person_id, or 'host' for the host's own);
--                a direct channel keeps that owner when a colleague is pulled in.
--   deleted_at   a deleted group keeps its row and participants, so memories scoped to it
--                stay visible to the people who were there; its messages go.
--   name         a title the user gave the channel (NULL: shown from its members).
--   avatar       file name of the user's picture for it, under the home's uploads
--                directory (NULL: composed from the members).
--   archived     kept out of the main list; a person's new message clears it.
CREATE TABLE channel (
    id          INTEGER PRIMARY KEY,
    kind        TEXT    NOT NULL CHECK (kind IN ('direct', 'group', 'favorites')),
    origin      TEXT    NOT NULL CHECK (origin IN ('user', 'system')),
    topic       TEXT,
    mode        TEXT    NOT NULL DEFAULT 'frozen' CHECK (mode IN ('enabled', 'frozen', 'disabled')),
    read_up_to  INTEGER,
    direct_with TEXT    CHECK (direct_with IS NULL OR direct_with <> 'user'),
    deleted_at  INTEGER,
    name        TEXT,
    avatar      TEXT,
    archived    INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    history_revision INTEGER NOT NULL DEFAULT 0,
    context_epoch INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE UNIQUE INDEX idx_channel_favorites ON channel(kind) WHERE kind = 'favorites';
CREATE UNIQUE INDEX idx_channel_direct_with ON channel(direct_with) WHERE direct_with IS NOT NULL;

-- Channel.participants. Membership is having been brought in; memory visibility for
-- audience = participants reads this table.
CREATE TABLE channel_participant (
    channel     INTEGER NOT NULL REFERENCES channel(id) ON DELETE CASCADE,
    participant TEXT    NOT NULL CHECK (participant <> 'user'),   -- person_id or 'host'
    PRIMARY KEY (channel, participant)
) STRICT, WITHOUT ROWID;
CREATE INDEX idx_channel_participant_participant ON channel_participant(participant);

-- What was said, as the user sees it.
CREATE TABLE message (
    id         INTEGER PRIMARY KEY,
    channel    INTEGER NOT NULL REFERENCES channel(id) ON DELETE CASCADE,
    author     TEXT    NOT NULL,                                  -- actor
    text       TEXT    NOT NULL,
    tool_calls TEXT    CHECK (tool_calls IS NULL OR json_valid(tool_calls)),
    attachment TEXT    CHECK (attachment IS NULL OR json_valid(attachment)),
    at         INTEGER NOT NULL,
    reply_to   INTEGER REFERENCES message(id) ON DELETE SET NULL,     -- the message this one answers
    context_hidden INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX idx_message_channel_at ON message(channel, at);
CREATE INDEX idx_message_author_at ON message(author, at);

-- An editor or a second client may change history while a session is live.
-- Only the revision travels with the file. Read receipts never change it.
CREATE TRIGGER history_insert AFTER INSERT ON message BEGIN
    UPDATE channel SET history_revision = history_revision + 1 WHERE id = NEW.channel;
END;
CREATE TRIGGER history_delete AFTER DELETE ON message BEGIN
    UPDATE channel SET history_revision = history_revision + 1 WHERE id = OLD.channel;
END;
CREATE TRIGGER history_edit AFTER UPDATE OF text, author, attachment, reply_to, at, channel ON message BEGIN
    UPDATE channel SET history_revision = history_revision + 1 WHERE id IN (OLD.channel, NEW.channel);
END;

-- Memory (L1, L2). audience is a hard filter applied when candidates are built:
--   world         audience_ref NULL
--   participants  audience_ref = channel id, in decimal
--   self          audience_ref = the person_id who may see it
-- kind is the class of memory:
--   fact   a lasting circumstance of the user
--   plan   an agreement with a due time; owner says who is to do it
--   event  a concrete thing that happened between the two; no due time, never a seed
--   hurt   cruelty aimed at a person; trust_delta is the trust change it applied
--          (negative, after clamping at 0), so retracting it gives back exactly that
-- subject is who the memory is about: 'user', 'person:<person_id>' or 'none'.
-- A plan ends as raised (brought up, still open), done, dropped or lapsed (its time passed
-- with nobody raising it); outcome is NULL while it has not been raised. delivered is 1
-- once a plan can no longer be raised (raised or ended). Retraction is a flag so a
-- deleted memory still deduplicates future writes and can be restored.
CREATE TABLE fact (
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
CREATE INDEX idx_fact_audience ON fact(audience_kind, audience_ref);
CREATE INDEX idx_fact_due ON fact(kind, delivered, due);

-- Summaries are model output. They survive closing the session cache.
CREATE TABLE channel_summary (
    channel INTEGER NOT NULL REFERENCES channel(id) ON DELETE CASCADE,
    at      INTEGER NOT NULL,
    text    TEXT    NOT NULL,
    usable  INTEGER NOT NULL DEFAULT 1,
    PRIMARY KEY (channel, at)
) STRICT, WITHOUT ROWID;

-- Mark the actual rows, since rewinding can cause SQLite to reuse message ids.
-- Scope the reset to channels whose speakers could have seen this memory.
CREATE VIEW fact_channels AS
SELECT f.id AS fact_id, c.id AS channel FROM fact f JOIN channel c
  ON f.audience_kind = 'world'
  OR (f.audience_kind = 'participants' AND c.id = CAST(f.audience_ref AS INTEGER))
  OR EXISTS (
      SELECT 1 FROM channel_participant cp WHERE cp.channel = c.id AND (
          (f.audience_kind = 'self' AND cp.participant = f.audience_ref)
          OR (f.audience_kind = 'participants' AND cp.participant IN (
              SELECT participant FROM channel_participant
              WHERE channel = CAST(f.audience_ref AS INTEGER) AND participant <> 'host'
          ))
      )
  );

CREATE TRIGGER memory_withdrawn AFTER UPDATE OF retracted, outcome ON fact
WHEN (NEW.retracted = 1 AND OLD.retracted = 0)
  OR (NEW.outcome IN ('dropped','lapsed') AND OLD.outcome IS NOT NEW.outcome)
BEGIN
    UPDATE channel SET context_epoch = context_epoch + 1, history_revision = history_revision + 1
    WHERE id IN (SELECT channel FROM fact_channels WHERE fact_id = NEW.id);
END;
CREATE TRIGGER retire_context AFTER UPDATE OF context_epoch ON channel
WHEN NEW.context_epoch <> OLD.context_epoch
BEGIN
    UPDATE channel_summary SET usable = 0 WHERE channel = NEW.id AND usable = 1;
    UPDATE message SET context_hidden = 1 WHERE channel = NEW.id AND context_hidden = 0;
END;

-- One row per model call, from the endpoint's usage. Quota windows sum points over a
-- rolling range of at; points is fixed at record time with the prices then in force.
-- requests: 1 for a call recorded on a request-billed model (its points stay 0), else 0.
CREATE TABLE meter (
    id        INTEGER PRIMARY KEY,
    at        INTEGER NOT NULL,
    shape     TEXT    NOT NULL CHECK (shape IN (
                  'direct', 'group', 'interject', 'opening', 'host', 'wrapup')),
    channel   INTEGER REFERENCES channel(id) ON DELETE SET NULL,
    model     TEXT    NOT NULL,
    uncached  INTEGER NOT NULL CHECK (uncached >= 0),
    cached    INTEGER NOT NULL CHECK (cached >= 0),
    output    INTEGER NOT NULL CHECK (output >= 0),
    points    REAL    NOT NULL CHECK (points >= 0),
    requests  INTEGER NOT NULL DEFAULT 0 CHECK (requests IN (0, 1))
) STRICT;
CREATE INDEX idx_meter_at ON meter(at);

-- User settings, key -> JSON value; the keys the app reads are listed in `settings.rs`.
-- A missing key means the default.
CREATE TABLE settings (
    key   TEXT NOT NULL PRIMARY KEY,
    value TEXT NOT NULL CHECK (json_valid(value))
) STRICT, WITHOUT ROWID;

-- One reason for one person to speak unprompted. Every delivered opening is recorded,
-- which is what the daily limits count and what "came by" lists. material is what the
-- opening's attachment carries (a JSON array of the chunk ids that matched), opaque here.
--   kind        ref
--   plan        fact id      birthday    local year
--   memory      fact id      words       message id
--   visit       (see presence.rs)
CREATE TABLE seed (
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
CREATE INDEX idx_seed_delivered ON seed(delivered_at);

-- A triggered session: one person's stretch of conversation in one channel. Opened when
-- he is triggered, closed on idle, on close or when its budget runs out. A frozen person
-- with an open session is thawed; closing refreezes him. Budget: replies_left = replies he
-- may still give (a colleague pulled into an ordinary conversation answers once); NULL =
-- each reply is paid for by the user's own turn.
CREATE TABLE session (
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
CREATE INDEX idx_session_open ON session(closed_at, channel);

-- The user's own picture, kept in the save so it travels with it and is encrypted with it.
-- One row at most.
CREATE TABLE user_avatar (
    id   INTEGER PRIMARY KEY CHECK (id = 1),
    mime TEXT NOT NULL,
    data BLOB NOT NULL
) STRICT;

-- Pictures the user attached to messages, kept in the save so they travel with it and are
-- encrypted with it. Keyed by content hash: the same picture sent twice is stored once.
-- A message names its picture in `message.attachment` (`picture`).
CREATE TABLE picture (
    hash TEXT PRIMARY KEY,
    mime TEXT NOT NULL,
    data BLOB NOT NULL
) STRICT;

-- Which versions last opened this save: app_version, pack (the corpus pack's name),
-- pack_version. Written by the app after a successful open.
CREATE TABLE save_meta (
    key   TEXT NOT NULL PRIMARY KEY,
    value TEXT NOT NULL
) STRICT, WITHOUT ROWID;
