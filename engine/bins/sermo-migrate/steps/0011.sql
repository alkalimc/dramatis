-- Request bytes belong only to the live agent. Remove the cycle before
-- dropping the old log. The converter compacts its private copy afterwards.
UPDATE channel SET log_segment = NULL;
ALTER TABLE channel DROP COLUMN log_segment;
DROP TABLE log_entry;
DROP TABLE log_segment;
ALTER TABLE channel ADD COLUMN history_revision INTEGER NOT NULL DEFAULT 0;
ALTER TABLE channel ADD COLUMN context_epoch INTEGER NOT NULL DEFAULT 0;
ALTER TABLE message ADD COLUMN context_hidden INTEGER NOT NULL DEFAULT 0;
ALTER TABLE channel_summary ADD COLUMN usable INTEGER NOT NULL DEFAULT 1;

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

-- Earlier formats did not timestamp withdrawals. Keep the visible transcript
-- intact but exclude potentially stale context once during conversion.
UPDATE channel SET context_epoch = 1
WHERE id IN (
    SELECT fc.channel FROM fact_channels fc JOIN fact f ON f.id = fc.fact_id
    WHERE f.retracted = 1 OR f.outcome IN ('dropped','lapsed')
);
