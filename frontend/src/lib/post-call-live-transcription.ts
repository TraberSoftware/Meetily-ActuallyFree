import { load } from '@tauri-apps/plugin-store';

export type KeepLiveTranscriptionPreference = 'alwaysAsk' | 'always' | 'never';

export const DEFAULT_KEEP_LIVE_TRANSCRIPTION: KeepLiveTranscriptionPreference = 'alwaysAsk';

export interface TranscriptionModelReference {
  provider: string;
  model: string;
}

const STORE = 'post-call-preferences.json';
const PREFERENCE_KEY = 'keepLiveTranscription';
const options = { autoSave: false, defaults: { [PREFERENCE_KEY]: DEFAULT_KEEP_LIVE_TRANSCRIPTION } };

export function isKeepLiveTranscriptionPreference(value: unknown): value is KeepLiveTranscriptionPreference {
  return value === 'alwaysAsk' || value === 'always' || value === 'never';
}

export function normalizeTranscriptionProvider(provider: string): string {
  return provider === 'localWhisper' ? 'whisper' : provider;
}

export function isSameTranscriptionModel(
  live: TranscriptionModelReference,
  postCall: TranscriptionModelReference,
): boolean {
  if (postCall.provider === 'live') return true;
  return normalizeTranscriptionProvider(live.provider) === normalizeTranscriptionProvider(postCall.provider)
    && live.model === postCall.model;
}

export async function loadKeepLiveTranscriptionPreference(): Promise<KeepLiveTranscriptionPreference> {
  try {
    const store = await load(STORE, options);
    const value = await store.get<unknown>(PREFERENCE_KEY);
    return isKeepLiveTranscriptionPreference(value) ? value : DEFAULT_KEEP_LIVE_TRANSCRIPTION;
  } catch {
    return DEFAULT_KEEP_LIVE_TRANSCRIPTION;
  }
}

export async function saveKeepLiveTranscriptionPreference(
  preference: KeepLiveTranscriptionPreference,
): Promise<void> {
  const store = await load(STORE, options);
  const previous = await store.get<unknown>(PREFERENCE_KEY);
  const fallback = isKeepLiveTranscriptionPreference(previous) ? previous : DEFAULT_KEEP_LIVE_TRANSCRIPTION;
  await store.set(PREFERENCE_KEY, preference);
  try {
    await store.save();
  } catch (error) {
    await store.set(PREFERENCE_KEY, fallback).catch(() => undefined);
    throw error;
  }
}
