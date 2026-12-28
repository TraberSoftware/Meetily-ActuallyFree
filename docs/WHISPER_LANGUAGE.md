# Whisper transcription language (#84)

The pre-recording control in Settings → Transcription adapts Sebastian
(@perelin)'s [PR #82](https://github.com/TylerBuza/Meetily-ActuallyFree/pull/82).
It and the recorder dialog use `LanguageSelection`. Neither infers a language
from transcript text. Live Parakeet ignores the choice; users can still set
it for post-call Whisper or a later switch to live Whisper.

`ConfigContext` reads `primaryLanguage` independently of display and summary
language. Unset means `auto` (original language); `auto-translate` requests
English translation. `auto-single`, labelled **Detect Once (Original Language)**,
detects once from a bounded aggregate of eligible same-source speech (15-second
target, 30-second hard cap) and then keeps that original language for the whole
operation; it does not translate to English. Mandarin Chinese uses `zh`, English
`en`. The context
owns `set_language_preference`, persists only after native acknowledgement,
and shares a pending sync with `useRecordingStart`. A storage failure rolls
native state back to the previous preference. If rollback fails too, Start
must reapply that preference before using Whisper.

Manual, tray and automatic starts read `api_get_transcript_config` alongside
the runtime check, rather than capturing the initial Parakeet placeholder
before the settings context hydrates. A rejected read ends that attempt;
an absent config defaults to Parakeet as in native `audio/transcription/engine.rs`.
Whisper startup retries a failed sync before loading the model; failure
prevents capture. Parakeet startup does not depend on this IPC.
`PostCallProcessingWorker` continues to
pass the selected language to Whisper and supported Cohere requests, and no
language to Parakeet.

For `auto` and `auto-translate`, the native worker continues to consult the
preference per chunk. For `auto-single`, the worker snapshots the preference at
recording start and owns a `LanguageSession`. The live dispatcher holds
detection-pending chunks and accumulates eligible same-source speech until the
15-second target, without changing the original VAD chunks. System/meeting audio
is preferred when it arrives before detection; otherwise microphone audio is
used. A five-second idle deadline or 30 seconds of pending audio flushes a
partial aggregate so sparse input cannot stall transcription. One whisper-rs
`pcm_to_mel` and `lang_detect` call runs without producing a transcript; the
resulting code is then passed explicitly to the queued and later chunks,
including microphone and system audio. The session lives outside the shared
Whisper engine and is fresh for each recording. Imports and retranscription jobs
build the equivalent bounded aggregate from prepared segments, preferring the
system track when present, and own the equivalent session in `audio/batch.rs`, so
it survives pauses and model reloads but is not shared between jobs. Detection
failure never silently falls back to per-chunk auto: live emits a warning and
skips the failed chunk, while a later chunk may retry; import and queued jobs
fail instead. The direct single-buffer command uses a local session, and the
legacy parallel processor explicitly rejects this mode.

Cohere Transcribe 2 is post-call only and cannot report its own detected
language. For Cohere `auto-single`, the job first runs a temporary Whisper
detection batch on the bounded aggregate of eligible prepared speech segments,
releases it, and validates the result against Cohere's 14 supported languages.
Unset language and
the existing UI `auto` value normalize to `auto-single` for Cohere; automatic
translation is rejected. The detector is selected independently of the
live/post-call Whisper preference using this priority: `large-v3-q5_0`,
`large-v3-turbo`, `large-v3-turbo-q5_0`, `large-v3`, `medium`, then `small`.
Other Whisper models are not implicit detector fallbacks. Parakeet is not a
detector and is never a fallback. If no supported model is available, or
detection fails, the job fails instead of silently returning to per-segment
auto. Unresolved auto modes and unsupported detected codes also fail the job.
No auxiliary Cohere LANGID model is required.

The UI and setter lock through startup, recording, pause, stopping, processing
and saving, even if the recording flag clears before the last chunk. This is a
frontend guard; the native recording session is now the ownership boundary for
detect-once state. `tests/settings/whisper-language.test.tsx` exercises the
Settings route and start hook with React test renderer, delayed provider and
language responses, storage failure, synthetic preferences and mocked IPC,
recording state and select primitives. Native `whisper_engine::language` tests
cover mode parsing and one-detection/reuse behavior. `audio::language_detection`
tests cover the 15-second target, 30-second cap, source priority and aggregation;
worker tests cover pending-chunk preservation, system preference and the pending
buffer bound. The controlled retranscription segment-loop test verifies one
detection across all segments. These tests do not qualify desktop interaction,
real speech recognition, translation accuracy or detection quality on a
particular recording.
