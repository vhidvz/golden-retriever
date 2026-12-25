use serde::{Deserialize, Serialize};

pub const SECS_PER_DAY: f64 = 86_400.0;

/// What never changes about Buddy once he is born.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Identity {
    pub name: String,
    /// Unix seconds. Chronological age is always derived from this, so time
    /// spent with the computer off still ages him.
    pub born_at: i64,
}

/// Accumulated experience, kept apart from chronological age: a month with the
/// computer off makes him a month older but adds nothing here.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Life {
    /// Seconds he has actually been running and simulated.
    pub awake_secs: f64,
    pub sessions: u64,
    /// Unix seconds of the last simulated moment.
    pub last_seen: i64,
    pub pets: u64,
    /// Times the user called him by name, for a dog whose name becomes more familiar.
    #[serde(default)]
    pub name_calls: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Real-world days from birth to full size. Changing it re-times growth
    /// without resetting anything.
    pub adult_days: f64,
    /// Standing height of the adult dog on screen, in pixels.
    pub size_px: f64,
    /// Hidden until this Unix time; `i64::MAX` means until shown again.
    pub hidden_until: Option<i64>,
    /// The user sent him to sleep; he stays asleep until woken.
    pub asleep_by_user: bool,
    /// Suspends every perception source. Nothing observes anything while set.
    pub privacy_mode: bool,
    /// No sounds and no asking for attention.
    pub quiet: bool,
    /// What he is allowed to perceive.
    pub senses: crate::perception::Senses,
    /// Stay visible over fullscreen applications instead of stepping aside.
    pub stay_in_fullscreen: bool,
    /// The local model used to make sense of images.
    pub vision_model: String,
    /// The local model used to understand what is said when his own vocabulary is not enough.
    pub language_model: String,
    /// The local model used to hear speech and sound.
    pub audio_model: String,
    /// Hours his night is shifted later, for a user who works late.
    pub night_shift_hours: f64,
    /// When his pictures with a real coat may be drawn: "away" (only while the user is
    /// away), "always", or "off".
    pub pictures: String,
    /// Draw him on the desktop: create and show the overlay window at launch (D-039). Off
    /// unless the person turns it back on; the panel and his life in it are unaffected.
    pub show_desktop_dog: bool,
    /// Which monitor he lives on: empty means the primary screen, otherwise the stable screen
    /// id the overlay builds (its name, or its work-area geometry when the platform has none).
    #[serde(default)]
    pub dog_monitor: String,
    /// The person's permission for synthetic mouse/keyboard input and the desktop agent
    /// (D-042). Off until they turn it on; privacy mode overrides it.
    #[serde(default)]
    pub desktop_control: bool,
    /// A voice session: microphone utterances go straight to the desktop agent.
    #[serde(default)]
    pub desktop_listen: bool,
    /// Camera frames may be sent to the vision model while the camera sense is on.
    #[serde(default)]
    pub camera_vision: bool,
    /// Which route serves the vision model: "local" (the free runtime) or "remote" (the
    /// configured model gateway).
    #[serde(default = "default_vision_route")]
    pub vision_route: String,
}

fn default_vision_route() -> String {
    "local".into()
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            adult_days: 365.0,
            size_px: 420.0,
            hidden_until: None,
            asleep_by_user: false,
            privacy_mode: false,
            quiet: false,
            senses: Default::default(),
            stay_in_fullscreen: false,
            vision_model: "gemma4:e4b".into(),
            language_model: "gemma4:e4b".into(),
            audio_model: "gemma4:e4b".into(),
            night_shift_hours: 0.0,
            pictures: "away".into(),
            show_desktop_dog: true,
            dog_monitor: String::new(),
            desktop_control: false,
            desktop_listen: false,
            camera_vision: false,
            vision_route: default_vision_route(),
        }
    }
}

/// Where he was last standing, as a fraction of the walkable width so it
/// survives a change of monitor or resolution.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Body {
    pub x_frac: f64,
    /// +1 facing right, -1 facing left.
    pub facing: i8,
}

impl Default for Body {
    fn default() -> Self {
        Self { x_frac: 0.7, facing: -1 }
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum Activity {
    Stand,
    Walk,
    Sit,
    Lie,
    Sleep,
    Stretch,
    Yawn,
    Scratch,
    Groom,
    Shake,
    Sniff,
    Zoomies,
    TailChase,
    PlayBow,
    Roll,
    Greet,
    SeekAttention,
    Eat,
    Drink,
    /// "I noticed what you're doing — let me help!" Only ever started by an offer.
    Invite,
}

/// How demanding an activity is; drives how needs change while he does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Asleep,
    Resting,
    Standing,
    Moving,
    Playing,
}

impl Activity {
    pub const ALL: [Activity; 20] = [
        Activity::Stand,
        Activity::Walk,
        Activity::Sit,
        Activity::Lie,
        Activity::Sleep,
        Activity::Stretch,
        Activity::Yawn,
        Activity::Scratch,
        Activity::Groom,
        Activity::Shake,
        Activity::Sniff,
        Activity::Zoomies,
        Activity::TailChase,
        Activity::PlayBow,
        Activity::Roll,
        Activity::Greet,
        Activity::SeekAttention,
        Activity::Eat,
        Activity::Drink,
        Activity::Invite,
    ];

