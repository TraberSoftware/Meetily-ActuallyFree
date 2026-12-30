use super::{
    files::{Destination, Directory, Publication, Receipt},
    AutoExport, Error, Format, Result,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use sqlx::{Connection, SqliteConnection, SqlitePool};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::{collections::BTreeSet, path::Path};
use tokio::{runtime::Handle, sync::Notify};
use uuid::Uuid;

// SQLx invokes these callbacks on the connection's own thread. Only set a
// flag and wake the listener. No queries, disk work or WebView calls here.
pub(crate) async fn install_hooks(
    connection: &mut SqliteConnection,
    changed: Arc<Notify>,
) -> sqlx::Result<()> {
    let mut handle = connection.lock_handle().await?;
    let dirty = Arc::new(AtomicBool::new(false));
    let update = dirty.clone();
    handle.set_update_hook(move |change| {
        if matches!(
            change.table,
            "auto_export_jobs" | "auto_export_settings" | "summary_processes"
        ) {
            update.store(true, Ordering::Relaxed);
        }
    });
    let rollback = dirty.clone();
    handle.set_rollback_hook(move || rollback.store(false, Ordering::Relaxed));
    handle.set_commit_hook(move || {
        if dirty.swap(false, Ordering::Relaxed) {
            changed.notify_one();
        }
        true
    });
    Ok(())
}

#[derive(sqlx::FromRow)]
pub(super) struct Config {
    pub version: i64,
    pub grant_id: Option<String>,
    pub format: Format,
    pub pattern: String,
    pub export_after_summary: bool,
    pub include_transcriptions: bool,
}

pub(super) async fn config(pool: &SqlitePool) -> Result<Config> {
    Ok(
        sqlx::query_as("SELECT * FROM auto_export_settings WHERE id = 1")
            .fetch_one(pool)
            .await?,
    )
}

/// Copying a library is not consent to publish its documents. In particular,
/// an imported database cannot bring file ownership into this installation.
pub(crate) async fn reset_imported_library(connection: &mut SqliteConnection) -> sqlx::Result<()> {
    let mut tx = connection.begin().await?;
    sqlx::query("UPDATE auto_export_settings SET grant_id = NULL, version = version + 1")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM auto_export_jobs")
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM auto_export_files")
        .execute(&mut *tx)
        .await?;
    tx.commit().await
}

pub(super) async fn configure(
    pool: &SqlitePool,
    config: &Config,
    folder_changed: bool,
) -> Result<()> {
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    let changed = sqlx::query(
        "UPDATE auto_export_settings SET version = version + 1, grant_id = ?, format = ?, pattern = ?,
                export_after_summary = ?, include_transcriptions = ?
         WHERE id = 1 AND version = ?"
    ).bind(&config.grant_id).bind(config.format).bind(&config.pattern)
        .bind(config.export_after_summary).bind(config.include_transcriptions).bind(config.version)
        .execute(&mut *tx).await?;
    if changed.rows_affected() != 1 {
        return Err(Error::Settings);
    }
    if config.grant_id.is_none() {
        sqlx::query("DELETE FROM auto_export_jobs")
            .execute(&mut *tx)
            .await?;
    } else {
        if folder_changed {
            // Do not copy the previous folder's saved meetings to a new one.
            sqlx::query("DELETE FROM auto_export_jobs WHERE state = 'saved'")
                .execute(&mut *tx)
                .await?;
        }
        // Render in the new format. In-flight bytes for the old choice are
        // never redirected. Only outstanding saves follow the user's change.
        retry(&mut tx).await?;
    }
    tx.commit().await?;
    Ok(())
}

pub(super) async fn retry(connection: &mut SqliteConnection) -> Result<()> {
    // Also signal queued work if the renderer missed the original notification.
    sqlx::query(
        "UPDATE auto_export_jobs SET state = 'queued', ticket = NULL, failure = NULL
         WHERE state IN ('failed', 'rendering', 'queued')",
    )
    .execute(connection)
    .await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
struct Meeting {
    id: String,
    title: String,
    created_at: DateTime<Utc>,
    duration_seconds: Option<f64>,
}

#[derive(Serialize, sqlx::FromRow)]
struct Turn {
    id: String,
    text: String,
    audio_start_time: Option<f64>,
    speaker: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    ticket: String,
    format: Format,
    meeting: Meeting,
    transcripts: Vec<Turn>,
    summary: Option<Value>,
    include_transcriptions: bool,
}

#[derive(Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum Reply {
    Idle,
    Ready { job: Snapshot },
    Superseded,
    Failed { reason: Error },
    Saved,
}

enum SnapshotOutcome {
    Ready(Snapshot),
    Deferred,
    Superseded,
}

fn pending_summary(status: &str) -> bool {
    matches!(status, "pending" | "processing" | "summarizing")
}

// Avoid reading a potentially huge turn set when the summary is definitively
// absent or still being regenerated. Other results are decoded below before
// turn limits are applied.
fn raw_summary_possible(status: &str, result: &Option<String>) -> bool {
    if pending_summary(status) {
        return false;
    }
    let Some(raw) = result.as_ref() else {
        return false;
    };
    let trimmed = raw.trim();
    !trimmed.is_empty() && !matches!(trimmed, "null" | "{}" | "[]" | "\"\"")
}

fn usable_summary(status: &str, summary: &Option<Value>) -> bool {
    if pending_summary(status) {
        return false;
    }
    let Some(value) = summary.as_ref() else {
        return false;
    };
    let present = |value: &Value| match value {
        Value::Null => false,
        Value::String(text) => !text.trim().is_empty(),
        Value::Array(values) => !values.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        Value::Bool(_) | Value::Number(_) => true,
    };
    match value {
        Value::Object(fields) => fields.iter().any(|(key, value)| {
            !matches!(key.as_str(), "original_markdown" | "english_cache") && present(value)
        }),
        _ => present(value),
    }
}

async fn snapshot(pool: &SqlitePool, id: &str, ticket: String) -> Result<SnapshotOutcome> {
    let mut tx = pool.begin().await?;
    let settings = sqlx::query_as::<_, (Format, bool, bool)>(
        "SELECT s.format, s.export_after_summary, s.include_transcriptions
         FROM auto_export_settings s, auto_export_jobs j
         WHERE s.grant_id IS NOT NULL AND j.meeting_id = ? AND j.ticket = ?
           AND j.state = 'rendering'",
    )
    .bind(id)
    .bind(&ticket)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((format, export_after_summary, include_transcriptions)) = settings else {
        return Ok(SnapshotOutcome::Superseded);
    };

    let row = sqlx::query_as::<_, (String, bool, Option<String>, Option<String>)>(
        "SELECT lower(status), user_edited, result, result_backup FROM summary_processes WHERE meeting_id = ?"
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    // Duration is timing metadata, not transcript content. Read it even when
    // turns are excluded, without applying the turn count or byte limits.
    let duration: Option<f64> = sqlx::query_scalar(
        "SELECT MAX(COALESCE(audio_end_time, audio_start_time + COALESCE(duration, 0)))
         FROM transcripts WHERE meeting_id = ?",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if duration.is_some_and(|seconds| !seconds.is_finite()) {
        return Err(Error::Read);
    }
    let meeting = sqlx::query_as::<_, Meeting>(
        "SELECT id, title, created_at, ? AS duration_seconds FROM meetings WHERE id = ?",
    )
    .bind(duration)
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;

    if export_after_summary
        && row.as_ref().map_or(true, |(status, _, result, _)| {
            !raw_summary_possible(status, result)
        })
    {
        tx.commit().await?;
        return Ok(SnapshotOutcome::Deferred);
    }

    // With the summary gate enabled, finish the read-only recovery/decode
    // check before applying turn limits. An unready or damaged summary is
    // deferred rather than allowed to fail ahead of a ready meeting. Keep the
    // read transaction open so the later turn snapshot has the same version.
    let mut summary = None;
    if export_after_summary {
        let Some((status, _, result, backup)) = row.as_ref().cloned() else {
            tx.commit().await?;
            return Ok(SnapshotOutcome::Deferred);
        };
        if pending_summary(&status) {
            tx.commit().await?;
            return Ok(SnapshotOutcome::Deferred);
        }
        let pending_status = status.clone();
        let decoded = tokio::task::spawn_blocking(move || {
            crate::summary::commands::saved_export_summary(&pending_status, result, backup)
        })
        .await
        .map_err(|_| Error::Read)?;
        match decoded {
            Ok(value) => summary = value,
            Err(_) => {
                tx.commit().await?;
                return Ok(SnapshotOutcome::Deferred);
            }
        }
        if !usable_summary(&status, &summary) {
            tx.commit().await?;
            return Ok(SnapshotOutcome::Deferred);
        }
    }

    let summary_bytes = row.as_ref().map_or(0, |(_, _, result, backup)| {
        result.as_ref().map_or(0, |value| value.len() as i64)
            + backup.as_ref().map_or(0, |value| value.len() as i64)
    });
    let mut bytes = meeting.title.len() as i64 + summary_bytes;
    let mut count = 0;
    let mut transcripts = Vec::new();
    if include_transcriptions {
        // Count, ordered turns, title and saved summary all see the same SQLite
        // version. Excluded turns never contribute to either limit.
        let (transcript_count, transcript_bytes): (i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), COALESCE(SUM(length(CAST(transcript AS BLOB)) +
                 length(CAST(id AS BLOB)) + COALESCE(length(CAST(speaker AS BLOB)), 0)), 0)
             FROM transcripts WHERE meeting_id = ?",
        )
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        count = transcript_count;
        bytes += transcript_bytes;
    }
    if (include_transcriptions && count > 25_000) || bytes > 8 * 1024 * 1024 {
        return Err(Error::TooLarge);
    }
    if include_transcriptions {
        transcripts = sqlx::query_as::<_, Turn>(
            "SELECT id, transcript AS text, audio_start_time, speaker FROM transcripts
             WHERE meeting_id = ? ORDER BY audio_start_time, rowid",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        if transcripts.len() as i64 != count
            || transcripts
                .iter()
                .any(|t| t.id.is_empty() || t.audio_start_time.is_some_and(|s| !s.is_finite()))
        {
            return Err(Error::Read);
        }
    }
    tx.commit().await?;

    if let Some((status, edited, result, backup)) = row {
        if !export_after_summary {
            let pending_status = status.clone();
            summary = tokio::task::spawn_blocking(move || {
                crate::summary::commands::saved_export_summary(&pending_status, result, backup)
            })
            .await
            .map_err(|_| Error::Read)?
            .map_err(|_| Error::Read)?;
        }
        if matches!(summary, None | Some(Value::Null))
            && (edited
                || !matches!(
                    status.as_str(),
                    "idle"
                        | "pending"
                        | "processing"
                        | "summarizing"
                        | "cancelled"
                        | "failed"
                        | "error"
                ))
        {
            return Err(Error::Read);
        }
        if let Some(Value::Object(fields)) = &mut summary {
            // Never send backup text or a cached translation to the renderer.
            let was_empty = fields.is_empty();
            fields.remove("original_markdown");
            fields.remove("english_cache");
            if !was_empty && fields.is_empty() {
                return Err(Error::Read);
            }
        }
    } else if export_after_summary {
        return Ok(SnapshotOutcome::Deferred);
    }
    Ok(SnapshotOutcome::Ready(Snapshot {
        ticket,
        format,
        meeting,
        transcripts,
        summary,
        include_transcriptions,
    }))
}

async fn claim_next(
    pool: &SqlitePool,
    ticket: &str,
    deferred: &BTreeSet<String>,
) -> Result<Option<String>> {
    // The write waits for the transaction whose commit hook woke us. Deferred
    // IDs are excluded only for this call, so a later ready job is not blocked
    // behind a meeting waiting for its summary.
    let mut sql = String::from(
        "UPDATE auto_export_jobs SET state = 'rendering', ticket = ?
         WHERE meeting_id = (SELECT meeting_id FROM auto_export_jobs WHERE state = 'queued'",
    );
    if !deferred.is_empty() {
        // One JSON parameter avoids SQLite's bind-variable limit when a large
        // library has many meetings waiting for summaries.
        sql.push_str(" AND meeting_id NOT IN (SELECT value FROM json_each(?))");
    }
    sql.push_str(
        " ORDER BY rowid LIMIT 1)
           AND NOT EXISTS (SELECT 1 FROM auto_export_jobs WHERE state = 'rendering')
           AND (SELECT grant_id FROM auto_export_settings WHERE id = 1) IS NOT NULL
         RETURNING meeting_id",
    );
    let deferred_json = if deferred.is_empty() {
        None
    } else {
        Some(serde_json::to_string(deferred).map_err(|_| Error::Database)?)
    };
    let mut query = sqlx::query_scalar::<_, String>(&sql).bind(ticket);
    if let Some(json) = deferred_json {
        query = query.bind(json);
    }
    Ok(query.fetch_optional(pool).await?)
}

pub(super) async fn next(pool: &SqlitePool, recover: bool) -> Result<Reply> {
    if recover {
        // One main window. A new renderer may have replaced the one that
        // owned the last ticket. Failed documents wait for explicit Retry.
        sqlx::query(
            "UPDATE auto_export_jobs SET state = 'queued', ticket = NULL WHERE state = 'rendering'",
        )
        .execute(pool)
        .await?;
    }
    let mut deferred = BTreeSet::new();
    loop {
        // A deferred ticket must never be reused for a different meeting: an
        // old renderer could otherwise finish the wrong job with that ticket.
        let ticket = Uuid::new_v4().to_string();
        let Some(id) = claim_next(pool, &ticket, &deferred).await? else {
            return Ok(Reply::Idle);
        };
        match snapshot(pool, &id, ticket.clone()).await {
            Ok(SnapshotOutcome::Ready(job)) => return Ok(Reply::Ready { job }),
            Ok(SnapshotOutcome::Superseded) => return Ok(Reply::Superseded),
            Ok(SnapshotOutcome::Deferred) => {
                sqlx::query(
                    "UPDATE auto_export_jobs SET state = 'queued', ticket = NULL, failure = NULL
                     WHERE meeting_id = ? AND ticket = ? AND state = 'rendering'",
                )
                .bind(&id)
                .bind(&ticket)
                .execute(pool)
                .await?;
                deferred.insert(id);
            }
            Err(reason) => return fail(pool, &ticket, reason).await,
        }
    }
}

async fn fail(pool: &SqlitePool, ticket: &str, reason: Error) -> Result<Reply> {
    let result = sqlx::query(
        "UPDATE auto_export_jobs SET state = 'failed', failure = ?, ticket = NULL WHERE ticket = ?",
    )
    .bind(reason)
    .bind(ticket)
    .execute(pool)
    .await?;
    Ok(if result.rows_affected() == 1 {
        Reply::Failed { reason }
    } else {
        Reply::Superseded
    })
}

#[derive(sqlx::FromRow)]
struct Plan {
    meeting_id: String,
    title: String,
    created_at: DateTime<Utc>,
    grant_id: String,
    version: i64,
    format: Format,
    pattern: String,
    regenerate: bool,
    backup: bool,
    export_after_summary: bool,
    summary_status: Option<String>,
    summary_result: Option<String>,
    summary_backup: Option<String>,
}

impl AutoExport {
    pub(super) async fn regenerate(&self, pool: &SqlitePool, backup: bool) -> Result<()> {
        // Settings writes do not take this gate. The transaction rechecks the
        // grant and format after the filesystem probe, while this gate keeps an
        // old renderer from publishing over the invalidated ticket.
        let _writer = self.writer.lock().await;
        let config = config(pool).await?;
        let grant = config.grant_id.clone().ok_or(Error::Settings)?;
        let data = self.data.clone();
        let probe_grant = grant.clone();
        let directory = tokio::task::spawn_blocking(move || {
            let directory = Directory::load(&data, &probe_grant)?;
            directory.verify()?;
            Ok::<Directory, Error>(directory)
        })
        .await
        .map_err(|_| Error::Folder)??;
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
        let current =
            sqlx::query_as::<_, Config>("SELECT * FROM auto_export_settings WHERE id = 1")
                .fetch_one(&mut *tx)
                .await?;
        if current.grant_id != config.grant_id || current.format != config.format {
            return Err(Error::Settings);
        }
        // Receipts, not meeting age or IPC paths, define the scope. Historical
        // formats and receipts for another approved folder are not selected.
        sqlx::query(
            "UPDATE auto_export_jobs
             SET state = 'queued', ticket = NULL, failure = NULL, regenerate = 1, backup = ?
             WHERE meeting_id IN (
                 SELECT meeting_id FROM auto_export_files
                 WHERE directory_key = ? AND format = ?
             )
             AND EXISTS (
                 SELECT 1 FROM auto_export_settings
                 WHERE id = 1 AND grant_id = ? AND format = ?
             )",
        )
        .bind(backup)
        .bind(directory.key())
        .bind(config.format)
        .bind(&grant)
        .bind(config.format)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    pub(super) async fn claim(&self, pool: &SqlitePool, recover: bool) -> Result<Reply> {
        // Startup and focus do not need either writer when export is off.
        // The atomic claim below checks the grant again after any wait.
        if !sqlx::query_scalar::<_, bool>(
            "SELECT grant_id IS NOT NULL FROM auto_export_settings WHERE id = 1",
        )
        .fetch_one(pool)
        .await?
        {
            return Ok(Reply::Idle);
        }
        // Reloading the renderer while a device is stalled must not stack up
        // rendered byte buffers. Wait before claiming, without a pool checkout.
        let _writer = self.writer.lock().await;
        next(pool, recover).await
    }

    pub(super) async fn finish(
        &self,
        pool: &SqlitePool,
        ticket: &str,
        rendered: Result<Vec<u8>>,
    ) -> Result<Reply> {
        let writer = self.writer.clone().lock_owned().await;
        let bytes = match rendered {
            Ok(bytes) => bytes,
            Err(error) => return fail(pool, ticket, error).await,
        };
        let pool = pool.clone();
        let ticket = ticket.to_owned();
        let data = self.data.clone();
        #[cfg(test)]
        let pause = self.pause.lock().unwrap().take();
        tokio::task::spawn_blocking(move || {
            // Moving this guard into the worker keeps publication serialized
            // through acknowledgement even if a reload drops the JoinHandle.
            let _writer = writer;
            match write(
                &pool,
                &data,
                &ticket,
                bytes,
                #[cfg(test)]
                pause,
            ) {
                Ok(reply) => Ok(reply),
                Err(reason) => Handle::current().block_on(fail(&pool, &ticket, reason)),
            }
        })
        .await
        .map_err(|_| Error::Write)?
    }
}

async fn defer(pool: &SqlitePool, ticket: &str, meeting_id: &str) -> Result<()> {
    sqlx::query(
        "UPDATE auto_export_jobs SET state = 'queued', ticket = NULL, failure = NULL
         WHERE meeting_id = ? AND ticket = ? AND state = 'rendering'",
    )
    .bind(meeting_id)
    .bind(ticket)
    .execute(pool)
    .await?;
    Ok(())
}

fn summary_values_ready(
    export_after_summary: bool,
    status: Option<&str>,
    result: Option<String>,
    backup: Option<String>,
) -> bool {
    if !export_after_summary {
        return true;
    }
    let Some(status) = status else {
        return false;
    };
    if pending_summary(status) {
        return false;
    }
    let Ok(summary) = crate::summary::commands::saved_export_summary(status, result, backup) else {
        return false;
    };
    usable_summary(status, &summary)
}

fn final_summary_ready(plan: &Plan) -> Result<bool> {
    Ok(summary_values_ready(
        plan.export_after_summary,
        plan.summary_status.as_deref(),
        plan.summary_result.clone(),
        plan.summary_backup.clone(),
    ))
}

async fn claim_summary_ready(pool: &SqlitePool, meeting_id: &str) -> Result<bool> {
    let (export_after_summary, status, result, backup) =
        sqlx::query_as::<_, (bool, Option<String>, Option<String>, Option<String>)>(
            "SELECT s.export_after_summary, lower(p.status), p.result, p.result_backup
         FROM auto_export_settings s
         LEFT JOIN summary_processes p ON p.meeting_id = ?
         WHERE s.id = 1",
        )
        .bind(meeting_id)
        .fetch_one(pool)
        .await?;
    Ok(summary_values_ready(
        export_after_summary,
        status.as_deref(),
        result,
        backup,
    ))
}

/// Blocking worker only. Each database operation finishes and releases its
/// connection before any filesystem operation, including temporary-file Drop.
fn write(
    pool: &SqlitePool,
    data: &Path,
    ticket: &str,
    bytes: Vec<u8>,
    #[cfg(test)] pause: Option<super::tests::Pause>,
) -> Result<Reply> {
    let rt = Handle::current();
    let plan = rt.block_on(
        sqlx::query_as::<_, Plan>(
            "SELECT j.meeting_id, m.title, m.created_at, s.grant_id, s.version, s.format, s.pattern,
                    j.regenerate, j.backup, s.export_after_summary,
                    lower(p.status) AS summary_status, p.result AS summary_result,
                    p.result_backup AS summary_backup
         FROM auto_export_jobs j JOIN meetings m ON m.id = j.meeting_id, auto_export_settings s
         LEFT JOIN summary_processes p ON p.meeting_id = j.meeting_id
         WHERE j.state = 'rendering' AND j.ticket = ? AND s.grant_id IS NOT NULL",
        )
        .bind(ticket)
        .fetch_optional(pool),
    )?;
    let Some(plan) = plan else {
        return Ok(Reply::Superseded);
    };
    if !final_summary_ready(&plan)? {
        rt.block_on(defer(pool, ticket, &plan.meeting_id))?;
        return Ok(Reply::Superseded);
    }
    let directory = Directory::load(data, &plan.grant_id)?;
    let receipt = rt.block_on(
        sqlx::query_as::<_, Receipt>(
            "SELECT filename, digest, pending_digest FROM auto_export_files
         WHERE meeting_id = ? AND directory_key = ? AND format = ?",
        )
        .bind(&plan.meeting_id)
        .bind(directory.key())
        .bind(plan.format)
        .fetch_optional(pool),
    )?;
    let prepared = Destination {
        directory,
        meeting_id: plan.meeting_id,
        title: plan.title,
        created_at: plan.created_at,
        format: plan.format,
        pattern: plan.pattern,
        receipt,
        regenerate: plan.regenerate,
        backup: plan.backup,
        #[cfg(test)]
        pause,
    }
    .prepare(bytes)?;

    let document = prepared.receipt.clone();
    let claim = Claim {
        ticket,
        grant: &plan.grant_id,
        version: plan.version,
        document: &document,
    };
    if !rt.block_on(claim.reserve(pool))? {
        return Ok(Reply::Superseded);
    }

    let mut issued = false;
    let mut withdraw_on_error = false;
    let result = prepared.publish_with_withdraw(
        || {
            // A removed or replaced local grant must no longer authorize this
            // folder, even if the settings row is unchanged.
            if Directory::load(data, claim.grant)?.key() != document.directory_key {
                return Err(Error::Folder);
            }
            let current = rt.block_on(claim.current(pool))?;
            issued =
                current && rt.block_on(claim_summary_ready(pool, &claim.document.meeting_id))?;
            Ok(issued)
        },
        &mut withdraw_on_error,
    );
    if !issued || withdraw_on_error {
        if matches!(&result, Ok(false)) {
            let still_rendering = rt.block_on(
                sqlx::query_scalar::<_, bool>(
                    "SELECT EXISTS(
                     SELECT 1 FROM auto_export_jobs
                     WHERE meeting_id = ? AND ticket = ? AND state = 'rendering'
                 )",
                )
                .bind(&claim.document.meeting_id)
                .bind(ticket)
                .fetch_one(pool),
            )?;
            if still_rendering
                && !rt.block_on(claim_summary_ready(pool, &claim.document.meeting_id))?
            {
                rt.block_on(defer(pool, ticket, &claim.document.meeting_id))?;
            }
        }
        // Withdraw only a pre-write rejection or a proven no-clobber rollback;
        // ambiguous OS outcomes retain their pending recovery receipt.
        rt.block_on(claim.withdraw(pool))?;
    }
    if !result? {
        return Ok(Reply::Superseded);
    }
    rt.block_on(claim.confirm(pool))
}

/// Database-only operations. The confirmed fingerprint and the one candidate
/// cover both sides of a crash or a lost completion after issuing the rename.
struct Claim<'a> {
    ticket: &'a str,
    grant: &'a str,
    version: i64,
    document: &'a Publication,
}

impl Claim<'_> {
    async fn reserve(&self, pool: &SqlitePool) -> Result<bool> {
        let d = self.document;
        let reserved = sqlx::query(
            "INSERT INTO auto_export_files
                (meeting_id, directory_key, format, filename, digest, pending_digest)
             SELECT j.meeting_id, ?, s.format, ?, ?, ?
             FROM auto_export_jobs j, auto_export_settings s
             WHERE j.meeting_id = ? AND j.ticket = ? AND j.state = 'rendering'
               AND s.grant_id = ? AND s.version = ? AND s.format = ?
             ON CONFLICT(meeting_id, directory_key, format) DO UPDATE
                SET filename = excluded.filename, digest = excluded.digest,
                     pending_digest = excluded.pending_digest",
        )
        .bind(&d.directory_key)
        .bind(&d.filename)
        .bind(&d.confirmed)
        .bind(&d.digest)
        .bind(&d.meeting_id)
        .bind(self.ticket)
        .bind(self.grant)
        .bind(self.version)
        .bind(d.format)
        .execute(pool)
        .await?;
        Ok(reserved.rows_affected() == 1)
    }

    // The last cancellable point follows all path and metadata probes. An edit,
    // retry, deletion, folder change or disable while they stalled wins here.
    async fn current(&self, pool: &SqlitePool) -> Result<bool> {
        let d = self.document;
        Ok(sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM auto_export_jobs j JOIN auto_export_files f USING(meeting_id)
                JOIN auto_export_settings s ON s.format = f.format
                WHERE j.meeting_id = ? AND j.ticket = ? AND j.state = 'rendering'
                  AND s.grant_id = ? AND s.version = ? AND f.directory_key = ?
                  AND f.filename = ? AND f.pending_digest = ?
            )",
        )
        .bind(&d.meeting_id)
        .bind(self.ticket)
        .bind(self.grant)
        .bind(self.version)
        .bind(&d.directory_key)
        .bind(&d.filename)
        .bind(&d.digest)
        .fetch_one(pool)
        .await?)
    }

    async fn withdraw(&self, pool: &SqlitePool) -> Result<()> {
        let d = self.document;
        if let Some(previous) = &d.previous_receipt {
            // Restoration is a snapshot restore, not merely clearing the new
            // pending value. In particular, an observed old pending digest must
            // not become the confirmed digest when no OS mutation occurred.
            sqlx::query(
                "UPDATE auto_export_files
                 SET filename = ?, digest = ?, pending_digest = ?
                 WHERE meeting_id = ? AND directory_key = ? AND format = ? AND pending_digest = ?",
            )
            .bind(&previous.filename)
            .bind(&previous.digest)
            .bind(&previous.pending_digest)
            .bind(&d.meeting_id)
            .bind(&d.directory_key)
            .bind(d.format)
            .bind(&d.digest)
            .execute(pool)
            .await?;
            return Ok(());
        }
        let cleanup = if d.confirmed.is_empty() {
            "DELETE FROM auto_export_files WHERE meeting_id = ? AND directory_key = ?
             AND format = ? AND pending_digest = ? AND digest = ''"
        } else {
            "UPDATE auto_export_files SET pending_digest = NULL WHERE meeting_id = ?
             AND directory_key = ? AND format = ? AND pending_digest = ?"
        };
        sqlx::query(cleanup)
            .bind(&d.meeting_id)
            .bind(&d.directory_key)
            .bind(d.format)
            .bind(&d.digest)
            .execute(pool)
            .await?;
        Ok(())
    }

    async fn confirm(&self, pool: &SqlitePool) -> Result<Reply> {
        let d = self.document;
        let mut tx = pool.begin().await?;
        // A late success still describes the actual file. Remember its identity
        // for a fresh edit, without recreating a deleted meeting's receipt or
        // touching settings. Only the original ticket can finish its job.
        let recorded = sqlx::query(
            "UPDATE auto_export_files SET digest = pending_digest, pending_digest = NULL
             WHERE meeting_id = ? AND directory_key = ? AND format = ? AND pending_digest = ?",
        )
        .bind(&d.meeting_id)
        .bind(&d.directory_key)
        .bind(d.format)
        .bind(&d.digest)
        .execute(&mut *tx)
        .await?;
        if recorded.rows_affected() == 0 {
            return Ok(Reply::Superseded);
        }
        let updated = sqlx::query(
            "UPDATE auto_export_jobs SET state = 'saved', ticket = NULL,
                    regenerate = 0, backup = 0
             WHERE ticket = ? AND meeting_id = ? AND state = 'rendering'",
        )
        .bind(self.ticket)
        .bind(&d.meeting_id)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(if updated.rows_affected() == 1 {
            Reply::Saved
        } else {
            Reply::Superseded
        })
    }
}
