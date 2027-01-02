//! The per-session work of an annotation recording, beside the controller: the signals the
//! adapters report (pictures, Shift, strokes) in recording time, which pictures to keep, the
//! plan at stop (VAD, pictures, segments), the compose step (pictures and the pasted text) and
//! the bundle folder. The controller owns one `AnnotationCtx` per annotation session and calls
//! into here from its effect handlers; nothing here steps the state machine.
//!
//! Rules kept here: times are recording time with pauses removed (`RecordingClock`); the words
//! and pictures never reach the log (G7); every wait has a timeout (G5); the bundle folder is
//! private (0700 / 0600).

use std::collections::BTreeSet;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};

use murmur_core::annotations::{
    self as ann, Chunk, InkStroke, PasteTarget, ScreenSample, Selection, Signals, SpeechSpan,
    Summary,
};
use murmur_core::ports::SpeechRegion;
use murmur_core::session::{ComposeWords, TranscriptText};
use murmur_core::{Language, pipeline};

use crate::adapters::draw::{self, FrameInput, Rendered};
use crate::adapters::frontmost::FrontApp;
use crate::adapters::image::{self, Bitmap};
use crate::adapters::pointer::{PointerEvent, PointerFeed};
use crate::adapters::screen::{DisplayInfo, Frame, ScreenCapture};
use crate::adapters::store::AnnotationStatus;
use crate::bundles::{self, DisplayFacts, RecordingClock};
use crate::host::InkPoint;

/// The state of one annotation session, from the hotkey to the save.
pub struct AnnotationCtx {
    pub clock: RecordingClock,
    pub review_at_start: Option<std::sync::Arc<murmur_core::settings::Settings>>,
    pub created_at_ms: i64,
    pub folder: String,
    pub bundle_dir: PathBuf,
    pub candidates_dir: PathBuf,
    pub screen: Option<ScreenCapture>,
    pub display: Option<DisplayInfo>,
    pub pointer: Option<Box<dyn PointerFeed>>,
    /// Signals in recording time.
    pub signals: Signals,
    /// Frame index of each screen sample (the candidate file name), in sample order.
    pub frame_of_sample: Vec<usize>,
    /// Frame indices written to `candidates/`.
    pub kept: BTreeSet<usize>,
    /// Incrementally maintained ink groups matching `ann::ink_groups(&self.signals)`.
    ink_groups: Vec<ann::InkGroup>,
    ink_groups_dirty: bool,
    last_group_has_sample: bool,
    pub shift_held: bool,
    pub screen_failed: bool,
    /// The app in front at the hotkey: where the bundle is pasted. Taken at delivery.
    pub front: Option<FrontApp>,
    /// Its bundle id, kept for the paste target rule and `annotation.json`.
    pub target_bundle_id: Option<String>,
    pub plan: Option<Planned>,
    pub chunks: Vec<Chunk>,
    pub words: Option<ComposeWords>,
    pub rendered: Option<Rendered>,
    pub compose_ms: Option<u64>,
    /// Why the words failed, when they did (the failed history row names it).
    pub failure: Option<murmur_core::session::FailureKind>,
}

/// The outcome of the plan step.
#[derive(Debug, Clone)]
pub struct Planned {
    /// Never associate a preview with a substituted nearest-kept picture.
    pub exact_pictures: bool,
    pub selection: Selection,
    /// `candidates/<frame>.png` for each picture, in picture order.
    pub pictures: Vec<PathBuf>,
    pub regions: Vec<SpeechRegion>,
    pub total_samples: usize,
}

impl Planned {
    /// Whether the user drew anything: a picture is wanted, even when none could be made.
    pub fn pictures_wanted(&self) -> bool {
        !self.selection.keyframes.is_empty() || self.selection.dropped_groups > 0
    }

    /// The VAD spans in recording milliseconds (to place the marks inside the words).
    pub fn speech_spans(&self) -> Vec<SpeechSpan> {
        self.regions
            .iter()
            .map(|r| SpeechSpan {
                start_ms: ann::samples_to_ms(r.start),
                end_ms: ann::samples_to_ms(r.end),
            })
            .collect()
    }
}