    pub fn effort(self) -> Effort {
        match self {
            Activity::Sleep => Effort::Asleep,
            Activity::Sit | Activity::Lie | Activity::Yawn | Activity::Groom | Activity::Scratch | Activity::SeekAttention => Effort::Resting,
            Activity::Stand | Activity::Stretch | Activity::Shake | Activity::Eat | Activity::Drink => Effort::Standing,
            Activity::Walk | Activity::Sniff => Effort::Moving,
            Activity::Zoomies | Activity::TailChase | Activity::PlayBow | Activity::Roll | Activity::Greet | Activity::Invite => Effort::Playing,
        }
    }

    /// The name used on the wire and in the behaviour log.
    pub fn name(self) -> String {
        serde_json::to_value(self).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default()
    }
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    Puppy,
    Adolescent,
    YoungAdult,
    Mature,
}

/// Fraction of the way to adulthood, unclamped (1.0 = `adult_days` old).
pub fn maturity(age_secs: f64, adult_days: f64) -> f64 {
    (age_secs / SECS_PER_DAY / adult_days.max(1.0)).max(0.0)
}

pub fn stage(maturity: f64) -> Stage {
    match maturity {
        m if m < 0.25 => Stage::Puppy,
        m if m < 0.60 => Stage::Adolescent,
        // Fully grown at 1.0; the slower, sleepier years start well after that.
        m if m < 2.50 => Stage::YoungAdult,
        _ => Stage::Mature,
    }
}

/// Body growth in 0..=1. Dogs gain most of their size early, so this eases out
/// rather than tracking age linearly.
pub fn growth(maturity: f64) -> f64 {
    let m = maturity.clamp(0.0, 1.0);
    1.0 - (1.0 - m) * (1.0 - m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stages_follow_the_configured_timeline() {
        let day = SECS_PER_DAY;
        assert_eq!(stage(maturity(0.0, 365.0)), Stage::Puppy);
        assert_eq!(stage(maturity(100.0 * day, 365.0)), Stage::Adolescent);
        assert_eq!(stage(maturity(300.0 * day, 365.0)), Stage::YoungAdult);
        assert_eq!(stage(maturity(400.0 * day, 365.0)), Stage::YoungAdult);
        assert_eq!(stage(maturity(1000.0 * day, 365.0)), Stage::Mature);
        // A faster timeline reaches the same stage sooner, with no reset.
        assert_eq!(stage(maturity(100.0 * day, 30.0)), Stage::Mature);
    }

    #[test]
    fn growth_is_front_loaded_and_bounded() {
        assert_eq!(growth(0.0), 0.0);
        assert!(growth(0.5) > 0.7);
        assert_eq!(growth(1.0), 1.0);
        assert_eq!(growth(5.0), 1.0);
    }

    // D-046: the new CC0 body is shown on the desktop by default; an older settings record
    // without the key reads as shown, and an explicit false still hides him.
    #[test]
    fn the_desktop_dog_is_visible_by_default_and_can_be_hidden() {
        assert!(Settings::default().show_desktop_dog);
        let old: Settings = serde_json::from_value(serde_json::json!({ "adult_days": 300.0 })).unwrap();
        assert!(old.show_desktop_dog);
        assert_eq!(old.adult_days, 300.0, "the rest of the record is kept");
        let off: Settings = serde_json::from_value(serde_json::json!({ "show_desktop_dog": false })).unwrap();
        assert!(!off.show_desktop_dog, "the setting is parsed, not only defaulted");
    }

    // Roadmap "a choice of monitor": primary by default, an older record reads as primary,
    // and an explicit choice survives reload.
    #[test]
    fn the_desktop_dog_monitor_defaults_to_primary_and_saves_a_choice() {
        assert_eq!(Settings::default().dog_monitor, "");
        let old: Settings = serde_json::from_value(serde_json::json!({ "adult_days": 300.0 })).unwrap();
        assert_eq!(old.dog_monitor, "");
        let chosen: Settings = serde_json::from_value(serde_json::json!({ "dog_monitor": "name:HDMI-1" })).unwrap();
        assert_eq!(chosen.dog_monitor, "name:HDMI-1");
    }

    // D-042: desktop control, listening and camera vision are off by default; an older
    // settings record reads them as off and the vision route as local.
    #[test]
    fn desktop_settings_default_off_and_older_records_migrate_to_off() {
        let d = Settings::default();
        assert!(!d.desktop_control && !d.desktop_listen && !d.camera_vision);
        assert_eq!(d.vision_route, "local");
        let old: Settings = serde_json::from_value(serde_json::json!({ "adult_days": 300.0 })).unwrap();
        assert!(!old.desktop_control && !old.desktop_listen && !old.camera_vision);
        assert_eq!(old.vision_route, "local");
        assert_eq!(old.adult_days, 300.0);
        let on: Settings = serde_json::from_value(serde_json::json!({
            "desktop_control": true, "desktop_listen": true, "camera_vision": true, "vision_route": "remote"
        }))
        .unwrap();
        assert!(on.desktop_control && on.desktop_listen && on.camera_vision);
        assert_eq!(on.vision_route, "remote");
    }
}
