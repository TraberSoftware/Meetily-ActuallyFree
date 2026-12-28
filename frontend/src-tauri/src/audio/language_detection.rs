use crate::audio::capture_source::CaptureSource;

/// Accumulate complete VAD segments until at least 15 seconds of speech is
/// available. A segment may cross the target, but never the hard cap.
pub const DETECTION_TARGET_SAMPLES: usize = 15 * 16_000;
pub const DETECTION_MAX_SAMPLES: usize = 30 * 16_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DetectionSource {
    Mic,
    System,
    Mixed,
}

impl From<CaptureSource> for DetectionSource {
    fn from(source: CaptureSource) -> Self {
        match source {
            CaptureSource::Mic => Self::Mic,
            CaptureSource::System => Self::System,
        }
    }
}

#[derive(Debug, Default)]
pub struct DetectionWindow {
    source: Option<DetectionSource>,
    samples: Vec<f32>,
}

impl DetectionWindow {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn source(&self) -> Option<DetectionSource> {
        self.source
    }

    pub fn push(&mut self, source: DetectionSource, samples: &[f32]) -> bool {
        if samples.is_empty() {
            return true;
        }
        if let Some(selected) = self.source {
            if selected != source {
                return false;
            }
        } else {
            self.source = Some(source);
        }

        let remaining = DETECTION_MAX_SAMPLES.saturating_sub(self.samples.len());
        let take = remaining.min(samples.len());
        self.samples.extend_from_slice(&samples[..take]);
        true
    }

    pub fn is_ready(&self) -> bool {
        self.samples.len() >= DETECTION_TARGET_SAMPLES
    }

    pub fn samples(&self) -> Option<&[f32]> {
        (!self.samples.is_empty()).then_some(self.samples.as_slice())
    }

    pub fn reset(&mut self) {
        self.source = None;
        self.samples.clear();
    }
}

pub fn collect_detection_samples<'a, I>(segments: I) -> Option<Vec<f32>>
where
    I: IntoIterator<Item = (DetectionSource, &'a [f32])>,
{
    let segments: Vec<_> = segments
        .into_iter()
        .filter(|(_, samples)| !samples.is_empty())
        .collect();
    if segments.is_empty() {
        return None;
    }

    let selected = if segments
        .iter()
        .any(|(source, _)| *source == DetectionSource::System)
    {
        DetectionSource::System
    } else if segments
        .iter()
        .any(|(source, _)| *source == DetectionSource::Mic)
    {
        DetectionSource::Mic
    } else {
        DetectionSource::Mixed
    };

    let mut window = DetectionWindow::new();
    for (source, samples) in segments {
        if source != selected {
            continue;
        }
        window.push(source, samples);
        if window.is_ready() {
            break;
        }
    }
    window.samples().map(|samples| samples.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_becomes_ready_at_the_exact_detection_target() {
        let mut window = DetectionWindow::new();
        let mut samples = vec![0.25; DETECTION_TARGET_SAMPLES - 1];
        assert!(window.push(DetectionSource::Mic, &samples));
        assert!(!window.is_ready());

        samples.push(0.25);
        assert!(window.push(
            DetectionSource::Mic,
            &samples[DETECTION_TARGET_SAMPLES - 1..]
        ));
        assert!(window.is_ready());
        assert_eq!(
            window.samples().map(|samples| samples.len()),
            Some(DETECTION_TARGET_SAMPLES)
        );
    }

    #[test]
    fn window_truncates_at_the_hard_cap() {
        let mut window = DetectionWindow::new();
        let samples = vec![0.5; DETECTION_MAX_SAMPLES + 16_000];
        assert!(window.push(DetectionSource::System, &samples));
        assert_eq!(
            window.samples().map(|samples| samples.len()),
            Some(DETECTION_MAX_SAMPLES)
        );
        assert!(window.is_ready());
    }

    #[test]
    fn window_accepts_same_source_and_rejects_a_different_source() {
        let mut window = DetectionWindow::new();
        assert!(window.push(DetectionSource::Mic, &[0.1]));
        assert!(window.push(DetectionSource::Mic, &[0.2]));
        assert!(!window.push(DetectionSource::System, &[0.3]));
        assert_eq!(window.source(), Some(DetectionSource::Mic));
        assert_eq!(window.samples(), Some(&[0.1, 0.2][..]));
    }

    #[test]
    fn empty_input_is_ignored_without_selecting_a_source() {
        let mut window = DetectionWindow::new();
        assert!(window.push(DetectionSource::Mic, &[]));
        assert_eq!(window.source(), None);
        assert_eq!(window.samples(), None);
        assert!(!window.is_ready());

        assert!(window.push(DetectionSource::Mic, &[0.1]));
        assert!(window.push(DetectionSource::Mic, &[]));
        assert_eq!(window.samples(), Some(&[0.1][..]));
        assert!(collect_detection_samples([(DetectionSource::System, &[][..])]).is_none());
    }

    #[test]
    fn collection_prefers_system_over_mic_and_preserves_order() {
        let mic = [9.0, 9.0];
        let system_first = [1.0, 2.0];
        let system_second = [3.0];
        let mixed = [7.0];
        let collected = collect_detection_samples([
            (DetectionSource::Mic, &mic[..]),
            (DetectionSource::System, &system_first[..]),
            (DetectionSource::Mixed, &mixed[..]),
            (DetectionSource::System, &system_second[..]),
        ])
        .unwrap();
        assert_eq!(collected, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn collection_combines_segments_until_the_target() {
        let first = vec![0.1; DETECTION_TARGET_SAMPLES / 2];
        let second = vec![0.2; DETECTION_TARGET_SAMPLES / 2];
        let collected = collect_detection_samples([
            (DetectionSource::Mic, first.as_slice()),
            (DetectionSource::Mic, second.as_slice()),
        ])
        .unwrap();

        assert_eq!(collected.len(), DETECTION_TARGET_SAMPLES);
        assert!(collected[..DETECTION_TARGET_SAMPLES / 2]
            .iter()
            .all(|sample| *sample == 0.1));
        assert!(collected[DETECTION_TARGET_SAMPLES / 2..]
            .iter()
            .all(|sample| *sample == 0.2));
    }
}
