-- Automatic exports can wait for a saved summary and can omit transcripts.
ALTER TABLE auto_export_settings ADD COLUMN export_after_summary INTEGER NOT NULL DEFAULT 1
    CHECK (export_after_summary IN (0, 1));
ALTER TABLE auto_export_settings ADD COLUMN include_transcriptions INTEGER NOT NULL DEFAULT 0
    CHECK (include_transcriptions IN (0, 1));

-- Regeneration is durable across renderer reloads. The backup choice belongs to
-- the queued job, not to a WebView or an IPC-supplied path.
ALTER TABLE auto_export_jobs ADD COLUMN regenerate INTEGER NOT NULL DEFAULT 0
    CHECK (regenerate IN (0, 1));
ALTER TABLE auto_export_jobs ADD COLUMN backup INTEGER NOT NULL DEFAULT 0
    CHECK (backup IN (0, 1));

-- Preserve regeneration metadata when a source edit moves an existing job to
-- the back of the FIFO. Updating rowid retains the old trigger's fairness
-- behavior without deleting and recreating the row (and losing its flags).
DROP TRIGGER auto_export_enqueue;
CREATE TRIGGER auto_export_enqueue INSTEAD OF INSERT ON auto_export_changes
WHEN (SELECT grant_id FROM auto_export_settings WHERE id = 1) IS NOT NULL
 AND (NEW.enroll OR EXISTS (SELECT 1 FROM auto_export_jobs WHERE meeting_id = NEW.meeting_id))
 AND NOT EXISTS (SELECT 1 FROM auto_export_jobs WHERE meeting_id = NEW.meeting_id AND state = 'queued')
BEGIN
    UPDATE auto_export_jobs
    SET rowid = (SELECT COALESCE(MAX(rowid), 0) + 1 FROM auto_export_jobs),
        state = 'queued', ticket = NULL, failure = NULL
    WHERE meeting_id = NEW.meeting_id;
    INSERT INTO auto_export_jobs (meeting_id)
    SELECT NEW.meeting_id
    WHERE NOT EXISTS (SELECT 1 FROM auto_export_jobs WHERE meeting_id = NEW.meeting_id);
END;
