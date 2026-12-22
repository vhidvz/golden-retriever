//! The notebook he keeps about the person from his nightly reflection (D-063).
//!
//! Notes are short plain sentences about the person, produced from the day's structured
//! record by a local model. Each carries the evidence it came from and a confidence word;
//! they are deduplicated, reinforced when seen again, editable and forgettable, and expire
//! when not reinforced for a month. Nothing here touches a model, the network or a sense.

use serde::{Deserialize, Serialize};

/// Longest note text and evidence kept, in characters.
pub const NOTE_MAX_CHARS: usize = 240;
pub const EVIDENCE_MAX_CHARS: usize = 240;
/// Most notes kept at once; the least recently reinforced is evicted first.
pub const NOTES_MAX: usize = 30;
/// Most new notes one reflection may add; an existing note may still be reinforced.
pub const NEW_NOTES_PER_RUN: usize = 5;
/// A note not reinforced for this long expires.
pub const NOTE_TTL_SECS: f64 = 30.0 * 86_400.0;

/// One note about the person, as the About page shows it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Note {
    pub id: u64,
    pub text: String,
    /// The events or facts the note came from, in one short sentence.
    pub evidence: String,
    /// "low", "medium" or "high".
    pub confidence: String,
    pub created_at: f64,
    /// When it was last written or reinforced.
    pub updated_at: f64,
    /// How many reflections have written or reinforced it.
    pub seen: u32,
}

/// One candidate note, as parsed from the local model's answer before it is validated.
#[derive(Clone, Debug, PartialEq)]
pub struct NoteProposal {
    pub text: String,
    pub evidence: String,
    pub confidence: String,
    /// The exact text of an existing note this one replaces (a contradiction resolved by
    /// recency), if any.
    pub replaces: Option<String>,
}

/// The reflection state: whether the nightly run is on, the chosen local model and the notes.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Reflection {
    /// The nightly reflection runs only when the person turns it on.
    pub enabled: bool,
    /// The local model the person chose; `None` uses the configured default when available.
    pub model: Option<String>,
    pub notes: Vec<Note>,
    pub last_run_at: Option<f64>,
    /// How many notes the last run added (0 when it only reinforced or found nothing).
    pub last_run_added: Option<u32>,
}

/// Collapses whitespace and control characters to single spaces and caps the length.
fn clean_line(text: &str, max_chars: usize) -> String {
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if joined.chars().count() <= max_chars {
        return joined;
    }
    let mut out: String = joined.chars().take(max_chars).collect();
    out = out.trim_end().to_string();
    out
}

/// A comparison key: case-folded, Arabic/Persian letter forms unified, punctuation dropped
/// and whitespace collapsed. Two notes with the same key are the same note.
fn normalise_text(text: &str) -> String {
    let mut out = String::new();
    let mut pending_space = false;
    for ch in text.to_lowercase().chars() {
        // The zero-width non-joiner is part of Persian spelling, not a word break.
        if ch == '\u{200c}' {
            continue;
        }
        let ch = match ch {
            'ي' | 'ى' => 'ی',
            'ك' => 'ک',
            'ة' => 'ه',
            _ => ch,
        };
        if ch.is_alphanumeric() {
            if pending_space && !out.is_empty() {
                out.push(' ');
            }
            pending_space = false;
            out.push(ch);
        } else {
            pending_space = true;
        }
    }
    out
}

fn normalise_confidence(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "high" => "high".into(),
        "medium" => "medium".into(),
        _ => "low".into(),
    }
}

impl Reflection {
    pub fn set_enabled(&mut self, on: bool) {
        self.enabled = on;
    }

    pub fn set_model(&mut self, model: Option<String>) {
        self.model = model.map(|name| name.trim().to_string()).filter(|name| !name.is_empty());
    }

    /// Removes notes not reinforced for [`NOTE_TTL_SECS`]. Returns how many expired.
    pub fn expire(&mut self, now: f64) -> usize {
        let before = self.notes.len();
        self.notes.retain(|note| now - note.updated_at <= NOTE_TTL_SECS);
        before - self.notes.len()
    }

    /// Forgets one note. True when there was one.
    pub fn forget(&mut self, id: u64) -> bool {
        let before = self.notes.len();
        self.notes.retain(|note| note.id != id);
        self.notes.len() != before
    }

    /// Changes a note's text. Empty text is refused. True when the note was found and changed.
    pub fn edit(&mut self, id: u64, text: &str, now: f64) -> bool {
        let clean = clean_line(text, NOTE_MAX_CHARS);
        if clean.is_empty() {
            return false;
        }
        let Some(note) = self.notes.iter_mut().find(|note| note.id == id) else { return false };
        note.text = clean;
        note.updated_at = now;
        true
    }

