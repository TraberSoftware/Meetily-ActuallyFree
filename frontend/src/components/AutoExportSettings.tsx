'use client';

import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { FolderOpen } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { ConfirmDialog } from '@/components/ui/confirm-dialog';
import { Switch } from '@/components/ui/switch';
import { useI18n, type MessageKey } from '@/i18n';
import { AUTO_EXPORT_CHANGED, exportFailureKey, type AutoExportSettings as Settings } from '@/lib/auto-export';
import type { ExportFormat } from '@/lib/exportSummary';

type Choice = { id: string; folder: string };
type Operation = 'choose' | 'save' | 'disable' | 'retry' | 'regenerate';
type SettingsError = MessageKey | { reason: ReturnType<typeof exportFailureKey> };

const field = 'h-9 min-w-0 rounded-lg border border-af-border bg-af-panel px-3 text-sm text-af-text focus-visible:outline-af-accent';

function example(pattern: string, format: ExportFormat): string | null {
  const tokens: Record<string, string> = {
    date: '2026-09-14', time: '14-30-00', title: 'Design review', id: '1a2b3c4d5e6f',
  };
  const name = pattern.trim();
  if (!name || new TextEncoder().encode(name).length > 96) return null;
  const seen = new Set<string>();
  let duplicate = false;
  const preview = name.replace(/\{(date|time|title|id)\}/g, (match, token: string) => {
    if (seen.has(token)) duplicate = true;
    seen.add(token);
    return tokens[token] ?? match;
  });
  if (duplicate || /[^\p{L}\p{N} _()[\]-]/u.test(preview)) return null;
  const suffix = seen.has('id') ? '' : '~1a2b3c4d5e6f';
  return `${preview}${suffix}.${format === 'markdown' ? 'md' : format}`;
}