impl AnnotationCtx {
    /// A fresh context; the bundle folder and `candidates/` are created now (mode 0700).
    pub fn new(
        root: &Path,
        created_at_ms: i64,
        session_id: u64,
        clock: RecordingClock,
    ) -> Result<AnnotationCtx, std::io::Error> {
        let folder = bundles::folder_name(created_at_ms, &format!("{session_id:x}"));
        let bundle_dir = root.join(&folder);
        let candidates_dir = bundle_dir.join("candidates");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(bundles::FOLDER_MODE)
            .create(&candidates_dir)?;
        Ok(AnnotationCtx {
            clock,
            review_at_start: None,
            created_at_ms,
            folder,
            bundle_dir,
            candidates_dir,
            screen: None,
            display: None,
            pointer: None,
            signals: Signals::default(),
            frame_of_sample: Vec::new(),
            kept: BTreeSet::new(),
            ink_groups: Vec::new(),
            ink_groups_dirty: false,
            last_group_has_sample: false,
            shift_held: false,
            screen_failed: false,
            front: None,
            target_bundle_id: None,
            plan: None,
            chunks: Vec::new(),
            words: None,
            rendered: None,
            compose_ms: None,
            failure: None,
        })
    }

    /// Pictures the pill shows: the pictures once chosen, else the ink groups so far.
    pub fn images(&self) -> u32 {
        match &self.plan {
            Some(plan) => plan.selection.keyframes.len() as u32,
            None if self.ink_groups_dirty => ann::ink_groups(&self.signals).len() as u32,
            None => self.ink_groups.len() as u32,
        }
    }

    /// A picture arrived. Returns true when the pill should refresh.
    pub fn on_frame(&mut self, frame: Frame) -> bool {
        let Some(t_ms) = self.clock.recording_from_wall(frame.t_ms) else {
            return false;
        };
        if self
            .signals
            .strokes
            .last()
            .is_some_and(|last| t_ms <= last.t1_ms)
        {
            self.ink_groups_dirty = true;
        }
        self.signals.samples.push(ScreenSample {
            t_ms,
            cells: frame.cells,
        });
        self.frame_of_sample.push(frame.index);
        false
    }

    /// Shift went down or up. Shift down means a stroke may follow: the newest picture is
    /// kept now, so the picture right before the drawing is there even when the stroke takes
    /// longer than the screen adapter's memory. Returns true when the pill should refresh.
    pub fn on_pointer(&mut self, event: PointerEvent) -> bool {
        match event {
            PointerEvent::Shift(held) => {
                self.shift_held = held;
                if held && let Some(frame) = self.frame_of_sample.last().copied() {
                    self.keep(frame);
                }
                false
            }
        }
    }

    /// A stroke from the drawing layer (epoch milliseconds). The picture before its group's
    /// first stroke is kept. Returns true when the pill should refresh.
    pub fn on_stroke(&mut self, points: Vec<InkPoint>, started_ms: f64, ended_ms: f64) -> bool {
        let (Some(t0_ms), Some(t1_ms)) = (
            self.clock.recording_from_epoch(started_ms),
            self.clock.recording_from_epoch(ended_ms),
        ) else {
            return false;
        };
        if points.is_empty() {
            return false;
        }
        let t1_ms = t1_ms.max(t0_ms);
        if self.review_at_start.is_some()
            && let Some(index) = ann::sample_before(&self.signals.samples, t0_ms)
            && self.signals.samples[index].t_ms <= t0_ms
            && let Some(frame) = self.frame_of_sample.get(index).copied()
        {
            self.keep(frame);
        }
        let out_of_order = self.ink_groups_dirty
            || self
                .signals
                .strokes
                .last()
                .is_some_and(|last| t0_ms < last.t1_ms);
        let groups_before = if self.ink_groups_dirty {
            ann::ink_groups(&self.signals).len()
        } else {
            self.ink_groups.len()
        };
        let index = self.signals.strokes.len();
        self.signals.strokes.push(InkStroke {
            t0_ms,
            t1_ms,
            points: points.into_iter().map(|p| (p.x, p.y)).collect(),
        });
        if out_of_order {
            self.ink_groups = ann::ink_groups(&self.signals);
            self.ink_groups_dirty = false;
            self.last_group_has_sample = self
                .ink_groups
                .last()
                .is_some_and(|g| ann::sample_before(&self.signals.samples, g.t0_ms).is_some());
            for i in 0..self.ink_groups.len() {
                let t0_ms = self.ink_groups[i].t0_ms;
                if let Some(sample) = ann::sample_before(&self.signals.samples, t0_ms)
                    && let Some(frame) = self.frame_of_sample.get(sample).copied()
                {
                    self.keep(frame);
                }
            }
        } else {
            ann::push_ink_group(&mut self.ink_groups, &self.signals, index);
            if self.ink_groups.len() > groups_before {
                self.last_group_has_sample = false;
            }
            if !self.last_group_has_sample
                && let Some(group) = self.ink_groups.last()
                && let Some(sample) = ann::sample_before(&self.signals.samples, group.t0_ms)
            {
                self.last_group_has_sample = true;
                if let Some(frame) = self.frame_of_sample.get(sample).copied() {
                    self.keep(frame);
                }
            }
        }
        self.ink_groups.len() != groups_before
    }