    /// Applies one reflection's proposals: reinforces notes the model wrote again, applies
    /// replacements by recency, adds at most [`NEW_NOTES_PER_RUN`] new notes and keeps at
    /// most [`NOTES_MAX`] by evicting the least recently reinforced. Returns how many new
    /// notes were added.
    pub fn apply(&mut self, proposals: Vec<NoteProposal>, now: f64) -> u32 {
        self.expire(now);
        let mut added = 0;
        for proposal in proposals {
            let text = clean_line(&proposal.text, NOTE_MAX_CHARS);
            let evidence = clean_line(&proposal.evidence, EVIDENCE_MAX_CHARS);
            // A note with no text or no evidence is not a note; it is dropped, never guessed.
            if text.is_empty() || evidence.is_empty() {
                continue;
            }
            let confidence = normalise_confidence(&proposal.confidence);
            if let Some(old_key) = proposal.replaces.as_deref().map(normalise_text).filter(|key| !key.is_empty())
                && let Some(note) = self.notes.iter_mut().find(|note| normalise_text(&note.text) == old_key)
            {
                note.text = text;
                note.evidence = evidence;
                note.confidence = confidence;
                note.updated_at = now;
                note.seen += 1;
                continue;
            }
            let key = normalise_text(&text);
            if key.is_empty() {
                continue;
            }
            if let Some(note) = self.notes.iter_mut().find(|note| normalise_text(&note.text) == key) {
                note.evidence = evidence;
                note.confidence = confidence;
                note.updated_at = now;
                note.seen += 1;
                continue;
            }
            if added >= NEW_NOTES_PER_RUN as u32 {
                continue;
            }
            while self.notes.len() >= NOTES_MAX {
                let evict = self
                    .notes
                    .iter()
                    .enumerate()
                    .min_by(|a, b| a.1.updated_at.total_cmp(&b.1.updated_at).then(a.1.seen.cmp(&b.1.seen)).then(a.1.id.cmp(&b.1.id)))
                    .map(|(index, _)| index);
                let Some(index) = evict else { break };
                self.notes.remove(index);
            }
            let id = self.notes.iter().map(|note| note.id).max().unwrap_or(0) + 1;
            self.notes.push(Note { id, text, evidence, confidence, created_at: now, updated_at: now, seen: 1 });
            added += 1;
        }
        added
    }

