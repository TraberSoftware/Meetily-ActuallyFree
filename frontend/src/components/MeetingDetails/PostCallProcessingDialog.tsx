'use client';

import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useConfig } from '@/contexts/ConfigContext';
import {
  completionKey, PostCallJobsProvider, savePostCallMarker, useMeetingJobs, usePostCallJobs, type PostCallView,
} from '@/contexts/PostCallJobsContext';
import {
  DEFAULT_KEEP_LIVE_TRANSCRIPTION,
  isSameTranscriptionModel,
  loadKeepLiveTranscriptionPreference,
  saveKeepLiveTranscriptionPreference,
  type KeepLiveTranscriptionPreference,
  type TranscriptionModelReference,
} from '@/lib/post-call-live-transcription';
import { PostCallProcessingWorker } from './PostCallProcessingWorker';
import { PostCallHandoffCard } from '@/components/PostCallHandoffCard';
import { Button } from '@/components/ui/button';

/** The only page allowed to refresh or open its summary gate is the page for
 * the job's meeting. A new page gets a new lifetime even on a query-only route
 * change. Native ASR and speaker identification continue without this view. */
export function PostCallProcessingDialog(props: PostCallView) {
  const jobs = usePostCallJobs();
  const view = <MeetingJobView key={props.meetingId} {...props} />;
  return jobs ? view : <PostCallJobsProvider>{view}</PostCallJobsProvider>;
}

function MeetingJobView(props: PostCallView) {
  const jobs = usePostCallJobs()!;
  const { meetingId, enabled } = props;
  const { transcriptModelConfig } = useConfig();
  const latest = useRef(props);
  latest.current = props;
  const completed = useRef<number | null>(null);
  const automaticKeep = useRef<string | null>(null);
  const [, setKept] = useState<string | null>(null);
  const [loaded, setLoaded] = useState(0);
  const [refreshError, setRefreshError] = useState(false);
  const [attempt, setAttempt] = useState(0);
  const [keepLivePreference, setKeepLivePreference] = useState<KeepLiveTranscriptionPreference>(
    DEFAULT_KEEP_LIVE_TRANSCRIPTION,
  );
  const [preferencesLoaded, setPreferencesLoaded] = useState(false);
  const [sameModel, setSameModel] = useState(false);
  const { idle, admitting, previous, attempt: admission, resolved, commitRevision: version } = useMeetingJobs(meetingId);

  useEffect(() => {
    let disposed = false;
    setPreferencesLoaded(false);
    void (async () => {
      const preference = await loadKeepLiveTranscriptionPreference();
      const config = preference === 'always'
        ? await invoke<TranscriptionModelReference>('api_get_post_call_transcript_config').catch(() => null)
        : null;
      if (disposed) return;
      setKeepLivePreference(preference);
      setSameModel(config ? isSameTranscriptionModel(transcriptModelConfig, config) : false);
      setPreferencesLoaded(true);
    })();
    return () => { disposed = true; };
  }, [meetingId, transcriptModelConfig.provider, transcriptModelConfig.model]);

  // Refresh once when the transcript commits and once when labels commit.
  useEffect(() => {
    let current = true;
    setRefreshError(false);
    if (version) {
      void (async () => {
        try {
          await latest.current.onRefetchTranscripts?.();
          if (current) setLoaded(version);
        } catch {
          if (current) setRefreshError(true);
        }
      })();
    }
    return () => { current = false; };
  }, [version, attempt]);

  const ready = idle && !admitting && resolved && loaded === version;
  useEffect(() => {
    if (!resolved) completed.current = null;
    if (!ready || completed.current === version) return;
    completed.current = version;
    latest.current.onComplete(version);
  }, [ready, resolved, version]);

  const keep = useCallback(() => {
    const marker = `kept:${admission}`;
    savePostCallMarker(completionKey(meetingId), marker);
    setKept(marker);
  }, [meetingId, admission]);

  const canResolve = enabled && idle && !admitting && !resolved && loaded === version && !previous;
  useEffect(() => {
    if (!canResolve || !preferencesLoaded || keepLivePreference !== 'always' || !sameModel) return;
    const key = `${meetingId}:${admission}`;
    if (automaticKeep.current === key) return;
    automaticKeep.current = key;
    keep();
  }, [canResolve, preferencesLoaded, keepLivePreference, sameModel, keep, meetingId, admission]);

  const updatePreference = useCallback(async (next: KeepLiveTranscriptionPreference) => {
    if (next === 'always' && !sameModel) return false;
    try {
      await saveKeepLiveTranscriptionPreference(next);
      setKeepLivePreference(next);
      return true;
    } catch (error) {
      console.error('Could not save Keep live transcription preference:', error);
      return false;
    }
  }, [sameModel]);

  if (!jobs.snapshot) {
    return enabled && jobs.error ? (
      <PostCallHandoffCard title="Transcription queue unavailable" detail={jobs.error}>
        <Button size="sm" onClick={() => void jobs.refresh()}>Retry connection</Button>
      </PostCallHandoffCard>
    ) : null;
  }
  if (!idle) return null;
  if (version && loaded !== version) {
    return refreshError ? (
      <PostCallHandoffCard title="Transcript saved" detail="The meeting view could not be refreshed.">
        <Button size="sm" onClick={() => setAttempt(n => n + 1)}>Retry refresh</Button>
      </PostCallHandoffCard>
    ) : null;
  }
  if (!enabled || resolved || !preferencesLoaded) return null;
  if (!previous && keepLivePreference === 'always' && sameModel) return null;

  const effectivePreference = keepLivePreference === 'always' && !sameModel
    ? 'alwaysAsk'
    : keepLivePreference;
  return <PostCallProcessingWorker
    meetingId={meetingId}
    meetingFolderPath={props.meetingFolderPath}
    previous={previous}
    preference={effectivePreference}
    onPreferenceChange={updatePreference}
    keep={keep}
  />;
}