    /// Asks the screen adapter to keep a picture as a candidate PNG, once.
    fn keep(&mut self, frame: usize) {
        if self.kept.contains(&frame) {
            return;
        }
        let Some(screen) = &self.screen else {
            return;
        };
        match screen.keep_frame(frame) {
            Ok(()) => {
                self.kept.insert(frame);
            }
            Err(error) => tracing::debug!(%error, "candidate picture not kept"),
        }
    }
}

/// What the controller hands to `plan` (its own copies: the plan runs on another thread).
#[derive(Clone)]
pub struct PlanInput {
    pub review: bool,
    pub signals: Signals,
    pub frame_of_sample: Vec<usize>,
    pub kept: BTreeSet<usize>,
    pub candidates_dir: PathBuf,
    pub stopped_ms: u64,
}

/// Chooses the pictures and makes sure each has a file on disk. Pure work plus a few PNG
/// writes from the pictures still in memory; blocking, call it off the controller loop.
pub fn plan(
    mut input: PlanInput,
    regions: &[SpeechRegion],
    total_samples: usize,
    recent: &[(usize, Bitmap)],
) -> Planned {
    input.signals.stopped_ms = input.stopped_ms;
    input.signals.speech = regions
        .iter()
        .map(|r| SpeechSpan {
            start_ms: ann::samples_to_ms(r.start),
            end_ms: ann::samples_to_ms(r.end),
        })
        .collect();
    let mut selection = if input.review {
        ann::review_keyframes(&input.signals)
    } else {
        ann::select_keyframes(&input.signals)
    };

    // A file for every picture: kept already, still in memory, or the nearest kept one.
    let mut kept: Vec<usize> = input.kept.iter().copied().collect();
    let mut pictures = Vec::with_capacity(selection.keyframes.len());
    let mut missing = Vec::new();
    let mut exact_pictures = selection.dropped_groups == 0;
    for (i, keyframe) in selection.keyframes.iter().enumerate() {
        let frame = input.frame_of_sample.get(keyframe.sample).copied();
        let path_of = |frame: usize| input.candidates_dir.join(format!("{frame}.png"));
        let chosen = match frame {
            Some(frame) if kept.contains(&frame) => Some(frame),
            Some(frame) => match recent.iter().find(|(f, _)| *f == frame) {
                Some((_, bitmap)) => match image::write_png(bitmap, &path_of(frame)) {
                    Ok(()) => {
                        kept.push(frame);
                        Some(frame)
                    }
                    Err(error) => {
                        tracing::warn!(%error, "picture not written");
                        bundles::nearest_kept(frame, &kept)
                    }
                },
                None => bundles::nearest_kept(frame, &kept),
            },
            None => kept.last().copied(),
        };
        exact_pictures &= chosen.is_some()
            && chosen == frame
            && input
                .signals
                .samples
                .get(keyframe.sample)
                .is_some_and(|s| s.t_ms <= keyframe.t_ms);
        match chosen {
            Some(frame) => pictures.push(path_of(frame)),
            None => missing.push(i),
        }
    }
    // An exact-review bundle must not persist a nearest-kept substitute, or renumber
    // a later scene onto words from a dropped one. Segment and save words only.
    if input.review && !exact_pictures {
        let lost = selection
            .dropped_groups
            .saturating_add(selection.marks.len());
        selection = Selection {
            dropped_groups: lost,
            ..Selection::default()
        };
        pictures.clear();
        missing.clear();
    }
    // A picture without any file cannot be drawn: its groups are dropped and the rest renumbered.
    if !missing.is_empty() {
        tracing::warn!(dropped = missing.len(), "pictures without a file dropped");
        let mut renumber = vec![0usize; selection.keyframes.len() + 1];
        let mut n = 0;
        selection.keyframes = selection
            .keyframes
            .into_iter()
            .enumerate()
            .filter(|(i, _)| !missing.contains(i))
            .map(|(i, mut k)| {
                n += 1;
                renumber[i + 1] = n;
                k.n = n;
                k
            })
            .collect();
        let before = selection.marks.len();
        selection.marks.retain(|m| renumber[m.keyframe] != 0);
        selection.dropped_groups += before - selection.marks.len();
        for (label, mark) in selection.marks.iter_mut().enumerate() {
            mark.keyframe = renumber[mark.keyframe];
            mark.label = label as u32 + 1;
        }
    }
    if selection.dropped_groups > 0 {
        tracing::info!(
            dropped = selection.dropped_groups,
            "ink groups without a picture"
        );
    }
    Planned {
        exact_pictures,
        selection,
        pictures,
        regions: regions.to_vec(),
        total_samples,
    }
}

