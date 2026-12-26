-- Created per connection after forcing temp_store=MEMORY. TEMP participates
-- in the same transactions as main, but never travels with a save.
-- SQLite foreign keys cannot cross schemas. open_segment checks the channel
-- in main under the write lock. Its latest remaining seq is the active one.
CREATE TEMP TABLE IF NOT EXISTS log_segment (
    id         INTEGER PRIMARY KEY,
    channel    INTEGER NOT NULL,
    revision   INTEGER NOT NULL,
    seq        INTEGER NOT NULL CHECK (seq >= 0),
    prefix_a   BLOB    NOT NULL,
    prefix_b   BLOB    NOT NULL,
    prefix_c   BLOB    NOT NULL,
    shape      TEXT    NOT NULL CHECK (json_valid(shape)),
    opened_at  INTEGER NOT NULL,
    UNIQUE (channel, seq)
) STRICT;

CREATE TEMP TABLE IF NOT EXISTS log_entry (
    segment INTEGER NOT NULL REFERENCES log_segment(id) ON DELETE CASCADE,
    seq     INTEGER NOT NULL CHECK (seq >= 0),
    role    TEXT    NOT NULL CHECK (role IN ('user', 'assistant', 'tool')),
    bytes   BLOB    NOT NULL,
    at      INTEGER NOT NULL,
    PRIMARY KEY (segment, seq)
) STRICT, WITHOUT ROWID;

-- Follow our own writes, including rollbacks. Other connections do not
-- run this trigger, so a missed edit leaves the old segment ineligible
-- even after we post another message locally.
CREATE TEMP TRIGGER IF NOT EXISTS follow_history AFTER UPDATE OF history_revision ON main.channel
WHEN NEW.context_epoch = OLD.context_epoch BEGIN
    UPDATE log_segment SET revision = NEW.history_revision
        WHERE channel = NEW.id AND revision = OLD.history_revision;
END;