export function AutoExportSettings() {
  const { t } = useI18n();
  const [saved, setSaved] = useState<Settings | null>(null);
  const [format, setFormat] = useState<ExportFormat>('markdown');
  const [pattern, setPattern] = useState('');
  const [exportAfterSummary, setExportAfterSummary] = useState(true);
  const [includeTranscriptions, setIncludeTranscriptions] = useState(false);
  const [choice, setChoice] = useState<Choice | null>(null);
  const [busy, setBusy] = useState<Operation | null>(null);
  const [error, setError] = useState<SettingsError | null>(null);
  const [readFailed, setReadFailed] = useState(false);
  const [regenerateOpen, setRegenerateOpen] = useState(false);
  const [backupExisting, setBackupExisting] = useState(false);
  const version = useRef(-1);
  const request = useRef(0);
  const operationId = useRef(0);

  const refresh = useCallback(async () => {
    const id = ++request.current;
    try {
      const value = await invoke<Settings>('api_get_auto_export');
      if (id !== request.current || value.version < version.current) return;
      const next: Settings = {
        ...value,
        exportAfterSummary: value.exportAfterSummary ?? true,
        includeTranscriptions: value.includeTranscriptions ?? false,
      };
      setSaved(next);
      setReadFailed(false);
      // Finishing an export updates the error count. Keep an unsaved folder
      // choice or filename draft until the settings themselves change.
      if (value.version !== version.current) {
        version.current = value.version;
        setFormat(next.format);
        setPattern(next.pattern);
        setExportAfterSummary(next.exportAfterSummary);
        setIncludeTranscriptions(next.includeTranscriptions);
        setChoice(null);
      }
    } catch {
      if (id === request.current) setReadFailed(true);
    }
  }, []);

  useEffect(() => {
    void refresh();
    const subscription = listen(AUTO_EXPORT_CHANGED, refresh).catch(() => undefined);
    window.addEventListener('focus', refresh);
    if (typeof document !== 'undefined' && window.location.hash === '#auto-export') {
      document.getElementById('auto-export')?.scrollIntoView();
    }
    return () => {
      ++request.current;
      ++operationId.current;
      window.removeEventListener('focus', refresh);
      void subscription.then(unlisten => unlisten?.()).catch(() => {});
    };
  }, [refresh]);

  const folder = choice?.folder ?? saved?.folder;
  const preview = example(pattern, format);
  const savedPreview = saved ? example(saved.pattern, saved.format) : null;
  const canRegenerate = !!saved && saved.enabled && !!saved.folder && !!savedPreview;
  const changed = !!saved && (
    !!choice ||
    pattern.trim() !== saved.pattern ||
    format !== saved.format ||
    exportAfterSummary !== saved.exportAfterSummary ||
    includeTranscriptions !== saved.includeTranscriptions
  );

  const discard = () => {
    if (!saved) return;
    setChoice(null);
    setFormat(saved.format);
    setPattern(saved.pattern);
    setExportAfterSummary(saved.exportAfterSummary);
    setIncludeTranscriptions(saved.includeTranscriptions);
    setError(null);
  };

  const run = async (operation: Operation) => {
    // A probe of a new folder can hang. Keep the saved grant revocable and
    // ignore the old operation's reply once Turn off takes precedence.
    if (!saved || (busy && (operation !== 'disable' || busy === 'disable'))) return;
    if (operation === 'save' && (!folder || !preview || !changed)) return;
    if (operation === 'regenerate' && (!saved.enabled || !saved.folder || !savedPreview)) return;
    const id = ++operationId.current;
    setError(null);
    setBusy(operation);
    try {
      if (operation === 'choose') {
        const picked = await invoke<Choice | null>('api_select_auto_export_folder');
        if (picked && id === operationId.current) setChoice(picked);
        return;
      }
      if (operation === 'retry') {
        await invoke('api_retry_auto_exports');
      } else if (operation === 'regenerate') {
        await invoke('api_regenerate_auto_exports', { backup: backupExisting });
      } else {
        const change = operation === 'disable'
          ? { enabled: false, version: saved.version }
          : {
              enabled: true,
              version: saved.version,
              selection: choice?.id,
              format,
              pattern: pattern.trim(),
              exportAfterSummary,
              includeTranscriptions,
            };
        await invoke('api_save_auto_export', { change });
      }
      if (id === operationId.current) await refresh();
    } catch (reason) {
      if (id !== operationId.current) return;
      if (operation === 'disable') setError('autoExport.disableFailed');
      else if (operation === 'choose') setError('autoExport.chooseFailed');
      else if (operation === 'retry') setError('autoExport.retryFailed');
      else if (operation === 'regenerate') setError('autoExport.regenerateFailed');
      else setError({ reason: exportFailureKey(reason) });
      await refresh();
    } finally {
      if (id === operationId.current) setBusy(null);
    }
  };

  return (
    <section id="auto-export" className="min-w-0 space-y-3 rounded-2xl border border-af-border bg-af-panel-2/40 p-5">
      <div className="flex flex-wrap items-center justify-between gap-2">
        <h3 className="text-[15px] font-semibold text-af-text">
          {t('autoExport.title')}
          {saved && !readFailed && <span role="status" className="ml-2 text-xs font-medium text-af-text-3">{t(saved.enabled ? 'common.on' : 'common.off')}</span>}
        </h3>
        {saved?.enabled && (
          <Button size="sm" variant="secondary" disabled={busy === 'disable'} loading={busy === 'disable'} onClick={() => run('disable')}>
            {t('autoExport.turnOff')}
          </Button>
        )}
      </div>
      <p className="text-[13px] leading-relaxed text-af-text-2">
        {t('autoExport.description')}
      </p>
      {readFailed ? (
        <div role="alert" className="flex flex-wrap items-center gap-2 text-[13px] text-af-danger">
          {t('autoExport.unverified')}
          <Button size="sm" variant="secondary" disabled={!!busy} onClick={refresh}>{t('autoExport.reload')}</Button>
        </div>
      ) : !saved ? <p role="status" className="text-sm text-af-text-3">{t('autoExport.loading')}</p> : (
        <>
          <div className="flex flex-wrap items-center gap-3">
            <Button size="sm" variant="secondary" disabled={!!busy} loading={busy === 'choose'} onClick={() => run('choose')}>
              <FolderOpen aria-hidden />{t(folder ? 'autoExport.changeFolder' : 'autoExport.chooseFolder')}
            </Button>
            <span className="min-w-0 flex-1 basis-48 break-all text-[13px] text-af-text-2">
              {folder ?? t(saved.enabled ? 'autoExport.chooseAgain' : 'autoExport.noFolder')}
            </span>
          </div>
          {choice && saved.enabled && saved.folder && (
            <p className="break-all text-xs text-af-text-3">{t('autoExport.currentFolder', { folder: saved.folder })}</p>
          )}
          <div className="flex flex-wrap gap-3">
            <label className="flex min-w-0 flex-col gap-1.5 text-[13px] font-medium text-af-text">
              {t('autoExport.fileFormat')}
              <select className={field} value={format} disabled={!!busy} onChange={e => setFormat(e.target.value as ExportFormat)}>
                <option value="markdown">Markdown (.md)</option>
                <option value="pdf">PDF (.pdf)</option>
                <option value="docx">Word (.docx)</option>
                <option value="txt">{t('autoExport.textFormat')}</option>
                <option value="json">JSON (.json)</option>
              </select>
            </label>
            <label className="flex min-w-0 flex-1 basis-60 flex-col gap-1.5 text-[13px] font-medium text-af-text">
              {t('autoExport.filenamePattern')}
              <input className={`${field} w-full`} value={pattern} disabled={!!busy} aria-invalid={!preview}
                aria-describedby="auto-export-help auto-export-example" onChange={e => setPattern(e.target.value)} />
            </label>
          </div>
          <div className="grid gap-3 sm:grid-cols-2">
            <div className="flex items-start justify-between gap-3 rounded-lg border border-af-border bg-af-panel/40 p-3">
              <div className="min-w-0 space-y-1">
                <label htmlFor="auto-export-after-summary" className="text-[13px] font-medium text-af-text">
                  {t('autoExport.exportAfterSummary')}
                </label>
                <p id="auto-export-after-summary-help" className="text-xs leading-relaxed text-af-text-3">
                  {t('autoExport.exportAfterSummaryHelp')}
                </p>
              </div>
              <Switch
                id="auto-export-after-summary"
                aria-label={t('autoExport.exportAfterSummary')}
                aria-describedby="auto-export-after-summary-help"
                checked={exportAfterSummary}
                disabled={!!busy}
                onCheckedChange={setExportAfterSummary}
              />
            </div>
            <div className="flex items-start justify-between gap-3 rounded-lg border border-af-border bg-af-panel/40 p-3">
              <div className="min-w-0 space-y-1">
                <label htmlFor="auto-export-include-transcriptions" className="text-[13px] font-medium text-af-text">
                  {t('autoExport.includeTranscriptions')}
                </label>
                <p id="auto-export-include-transcriptions-help" className="text-xs leading-relaxed text-af-text-3">
                  {t('autoExport.includeTranscriptionsHelp')}
                </p>
              </div>
              <Switch
                id="auto-export-include-transcriptions"
                aria-label={t('autoExport.includeTranscriptions')}
                aria-describedby="auto-export-include-transcriptions-help"
                checked={includeTranscriptions}
                disabled={!!busy}
                onCheckedChange={setIncludeTranscriptions}
              />
            </div>
          </div>
          <div className="space-y-1 text-xs leading-relaxed text-af-text-3">
            <p id="auto-export-help">
              {t('autoExport.patternHelp', { date: '{date}', time: '{time}', title: '{title}', id: '{id}' })}
            </p>
            <p id="auto-export-example" className={preview ? 'break-all font-mono text-af-text-2' : 'text-af-danger'}>
              {preview ?? t('autoExport.invalidPattern')}
            </p>
            {format === 'pdf' && <p>{t('autoExport.pdfWarning')}</p>}
          </div>
          <p className="text-[13px] leading-relaxed text-af-text-2">
            {t('autoExport.privacyWarning')}
          </p>
          {saved.enabled && changed && (
            <p className="text-[13px] text-af-text-2">
              {t('autoExport.changesApply')}
            </p>
          )}
          <div className="flex flex-wrap items-center gap-3">
            <Button size="sm" disabled={!!busy || !folder || !preview || !changed} loading={busy === 'save'} onClick={() => run('save')}>
              {t(saved.enabled ? 'autoExport.save' : 'autoExport.enable')}
            </Button>
            {changed && <Button size="sm" variant="secondary" disabled={!!busy} onClick={discard}>
              {t('autoExport.discard')}
            </Button>}
            {canRegenerate && <Button
              size="sm"
              variant="secondary"
              disabled={!!busy || changed}
              onClick={() => {
                setBackupExisting(false);
                setRegenerateOpen(true);
              }}
            >
              {t('autoExport.regenerate')}
            </Button>}
            {saved.enabled && <span role="status" className="text-xs text-af-text-3">
              {saved.pending ? t('autoExport.pending', { count: saved.pending }) : saved.failed ? '' : t('autoExport.nonePending')}
            </span>}
          </div>
          {(saved.failed > 0 || saved.pending > 0) && (
            <div className="space-y-2">
              {saved.failed > 0 && <p role="alert" className="break-words text-[13px] text-af-danger">
                {t('autoExport.failed', {
                  count: saved.failed,
                  file: saved.failedFile || saved.failedMeeting || '',
                  reason: t(`autoExport.${exportFailureKey(saved.failure)}`),
                })}
              </p>}
              <Button variant="secondary" size="sm" disabled={!!busy || changed} loading={busy === 'retry'} onClick={() => run('retry')}>
                {t('autoExport.retry')}
              </Button>
            </div>
          )}
        </>
      )}
      {error && <p role="alert" className="text-[13px] text-af-danger">
        {typeof error === 'string' ? t(error) : t('autoExport.saveFailed', { reason: t(`autoExport.${error.reason}`) })}
      </p>}
      <ConfirmDialog
        open={regenerateOpen && canRegenerate}
        onOpenChange={setRegenerateOpen}
        title={t('autoExport.regenerateTitle')}
        description={t('autoExport.regenerateWarning')}
        confirmLabel={t('autoExport.regenerateConfirm')}
        variant="danger"
        confirmDisabled={!!busy}
        onConfirm={() => run('regenerate')}
      >
        <label htmlFor="auto-export-regenerate-backup" className="flex items-start gap-2 text-sm leading-relaxed text-af-text-2">
          <input
            id="auto-export-regenerate-backup"
            type="checkbox"
            className="mt-1 h-4 w-4 shrink-0 accent-af-accent"
            checked={backupExisting}
            disabled={!!busy}
            onChange={event => setBackupExisting(event.target.checked)}
          />
          {t('autoExport.regenerateBackup')}
        </label>
      </ConfirmDialog>
    </section>
  );
}