/// The audio ranges to transcribe, one picture each, and the chunk each becomes.
pub fn segments(planned: &Planned) -> Vec<pipeline::Segment> {
    let starts = ann::keyframe_starts_in_samples(&planned.selection.keyframes);
    pipeline::segment_by_keyframes(
        planned.total_samples,
        &planned.regions,
        &starts,
        ann::segment_lead_samples(),
    )
}

/// The chunk of a transcribed segment (picture index to the 1-based picture number).
pub fn chunk_of(segment: &pipeline::Segment, text: String) -> Chunk {
    Chunk {
        start_ms: ann::samples_to_ms(segment.speech.start),
        end_ms: ann::samples_to_ms(segment.speech.end),
        keyframe: segment.keyframe + 1,
        text: TranscriptText(text),
    }
}

/// What the compose step produced besides the files.
pub struct Composed {
    rendered: Rendered,
    stage: Option<ReviewStage>,
}

/// Workers may finish after discard or the compose timeout. Only the controller may
/// publish a current result. Non-recursive directory creation never resurrects a bundle.
struct ReviewStage(PathBuf);
impl ReviewStage {
    fn new(bundle: &Path) -> Result<Self, String> {
        let stage = bundle.join(format!(".review-{}", uuid::Uuid::new_v4()));
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&stage)
            .map_err(|e| e.to_string())?;
        Ok(Self(stage))
    }
    fn publish(&self, bundle: &Path) -> Result<(), String> {
        let mut installed = Vec::new();
        for name in ["frames", "summary.md", "annotation.json"] {
            let dst = bundle.join(name);
            if let Err(err) = std::fs::rename(self.0.join(name), &dst) {
                for p in installed {
                    if p == bundle.join("frames") {
                        let _ = std::fs::remove_dir_all(p);
                    } else {
                        let _ = std::fs::remove_file(p);
                    }
                }
                return Err(err.to_string());
            }
            installed.push(dst);
        }
        Ok(())
    }
}
impl Drop for ReviewStage {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
impl Composed {
    pub fn publish(mut self, bundle: &Path) -> Result<Rendered, String> {
        if let Some(stage) = self.stage {
            stage.publish(bundle)?;
            for (index, frame) in self.rendered.frames.iter_mut().enumerate() {
                *frame = bundle.join("frames").join(format!("{}.png", index + 1));
            }
        }
        Ok(self.rendered)
    }
}

/// Draws the pictures and writes `summary.md` and `annotation.json`. Blocking.
#[allow(clippy::too_many_arguments)]
pub fn compose(
    bundle_dir: &Path,
    planned: &Planned,
    chunks: &[Chunk],
    words: ComposeWords,
    language: Language,
    duration_ms: u64,
    created_at_ms: i64,
    model_id: Option<&str>,
    display: Option<DisplayFacts>,
    target_bundle_id: Option<&str>,
    review: bool,
) -> Result<Composed, String> {
    if review && !planned.exact_pictures {
        return Err("exact review frames unavailable".into());
    }
    let stage = review.then(|| ReviewStage::new(bundle_dir)).transpose()?;
    let output = stage.as_ref().map_or(bundle_dir, |s| s.0.as_path());
    let mut pictures: Vec<Bitmap> = Vec::with_capacity(planned.pictures.len());
    for path in &planned.pictures {
        pictures.push(image::read_png(path).map_err(|e| e.to_string())?);
    }
    // Marks per picture (borrowed slices need the per-picture vectors to live here).
    let per_keyframe: Vec<Vec<ann::Mark>> = planned
        .selection
        .keyframes
        .iter()
        .map(|k| {
            planned
                .selection
                .marks
                .iter()
                .filter(|m| m.keyframe == k.n)
                .cloned()
                .collect()
        })
        .collect();
    let frames: Vec<FrameInput<'_>> = planned
        .selection
        .keyframes
        .iter()
        .zip(&pictures)
        .zip(&per_keyframe)
        .map(|((k, picture), marks)| FrameInput {
            n: k.n,
            picture,
            marks,
        })
        .collect();
    let rendered = draw::render_for_delivery(&frames, output, review).map_err(|e| e.to_string())?;
    let status = status_of(words, true, true);
    // The saved text is the one an ordinary app receives (no paths).
    let summary = summary_text(
        language,
        PasteTarget::Other,
        bundle_dir,
        planned,
        chunks,
        words,
    );
    let json = bundles::annotation_json(
        created_at_ms,
        duration_ms,
        language.code(),
        model_id,
        display,
        target_bundle_id,
        &planned.selection.keyframes,
        &planned.selection.marks,
        chunks,
        &planned.speech_spans(),
        status,
        review,
    );
    bundles::write_bundle_files(output, &summary, &json).map_err(|e| e.to_string())?;
    Ok(Composed { rendered, stage })
}

/// The text to paste: the words with the marks of the pictures (and their paths for a
/// terminal), or the words alone.
pub fn summary_text(
    language: Language,
    target: PasteTarget,
    bundle_dir: &Path,
    planned: &Planned,
    chunks: &[Chunk],
    words: ComposeWords,
) -> String {
    ann::summary_text(&Summary {
        language,
        target,
        bundle_dir: &bundle_dir.to_string_lossy(),
        marks: &planned.selection.marks,
        chunks,
        speech: &planned.speech_spans(),
        transcription_failed: words == ComposeWords::Failed,
    })
}

/// Keep the original picture/mark numbers. A swipe or omitted card must never remap words
/// onto another image. No file paths are sent to the UI or placed in a caption.
pub fn review_cards(
    session: u64,
    language: Language,
    planned: &Planned,
    chunks: &[Chunk],
    words: ComposeWords,
    pictures: &[crate::host::AnnotationPicture],
) -> Option<crate::host::AnnotationReview> {
    let keys = &planned.selection.keyframes;
    if !planned.exact_pictures
        || keys.is_empty()
        || keys.len() != pictures.len()
        || keys.len() > ann::MAX_KEYFRAMES
        || keys.iter().enumerate().any(|(i, k)| k.n != i + 1)
        || chunks
            .iter()
            .any(|c| c.keyframe == 0 || c.keyframe > keys.len())
    {
        return None;
    }
    let speech = planned.speech_spans();
    let cards = keys
        .iter()
        .zip(pictures)
        .map(|(k, picture)| {
            let chunks: Vec<_> = chunks
                .iter()
                .filter(|c| c.keyframe == k.n)
                .cloned()
                .collect();
            let marks: Vec<_> = planned
                .selection
                .marks
                .iter()
                .filter(|m| m.keyframe == k.n)
                .cloned()
                .collect();
            let caption = ann::summary_text(&Summary {
                language,
                target: PasteTarget::Other,
                bundle_dir: "",
                marks: &marks,
                chunks: &chunks,
                speech: &speech,
                transcription_failed: words == ComposeWords::Failed,
            });
            crate::host::AnnotationCard {
                number: k.n,
                picture: Some(picture.clone()),
                caption,
            }
        })
        .collect();
    Some(crate::host::AnnotationReview { session, cards })
}

/// The row status: failed words win, then pictures wanted but not made, else ok.
pub fn status_of(words: ComposeWords, pictures_wanted: bool, rendered: bool) -> AnnotationStatus {
    match (words, pictures_wanted, rendered) {
        (ComposeWords::Failed, _, _) => AnnotationStatus::Failed,
        (_, true, false) => AnnotationStatus::TextOnly,
        _ => AnnotationStatus::Ok,
    }
}

/// Facts about the display for `annotation.json`.
pub fn display_facts(display: Option<&DisplayInfo>) -> Option<DisplayFacts> {
    display.map(|d| DisplayFacts {
        width_pt: d.rect.width,
        height_pt: d.rect.height,
        scale: d.scale,
    })
}

/// Removes the candidate pictures after the save (the chosen ones are in `frames/`).
pub fn remove_candidates(candidates_dir: &Path) {
    if let Err(error) = std::fs::remove_dir_all(candidates_dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove the candidate pictures");
    }
}

/// Removes the whole bundle folder (a dropped session), if it is under `root`.
pub fn remove_bundle(root: &Path, folder: &str) {
    let Some(path) = bundles::bundle_path(root, folder) else {
        return;
    };
    if let Err(error) = std::fs::remove_dir_all(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "could not remove a dropped bundle folder");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use murmur_core::annotations::{GRID_CELLS, Keyframe};

    fn scratch() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("murmur-plan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample(t_ms: u64) -> ScreenSample {
        ScreenSample {
            t_ms,
            cells: vec![0.3; GRID_CELLS],
        }
    }

    fn stroke(t0_ms: u64, t1_ms: u64) -> InkStroke {
        InkStroke {
            t0_ms,
            t1_ms,
            points: vec![(0.1, 0.1), (0.2, 0.2)],
        }
    }

    fn region(start_s: f64, end_s: f64) -> SpeechRegion {
        let sr = murmur_core::SAMPLE_RATE_HZ as f64;
        SpeechRegion {
            start: (start_s * sr) as usize,
            end: (end_s * sr) as usize,
        }
    }

    #[test]
    fn plan_uses_the_kept_picture_before_the_stroke_and_drops_groups_without_one() {
        let dir = scratch();
        let candidates_dir = dir.join("candidates");
        std::fs::create_dir_all(&candidates_dir).unwrap();
        // Frames 0..=5 at 500 ms steps; only frame 3 (1.5 s) was kept on disk.
        std::fs::write(candidates_dir.join("3.png"), b"png").unwrap();
        let signals = Signals {
            stopped_ms: 4_000,
            samples: (0..6).map(|i| sample(i * 500)).collect(),
            strokes: vec![stroke(2_100, 2_400)],
            speech: Vec::new(),
        };
        let input = PlanInput {
            review: false,
            signals,
            frame_of_sample: (0..6).collect(),
            kept: [3].into_iter().collect(),
            candidates_dir: candidates_dir.clone(),
            stopped_ms: 4_000,
        };
        let strict = plan(
            PlanInput {
                review: true,
                ..input.clone()
            },
            &[region(0.0, 3.0)],
            64_000,
            &[],
        );
        assert!(!strict.exact_pictures);
        assert!(
            strict.pictures.is_empty()
                && strict.selection.keyframes.is_empty()
                && strict.selection.marks.is_empty()
        );
        let planned = plan(input, &[region(0.0, 3.0)], 64_000, &[]);
        assert_eq!(planned.selection.keyframes.len(), 1);
        // The sample before 2.1 s is frame 4 (2.0 s); it is not kept, the nearest kept is 3.
        assert_eq!(planned.pictures, vec![candidates_dir.join("3.png")]);
        assert_eq!(planned.selection.marks.len(), 1);
        assert!(planned.pictures_wanted());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn plan_without_any_kept_picture_drops_the_group_and_still_wants_pictures() {
        let dir = scratch();
        let candidates_dir = dir.join("candidates");
        let signals = Signals {
            stopped_ms: 4_000,
            samples: (0..6).map(|i| sample(i * 500)).collect(),
            strokes: vec![stroke(2_100, 2_400)],
            speech: Vec::new(),
        };
        let input = PlanInput {
            review: false,
            signals,
            frame_of_sample: (0..6).collect(),
            kept: BTreeSet::new(),
            candidates_dir,
            stopped_ms: 4_000,
        };
        let planned = plan(input, &[], 64_000, &[]);
        assert!(planned.selection.keyframes.is_empty());
        assert!(planned.selection.marks.is_empty());
        assert_eq!(planned.selection.dropped_groups, 1);
        assert!(planned.pictures_wanted());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delayed_review_worker_cannot_resurrect_or_publish_a_discarded_bundle() {
        let dir = scratch();
        let bundle = dir.join("bundle");
        std::fs::create_dir(&bundle).unwrap();
        let stage = ReviewStage::new(&bundle).unwrap();
        std::fs::remove_dir_all(&bundle).unwrap();
        assert!(ReviewStage::new(&bundle).is_err());
        let pixels = Bitmap::new(4, 4).unwrap();
        let input = FrameInput {
            n: 1,
            picture: &pixels,
            marks: &[],
        };
        assert!(draw::render_for_delivery(&[input], &stage.0, true).is_err());
        assert!(stage.publish(&bundle).is_err());
        assert!(!bundle.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn words_before_the_first_picture_are_in_the_first_segment() {
        let planned = Planned {
            exact_pictures: true,
            selection: Selection {
                keyframes: vec![Keyframe {
                    n: 1,
                    t_ms: 10_000,
                    sample: 20,
                }],
                marks: Vec::new(),
                dropped_groups: 0,
            },
            pictures: vec![PathBuf::from("x")],
            regions: vec![region(0.5, 5.0), region(11.0, 14.0)],
            total_samples: 16_000 * 20,
        };
        // Both regions belong to the only picture, so they pack into one segment.
        let segments = segments(&planned);
        assert_eq!(segments.len(), 1);
        assert_eq!(segments[0].keyframe, 0);
        let chunk = chunk_of(&segments[0], "words".into());
        assert_eq!(
            (chunk.start_ms, chunk.end_ms, chunk.keyframe),
            (500, 14_000, 1)
        );
    }

    #[test]
    fn status_rules() {
        assert_eq!(
            status_of(ComposeWords::Failed, true, true),
            AnnotationStatus::Failed
        );
        assert_eq!(
            status_of(ComposeWords::Transcribed, true, false),
            AnnotationStatus::TextOnly
        );
        assert_eq!(
            status_of(ComposeWords::Transcribed, false, false),
            AnnotationStatus::Ok
        );
        assert_eq!(
            status_of(ComposeWords::None, true, true),
            AnnotationStatus::Ok
        );
    }

    #[test]
    fn no_plan_means_no_pictures_wanted() {
        let planned = Planned {
            exact_pictures: true,
            selection: Selection::default(),
            pictures: Vec::new(),
            regions: Vec::new(),
            total_samples: 0,
        };
        assert!(!planned.pictures_wanted());
    }

    struct ScratchDir(std::path::PathBuf);

    impl ScratchDir {
        fn new(name: &str) -> Self {
            static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "murmur_ann_sess_test_{name}_{}_{id}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for ScratchDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sync_and_check_equivalence(ctx: &AnnotationCtx) {
        let expected_groups = ann::ink_groups(&ctx.signals);
        assert_eq!(ctx.ink_groups, expected_groups);
        assert_eq!(ctx.images(), expected_groups.len() as u32);
        let expected_last_sample = expected_groups
            .last()
            .is_some_and(|g| ann::sample_before(&ctx.signals.samples, g.t0_ms).is_some());
        assert_eq!(ctx.last_group_has_sample, expected_last_sample);
        assert!(!ctx.ink_groups_dirty);
    }

    #[test]
    fn incremental_ink_groups_match_full_recompute_across_groups_changes_and_out_of_order() {
        const EPOCH0: f64 = 1_000_000.0;
        let dir = ScratchDir::new("equiv");
        let mut ctx = AnnotationCtx::new(
            &dir.0,
            1_000,
            1,
            RecordingClock::new(std::time::Instant::now(), EPOCH0),
        )
        .unwrap();

        // Stroke arrives before any screen frame: group 0 exists, unresolved sample.
        assert!(ctx.on_stroke(
            vec![InkPoint { x: 0.1, y: 0.1 }],
            EPOCH0 + 200.0,
            EPOCH0 + 300.0
        ));
        sync_and_check_equivalence(&ctx);

        // Frame 0 arrives with t_ms before group 0 -> invalidates/resolves via dirty fallback on next stroke.
        ctx.on_frame(Frame {
            index: 0,
            t_ms: 100,
            cells: vec![0.0; 16],
        });
        assert!(ctx.ink_groups_dirty);

        // Nearby stroke merges into group 0 and resolves dirty state.
        ctx.on_stroke(
            vec![InkPoint { x: 0.2, y: 0.2 }],
            EPOCH0 + 350.0,
            EPOCH0 + 420.0,
        );
        sync_and_check_equivalence(&ctx);

        // Frame 1 with screen change and t_ms after current last group does not invalidate cache.
        ctx.on_frame(Frame {
            index: 1,
            t_ms: 1_000,
            cells: vec![0.5; 16],
        });
        assert!(!ctx.ink_groups_dirty);

        // Frame 2 with large screen change after group 0 splits/creates a new group after gap.
        ctx.on_frame(Frame {
            index: 2,
            t_ms: 5_000,
            cells: vec![1.0; 16],
        });
        assert!(!ctx.ink_groups_dirty);

        assert!(ctx.on_stroke(
            vec![InkPoint { x: 0.5, y: 0.5 }],
            EPOCH0 + 5_200.0,
            EPOCH0 + 5_300.0
        ));
        sync_and_check_equivalence(&ctx);
        assert_eq!(ctx.ink_groups.len(), 2);

        // Same screen within short gap merges into group 1.
        assert!(!ctx.on_stroke(
            vec![InkPoint { x: 0.6, y: 0.6 }],
            EPOCH0 + 5_350.0,
            EPOCH0 + 5_400.0
        ));
        sync_and_check_equivalence(&ctx);
        assert_eq!(ctx.ink_groups.len(), 2);

        // Large screen change inside a short pause creates group 2.
        ctx.on_frame(Frame {
            index: 3,
            t_ms: 5_500,
            cells: vec![0.0; 16],
        });
        assert!(ctx.on_stroke(
            vec![InkPoint { x: 0.7, y: 0.7 }],
            EPOCH0 + 5_600.0,
            EPOCH0 + 5_700.0
        ));
        sync_and_check_equivalence(&ctx);
        assert_eq!(ctx.ink_groups.len(), 3);

        // Out-of-order stroke falls back cleanly to full rebuild and still matches ann::ink_groups.
        ctx.on_stroke(
            vec![InkPoint { x: 0.3, y: 0.3 }],
            EPOCH0 + 2_500.0,
            EPOCH0 + 2_600.0,
        );
        sync_and_check_equivalence(&ctx);
        assert_eq!(ctx.ink_groups.len(), 4);
    }

    #[test]
    fn incremental_on_stroke_does_not_rekeep_earlier_groups() {
        const EPOCH0: f64 = 1_000_000.0;
        let dir = ScratchDir::new("no_rekeep");
        let (capture, shared) =
            crate::adapters::screen::test_capture_for_dir(dir.0.join("candidates"));
        let mut ctx = AnnotationCtx::new(
            &dir.0,
            1_000,
            2,
            RecordingClock::new(std::time::Instant::now(), EPOCH0),
        )
        .unwrap();
        ctx.screen = Some(capture);

        let bmp = crate::adapters::image::Bitmap::new(4, 4).unwrap();
        shared.push(vec![0.0; 16], bmp.clone());
        ctx.on_frame(Frame {
            index: 0,
            t_ms: 100,
            cells: vec![0.0; 16],
        });

        assert!(ctx.on_stroke(
            vec![InkPoint { x: 0.1, y: 0.1 }],
            EPOCH0 + 200.0,
            EPOCH0 + 300.0
        ));
        assert_eq!(ctx.kept.len(), 1);

        // Clear recorded kept list to detect any redundant `keep` calls on earlier groups.
        ctx.kept.clear();

        shared.push(vec![1.0; 16], bmp);
        ctx.on_frame(Frame {
            index: 1,
            t_ms: 10_000,
            cells: vec![1.0; 16],
        });

        assert!(ctx.on_stroke(
            vec![InkPoint { x: 0.9, y: 0.9 }],
            EPOCH0 + 10_200.0,
            EPOCH0 + 10_300.0
        ));
        assert_eq!(ctx.ink_groups.len(), 2);
        // Only the new group (index 1) should trigger a `keep`, never group 0 again.
        assert_eq!(ctx.kept.len(), 1);
    }
}
