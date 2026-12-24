use std::future::Future;

use anyhow::Result;

/// Language behavior requested for one transcription operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LanguageRequest {
    /// Detect independently for every audio chunk and keep the original language.
    Auto,
    /// Detect independently for every audio chunk and translate to English.
    AutoTranslate,
    /// Detect once from the initial audio and keep that original language for the operation.
    DetectOnce,
    /// Use an explicit Whisper language code.
    Explicit(String),
}

impl LanguageRequest {
    pub fn parse(language: Option<&str>) -> Self {
        match language {
            None | Some("auto") => Self::Auto,
            Some("auto-translate") => Self::AutoTranslate,
            Some("auto-single") => Self::DetectOnce,
            Some(code) => Self::Explicit(code.to_string()),
        }
    }

    pub fn is_detect_once(&self) -> bool {
        matches!(self, Self::DetectOnce)
    }
}

/// Detected language state owned by one recording, import, or retranscription job.
///
/// This must not live on the shared WhisperEngine: a later meeting must start
/// with a fresh detection instead of reusing the previous meeting's language.
#[derive(Debug, Default)]
pub struct LanguageSession {
    detected: Option<String>,
}

impl LanguageSession {
    pub fn detected(&self) -> Option<&str> {
        self.detected.as_deref()
    }

    pub fn set_detected(&mut self, language: String) {
        self.detected = Some(language);
    }

    /// Resolve a request, invoking the detector only when detect-once has not
    /// already succeeded in this operation.
    pub async fn resolve<F, Fut>(
        &mut self,
        language: Option<String>,
        detect: F,
    ) -> Result<Option<String>>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<String>>,
    {
        if !LanguageRequest::parse(language.as_deref()).is_detect_once() {
            return Ok(language);
        }
        if let Some(code) = self.detected() {
            return Ok(Some(code.to_string()));
        }

        let code = detect().await?;
        self.set_detected(code.clone());
        Ok(Some(code))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_existing_and_detect_once_modes() {
        assert_eq!(LanguageRequest::parse(None), LanguageRequest::Auto);
        assert_eq!(LanguageRequest::parse(Some("auto")), LanguageRequest::Auto);
        assert_eq!(
            LanguageRequest::parse(Some("auto-translate")),
            LanguageRequest::AutoTranslate
        );
        assert_eq!(
            LanguageRequest::parse(Some("auto-single")),
            LanguageRequest::DetectOnce
        );
        assert_eq!(
            LanguageRequest::parse(Some("ja")),
            LanguageRequest::Explicit("ja".into())
        );
        assert!(LanguageRequest::parse(Some("auto-single")).is_detect_once());
        assert!(!LanguageRequest::parse(Some("auto-translate")).is_detect_once());
    }

    #[test]
    fn session_retains_only_the_successful_detection() {
        let mut session = LanguageSession::default();
        assert_eq!(session.detected(), None);
        session.set_detected("ja".into());
        assert_eq!(session.detected(), Some("ja"));
    }

    #[tokio::test]
    async fn detect_once_runs_the_detector_only_for_the_first_chunk() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let detections = Arc::new(AtomicUsize::new(0));
        let mut session = LanguageSession::default();
        for _ in 0..2 {
            let detections = detections.clone();
            let language = session
                .resolve(Some("auto-single".into()), move || async move {
                    detections.fetch_add(1, Ordering::SeqCst);
                    Ok("ja".to_string())
                })
                .await
                .unwrap();
            assert_eq!(language.as_deref(), Some("ja"));
        }
        assert_eq!(detections.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failed_detection_is_not_cached() {
        let mut session = LanguageSession::default();
        let failed = session
            .resolve(Some("auto-single".into()), || async {
                Err(anyhow::anyhow!("fixture detection failure"))
            })
            .await;
        assert!(failed.is_err());
        assert_eq!(session.detected(), None);

        let resolved = session
            .resolve(Some("auto-single".into()), || async {
                Ok("ja".to_string())
            })
            .await
            .unwrap();
        assert_eq!(resolved.as_deref(), Some("ja"));
    }

    #[tokio::test]
    async fn existing_modes_bypass_the_detector_and_cached_language() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        };

        let detections = Arc::new(AtomicUsize::new(0));
        let mut session = LanguageSession::default();
        session.set_detected("ja".into());
        for language in [
            None,
            Some("auto".into()),
            Some("auto-translate".into()),
            Some("en".into()),
        ] {
            let detections = detections.clone();
            let resolved = session
                .resolve(language.clone(), move || async move {
                    detections.fetch_add(1, Ordering::SeqCst);
                    Ok("fr".to_string())
                })
                .await
                .unwrap();
            assert_eq!(resolved, language);
        }
        assert_eq!(detections.load(Ordering::SeqCst), 0);
        assert_eq!(session.detected(), Some("ja"));
    }
}