    /// The notes, after expiring stale ones, most recently reinforced first.
    pub fn visible(&mut self, now: f64) -> Vec<Note> {
        self.expire(now);
        let mut list = self.notes.clone();
        list.sort_by(|a, b| b.updated_at.total_cmp(&a.updated_at).then(b.id.cmp(&a.id)));
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proposal(text: &str, evidence: &str, confidence: &str) -> NoteProposal {
        NoteProposal { text: text.into(), evidence: evidence.into(), confidence: confidence.into(), replaces: None }
    }

    #[test]
    fn a_reflection_adds_clean_validated_notes() {
        let mut reflection = Reflection::default();
        let added = reflection.apply(
            vec![
                proposal("  You usually open the calendar first.  ", "You opened it at 9:00 on three days.", "high"),
                proposal("", "no text", "low"),
                proposal("no evidence", "  ", "medium"),
                proposal("x".repeat(500).as_str(), "long one", "weird"),
            ],
            1_000.0,
        );
        assert_eq!(added, 2, "empty text, empty evidence: dropped");
        let notes = reflection.visible(1_000.0);
        assert_eq!(notes.len(), 2);
        let calendar = notes.iter().find(|note| note.text.starts_with("You usually open")).unwrap();
        assert_eq!(calendar.text, "You usually open the calendar first.");
        assert_eq!(calendar.evidence, "You opened it at 9:00 on three days.");
        assert_eq!(calendar.confidence, "high");
        assert_eq!(calendar.seen, 1);
        let long = notes.iter().find(|note| note.text.starts_with('x')).unwrap();
        assert_eq!(long.text.chars().count(), NOTE_MAX_CHARS, "capped");
        assert_eq!(long.confidence, "low", "an unknown confidence word reads as low");
    }

    #[test]
    fn repeating_a_note_reinforces_it_instead_of_duplicating_it() {
        let mut reflection = Reflection::default();
        reflection.apply(vec![proposal("You work late on Thursdays.", "Three Thursday sessions.", "medium")], 100.0);
        let added = reflection.apply(
            vec![
                // Same note with different case and punctuation.
                proposal("  you work late on thursdays!  ", "Four Thursday sessions.", "high"),
                // Persian letter-form differences are the same note too.
                proposal("صبح‌ها ایمیل را اول باز می‌کنی", "سه روز.", "medium"),
            ],
            200.0,
        );
        assert_eq!(added, 1, "only the Persian note is new");
        let added_again = reflection.apply(vec![proposal("صبحها ایمیل را اول باز میکنی", "چهار روز.", "high")], 300.0);
        assert_eq!(added_again, 0, "the Persian variant matched the same note");
        let notes = reflection.visible(300.0);
        assert_eq!(notes.len(), 2);
        let work = notes.iter().find(|note| note.text.contains("late on")).unwrap();
        assert_eq!(work.seen, 2);
        assert_eq!(work.updated_at, 200.0, "reinforced, so its clock moves");
        assert_eq!(work.evidence, "Four Thursday sessions.", "the fresh evidence is kept");
        assert_eq!(work.confidence, "high");
        let persian = notes.iter().find(|note| note.text.contains("ایمیل")).unwrap();
        assert_eq!(persian.seen, 2);
        assert_eq!(persian.updated_at, 300.0);
    }

    #[test]
    fn a_replacement_resolves_a_contradiction_by_recency() {
        let mut reflection = Reflection::default();
        reflection.apply(vec![proposal("You decline the report offer.", "Declined twice.", "medium")], 100.0);
        let mut replace = proposal("You now accept the report offer.", "Accepted three times this week.", "high");
        replace.replaces = Some("You decline the report offer.".into());
        let added = reflection.apply(vec![replace], 200.0);
        assert_eq!(added, 0, "the existing note was replaced, not duplicated");
        let notes = reflection.visible(200.0);
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].text, "You now accept the report offer.");
        assert_eq!(notes[0].seen, 2);
        assert_eq!(notes[0].created_at, 100.0);
        assert_eq!(notes[0].updated_at, 200.0);
        assert_eq!(notes[0].confidence, "high");
    }

    #[test]
    fn one_run_adds_at_most_five_new_notes_and_the_oldest_decay_out() {
        let mut reflection = Reflection::default();
        let many: Vec<NoteProposal> = (0..8).map(|i| proposal(&format!("Note number {i}."), "fact", "low")).collect();
        assert_eq!(reflection.apply(many, 100.0), NEW_NOTES_PER_RUN as u32);
        assert_eq!(reflection.notes.len(), NEW_NOTES_PER_RUN);
        // Fill to the cap with later notes; the least recently reinforced is evicted.
        for i in 0..(NOTES_MAX + 3) {
            reflection.apply(vec![proposal(&format!("Filler note {i}."), "fact", "low")], 200.0 + i as f64);
        }
        assert_eq!(reflection.notes.len(), NOTES_MAX);
        assert!(!reflection.notes.iter().any(|note| note.text == "Note number 0."), "the oldest was evicted");
    }

    #[test]
    fn notes_expire_when_not_reinforced_for_a_month() {
        let mut reflection = Reflection::default();
        reflection.apply(vec![proposal("Kept note.", "fact", "medium")], 1_000.0);
        reflection.apply(vec![proposal("Dropped note.", "fact", "low")], 1_000.0);
        // Reinforce the kept note after 20 days; the other is left alone.
        let kept = reflection.notes.iter().find(|note| note.text == "Kept note.").unwrap();
        let kept_id = kept.id;
        reflection.edit(kept_id, "Kept note.", 1_000.0 + 20.0 * 86_400.0);
        let after_month = 1_000.0 + 31.0 * 86_400.0;
        assert_eq!(reflection.expire(after_month), 1, "the unreinforced note expired");
        assert_eq!(reflection.notes.len(), 1);
        assert_eq!(reflection.notes[0].id, kept_id, "the reinforced note is still fresh");
        let later = 1_000.0 + 51.0 * 86_400.0;
        assert_eq!(reflection.expire(later), 1, "left alone for a month more, the kept note expires too");
        assert!(reflection.notes.is_empty());
    }

    #[test]
    fn notes_can_be_edited_and_forgotten_and_edit_refuses_empty_text() {
        let mut reflection = Reflection::default();
        reflection.apply(vec![proposal("A note.", "fact", "medium")], 100.0);
        let id = reflection.notes[0].id;
        assert!(reflection.edit(id, "  My own words about me.  ", 200.0));
        assert_eq!(reflection.notes[0].text, "My own words about me.");
        assert_eq!(reflection.notes[0].updated_at, 200.0);
        assert!(!reflection.edit(id, "   ", 300.0), "empty text is refused");
        assert_eq!(reflection.notes[0].text, "My own words about me.");
        assert!(!reflection.edit(999, "Something.", 300.0), "an unknown id is refused");
        assert!(reflection.forget(id));
        assert!(!reflection.forget(id), "nothing left to forget");
        assert!(reflection.notes.is_empty());
    }

    #[test]
    fn enabled_model_and_notes_survive_being_saved() {
        let mut reflection = Reflection::default();
        reflection.set_enabled(true);
        reflection.set_model(Some("  gemma4:e4b ".into()));
        reflection.apply(vec![proposal("A note.", "fact", "medium")], 100.0);
        let restored: Reflection = serde_json::from_str(&serde_json::to_string(&reflection).unwrap()).unwrap();
        assert_eq!(restored, reflection);
        assert!(restored.enabled);
        assert_eq!(restored.model.as_deref(), Some("gemma4:e4b"));
        let mut empty = Reflection::default();
        empty.set_model(Some("   ".into()));
        assert_eq!(empty.model, None);
    }
}
