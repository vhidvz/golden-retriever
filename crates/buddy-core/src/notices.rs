//! The notice board: what he wants the person to see, and what they did about it.
//!
//! The rules are pure and live here, beside the needs and the activities they read. The host
//! builds a [`NoticeInput`] from the simulation, persists the board as one named document, and
//! words the structured cards in the interface language. Nothing here opens a window, plays a
//! sound or knows a file.

use crate::model::Activity;
use crate::needs::Needs;
use crate::workflow::WorkflowStep;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// At most this many cards are held; the newest are kept.
pub const MAX_NOTICES: usize = 9;
/// A spoken request waits this long for an answer before it is let go.
pub const PROPOSAL_LAPSE_SECS: f64 = 600.0;

const MINUTE: f64 = 60.0;
/// A need is noticed when it is past `threshold`; it is forgotten when it falls below
/// `threshold - RELEASE_MARGIN`.
const RELEASE_MARGIN: f64 = 0.12;

/// name, threshold, cooldown after "later", the state field that means it is already supplied.
const NEEDS: [(&str, f64, f64, Option<&str>); 5] = [
    ("hunger", 0.66, 20.0 * MINUTE, Some("food_out")),
    ("thirst", 0.66, 15.0 * MINUTE, Some("water_out")),
    ("boredom", 0.70, 20.0 * MINUTE, None),
    ("social", 0.72, 20.0 * MINUTE, None),
    ("fatigue", 0.78, 60.0 * MINUTE, None),
];

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
    Need,
    WelcomeBack,
    Proposal,
    Result,
    Offer,
    /// An offer to prepare a workflow draft from a watched routine (D-066).
    WorkflowOffer,
    Error,
}

/// One card, structured for an interface to word in either language.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Notice {
    pub key: String,
    pub kind: NoticeKind,
    pub created: f64,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub quiet: bool,
    pub data: Value,
}

/// What the host tells the board about the simulation this time.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct NoticeInput {
    pub needs: Needs,
    pub activity: Activity,
    pub user_here: bool,
    pub quiet: bool,
    pub food_out: bool,
    pub water_out: bool,
    #[serde(default)]
    pub welcome_back: bool,
    #[serde(default)]
    pub offer: Option<OfferInput>,
    #[serde(default)]
    pub workflow_offer: Option<WorkflowOfferInput>,
}

/// What the observations behind an offer were when it was made (D-069): how often the shape
/// or sequence was seen, on how many days, and how the person answered earlier offers. Counts
/// only, never content.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Observation {
    pub times: u32,
    pub days: u32,
    pub accepted: u32,
    pub declined: u32,
}

/// An offer to prepare a draft routine from a watched shape (D-066). The steps are semantic
/// locators; no typed text is ever carried. `evidence` is shown behind a one-tap Why (D-069).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkflowOfferInput {
    pub id: String,
    pub shape: String,
    pub steps: Vec<WorkflowStep>,
    #[serde(default)]
    pub evidence: Observation,
}

/// His own idea, waiting for the person's answer. `evidence` is shown behind a one-tap Why.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct OfferInput {
    pub id: String,
    pub habit: String,
    pub app: String,
    pub his_idea: bool,
    #[serde(default)]
    pub evidence: Observation,
}

/// A spoken request the person has not answered yet.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Proposal {
    pub skill: String,
    pub arguments: Value,
}

/// Every card and the little the rules need to remember between updates.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct NoticeBoard {
    /// Newest first.
    notices: Vec<Notice>,
    /// `key` to the time before which it is not shown again.
    cooldowns: BTreeMap<String, f64>,
    /// Offer ids the person said "never" to.
    dismissed_offers: BTreeSet<String>,
    next_id: u64,
}

fn need_value(input: &NoticeInput, name: &str) -> f64 {
    match name {
        "hunger" => input.needs.hunger,
        "thirst" => input.needs.thirst,
        "boredom" => input.needs.boredom,
        "social" => input.needs.social,
        "fatigue" => input.needs.fatigue,
        _ => 0.0,
    }
}

fn need_cooldown(name: &str) -> Option<f64> {
    NEEDS.iter().find(|(known, ..)| *known == name).map(|(_, _, cooldown, _)| *cooldown)
}

impl NoticeBoard {
    /// Adds and clears the cards this snapshot calls for. True when the board changed.
    pub fn update(&mut self, input: &NoticeInput, now: f64) -> bool {
        let mut changed = self.expire(now);

        // An offer that is no longer waiting loses its card; a dismissed one never returns.
        let waiting = input.offer.as_ref().map(|offer| format!("offer-{}", offer.id));
        let stale: Vec<String> =
            self.notices.iter().filter(|n| n.kind == NoticeKind::Offer && Some(&n.key) != waiting.as_ref()).map(|n| n.key.clone()).collect();
        for key in stale {
            changed |= self.remove(&key);
        }
        if let Some(offer) = &input.offer {
            let key = format!("offer-{}", offer.id);
            if !self.dismissed_offers.contains(&offer.id) && !self.has(&key) && input.user_here && input.activity != Activity::Sleep && !input.quiet {
                changed |= self.push(Notice {
                    key,
                    kind: NoticeKind::Offer,
                    created: now,
                    read: false,
                    quiet: false,
                    data: json!({
                        "id": offer.id,
                        "habit": offer.habit,
                        "app": offer.app,
                        "his_idea": offer.his_idea,
                        "why": offer.evidence,
                    }),
                });
            }
        }

        let waiting_draft = input.workflow_offer.as_ref().map(|offer| format!("workflow-offer-{}", offer.id));
        let stale_drafts: Vec<String> = self
            .notices
            .iter()
            .filter(|notice| notice.kind == NoticeKind::WorkflowOffer && Some(&notice.key) != waiting_draft.as_ref())
            .map(|notice| notice.key.clone())
            .collect();
        for key in stale_drafts {
            changed |= self.remove(&key);
        }
        if let Some(offer) = &input.workflow_offer {
            let key = format!("workflow-offer-{}", offer.id);
            if !self.has(&key) && input.user_here && input.activity != Activity::Sleep && !input.quiet {
                changed |= self.push(Notice {
                    key,
                    kind: NoticeKind::WorkflowOffer,
                    created: now,
                    read: false,
                    quiet: false,
                    data: json!({ "id": offer.id, "shape": offer.shape, "steps": offer.steps, "why": offer.evidence }),
                });
            }
        }

        for (name, threshold, _, supplied_by) in NEEDS {
            let key = format!("need-{name}");
            let value = need_value(input, name);
            let supplied = match supplied_by {
                Some("food_out") => input.food_out,
                Some("water_out") => input.water_out,
                _ => false,
            } || (name == "fatigue" && input.activity == Activity::Sleep);
            if value < threshold - RELEASE_MARGIN || supplied {
                changed |= self.remove(&key);
                if self.cooldowns.remove(&key).is_some() {
                    changed = true;
                }
                continue;
            }
            if value < threshold || self.has(&key) {
                continue;
            }
            if self.cooldowns.get(&key).is_some_and(|until| now < *until) {
                continue;
            }
            changed |= self.push(Notice {
                key,
                kind: NoticeKind::Need,
                created: now,
                read: false,
                quiet: input.quiet,
                data: json!({ "need": name, "value": value, "threshold": threshold }),
            });
        }

        // One calm welcome-back card, after the rest of this update: it summarizes what
        // waited while the person was away (D-065). An earlier digest card is removed and a
        // fresh one pushed at the front, so a later long absence refreshes the single card
        // (newest first, unread, a new time) instead of adding another. The digest is counted
        // after the push trimmed to MAX_NOTICES, so it never counts an evicted card.
        if input.welcome_back {
            self.notices.retain(|notice| notice.key != "welcome-back");
            changed = true;
            self.push(Notice {
                key: "welcome-back".into(),
                kind: NoticeKind::WelcomeBack,
                created: now,
                read: false,
                quiet: input.quiet,
                data: json!({}),
            });
            let data = self.digest();
            if let Some(card) = self.notices.iter_mut().find(|notice| notice.key == "welcome-back") {
                card.data = data;
            }
        }
        changed
    }

    /// Counts the cards on the board by kind: the total, and how many wait for the person's
    /// answer (needs, offers and proposals). The welcome-back card itself is not counted.
    fn digest(&self) -> Value {
        let (mut need, mut offer, mut proposal, mut result, mut error) = (0u32, 0u32, 0u32, 0u32, 0u32);
        for notice in &self.notices {
            match notice.kind {
                NoticeKind::Need => need += 1,
                NoticeKind::Offer | NoticeKind::WorkflowOffer => offer += 1,
                NoticeKind::Proposal => proposal += 1,
                NoticeKind::Result => result += 1,
                NoticeKind::Error => error += 1,
                NoticeKind::WelcomeBack => {}
            }
        }
        let total = need + offer + proposal + result + error;
        let waiting = need + offer + proposal;
        json!({ "digest": { "need": need, "offer": offer, "proposal": proposal, "result": result, "error": error, "total": total, "waiting": waiting } })
    }

    /// Drops proposals older than [`PROPOSAL_LAPSE_SECS`]. True when one went.
    pub fn expire(&mut self, now: f64) -> bool {
        let before = self.notices.len();
        self.notices.retain(|n| !(n.kind == NoticeKind::Proposal && now - n.created > PROPOSAL_LAPSE_SECS));
        self.notices.len() != before
    }

    /// Adds a proposal and answers its key.
    pub fn propose(&mut self, skill: &str, arguments: &Value, quiet: bool, now: f64) -> (String, Proposal) {
        self.next_id += 1;
        let key = format!("proposal-{}", self.next_id);
        let proposal = Proposal { skill: skill.to_string(), arguments: arguments.clone() };
        self.push(Notice {
            key: key.clone(),
            kind: NoticeKind::Proposal,
            created: now,
            read: false,
            quiet,
            data: json!({ "skill": proposal.skill, "arguments": proposal.arguments }),
        });
        (key, proposal)
    }

    pub fn proposal(&self, key: &str) -> Option<Proposal> {
        let notice = self.notice(key)?;
        (notice.kind == NoticeKind::Proposal)
            .then(|| Proposal { skill: notice.data["skill"].as_str().unwrap_or_default().to_string(), arguments: notice.data["arguments"].clone() })
    }

    /// Replaces a proposal with the result card; answers the result's key.
    pub fn resolve_proposal(&mut self, key: &str, ok: bool, code: &str, now: f64) -> Option<String> {
        let proposal = self.proposal(key)?;
        self.remove(key);
        Some(self.record_result(&proposal.skill, &proposal.arguments, ok, code, now))
    }

    /// Adds a result card for a proposal the shell claimed before running it.
    pub fn record_result(&mut self, skill: &str, arguments: &Value, ok: bool, code: &str, now: f64) -> String {
        self.next_id += 1;
        let key = format!("result-{}", self.next_id);
        self.push(Notice {
            key: key.clone(),
            kind: NoticeKind::Result,
            created: now,
            read: false,
            quiet: false,
            data: json!({ "skill": skill, "arguments": arguments, "ok": ok, "code": code }),
        });
        key
    }

    /// Adds a plain error card; the interface words the code or a generic line.
    pub fn error(&mut self, code: &str, now: f64) -> String {
        self.next_id += 1;
        let key = format!("error-{}", self.next_id);
        self.push(Notice { key: key.clone(), kind: NoticeKind::Error, created: now, read: false, quiet: false, data: json!({ "code": code }) });
        key
    }

    pub fn notice(&self, key: &str) -> Option<&Notice> {
        self.notices.iter().find(|notice| notice.key == key)
    }

    pub fn has(&self, key: &str) -> bool {
        self.notice(key).is_some()
    }

    pub fn remove(&mut self, key: &str) -> bool {
        let before = self.notices.len();
        self.notices.retain(|notice| notice.key != key);
        self.notices.len() != before
    }

    /// "Later": starts the need's cooldown and removes its card.
    pub fn later(&mut self, key: &str, now: f64) -> bool {
        let Some(notice) = self.notice(key).cloned() else { return false };
        if notice.kind == NoticeKind::Need
            && let Some(name) = notice.data["need"].as_str()
            && let Some(cooldown) = need_cooldown(name)
        {
            self.cooldowns.insert(key.to_string(), now + cooldown);
        }
        self.remove(key)
    }

    /// "Clear all": starts every need's cooldown and empties the board.
    pub fn clear(&mut self, now: f64) -> bool {
        if self.notices.is_empty() {
            return false;
        }
        for notice in &self.notices {
            if notice.kind != NoticeKind::Need {
                continue;
            }
            if let Some(name) = notice.data["need"].as_str()
                && let Some(cooldown) = need_cooldown(name)
            {
                self.cooldowns.insert(notice.key.clone(), now + cooldown);
            }
        }
        self.notices.clear();
        true
    }

    /// The person looked: every card is read. True when something changed.
    pub fn seen(&mut self) -> bool {
        let mut changed = false;
        for notice in &mut self.notices {
            if !notice.read {
                notice.read = true;
                changed = true;
            }
        }
        changed
    }

    pub fn unread(&self) -> usize {
        self.notices.iter().filter(|notice| !notice.read).count()
    }

    pub fn notices(&self) -> &[Notice] {
        &self.notices
    }

    /// An offer was answered; "never" keeps it from coming back.
    pub fn answer_offer(&mut self, id: &str, never: bool) -> bool {
        if never {
            self.dismissed_offers.insert(id.to_string());
        }
        self.remove(&format!("offer-{id}"))
    }

    fn push(&mut self, notice: Notice) -> bool {
        if self.has(&notice.key) {
            return false;
        }
        self.notices.insert(0, notice);
        self.notices.truncate(MAX_NOTICES);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input() -> NoticeInput {
        NoticeInput {
            needs: Needs::default(),
            activity: Activity::Stand,
            user_here: true,
            quiet: false,
            food_out: false,
            water_out: false,
            welcome_back: false,
            offer: None,
            workflow_offer: None,
        }
    }

    fn keys(board: &NoticeBoard) -> Vec<&str> {
        board.notices().iter().map(|n| n.key.as_str()).collect()
    }

    #[test]
    fn a_need_notice_appears_at_its_threshold_and_not_before() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.needs.hunger = 0.65;
        assert!(!board.update(&state, 0.0), "below the threshold");
        state.needs.hunger = 0.66;
        assert!(board.update(&state, 1.0));
        assert_eq!(keys(&board), ["need-hunger"]);
        assert_eq!(board.notices()[0].kind, NoticeKind::Need);
        assert_eq!(board.notices()[0].data["need"], "hunger");
        assert_eq!(board.notices()[0].data["threshold"], 0.66);
        assert_eq!(board.unread(), 1);
    }

    #[test]
    fn a_need_already_supplied_never_notices() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.needs.hunger = 0.9;
        state.food_out = true;
        assert!(!board.update(&state, 0.0), "the bowl is out");
        state.food_out = false;
        state.needs.hunger = 0.0;
        state.needs.thirst = 0.9;
        state.water_out = true;
        assert!(!board.update(&state, 1.0), "the water is out");
        state.water_out = false;
        state.needs.thirst = 0.0;
        state.needs.fatigue = 0.9;
        state.activity = Activity::Sleep;
        assert!(!board.update(&state, 2.0), "he is asleep");
    }

    #[test]
    fn later_starts_the_need_cooldown() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.needs.hunger = 0.70;
        assert!(board.update(&state, 0.0));
        assert!(board.later("need-hunger", 10.0));
        assert!(board.notices().is_empty());
        assert!(!board.update(&state, 10.0 + 19.0 * MINUTE), "still cooling");
        assert!(board.update(&state, 10.0 + 20.0 * MINUTE), "the cooldown is over");
    }

    #[test]
    fn clear_all_starts_every_cooldown() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.needs.hunger = 0.70;
        state.needs.thirst = 0.70;
        assert!(board.update(&state, 0.0));
        assert!(board.clear(5.0));
        assert!(board.notices().is_empty());
        assert!(!board.update(&state, 5.0 + 14.0 * MINUTE), "thirst still cooling");
        assert!(!board.update(&state, 5.0 + 14.5 * MINUTE), "hunger still cooling");
        assert!(board.update(&state, 5.0 + 15.0 * MINUTE), "thirst is back");
    }

    #[test]
    fn a_need_below_the_release_margin_clears_and_forgets_its_cooldown() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.needs.hunger = 0.70;
        assert!(board.update(&state, 0.0));
        assert!(board.later("need-hunger", 1.0));
        state.needs.hunger = 0.10;
        board.update(&state, 2.0);
        assert!(board.notices().is_empty(), "nothing to show");
        state.needs.hunger = 0.70;
        assert!(board.update(&state, 3.0), "a fresh rise can notify again");
    }

    #[test]
    fn at_most_nine_notices_are_kept_newest_first() {
        let mut board = NoticeBoard::default();
        for n in 0..6u64 {
            board.propose("find_files", &json!({ "query": n }), false, n as f64);
        }
        assert_eq!(board.notices().len(), 6);
        let mut state = input();
        state.needs.hunger = 0.9;
        state.needs.thirst = 0.9;
        state.needs.boredom = 0.9;
        state.needs.social = 0.9;
        state.needs.fatigue = 0.9;
        board.update(&state, 10.0);
        assert_eq!(board.notices().len(), MAX_NOTICES);
        assert_eq!(board.notices()[0].key, "need-fatigue", "newest first");
    }

    #[test]
    fn a_duplicate_key_is_not_added_twice() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.needs.hunger = 0.9;
        assert!(board.update(&state, 0.0));
        assert!(!board.update(&state, 1.0));
        assert_eq!(board.notices().len(), 1);
    }

    #[test]
    fn unread_counts_until_seen_and_round_trips_through_serde() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.needs.hunger = 0.9;
        board.update(&state, 0.0);
        assert_eq!(board.unread(), 1);
        let text = serde_json::to_string(&board).unwrap();
        let mut restored: NoticeBoard = serde_json::from_str(&text).unwrap();
        assert_eq!(restored.unread(), 1, "the badge survives a restart");
        assert!(restored.seen());
        assert_eq!(restored.unread(), 0);
        assert!(!restored.seen(), "nothing left to mark");
    }

    #[test]
    fn a_workflow_offer_card_appears_with_its_semantic_steps_and_clears_when_answered() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        let steps = vec![
            WorkflowStep::OpenApp { app: "browser".into() },
            WorkflowStep::TypeText {
                app: "browser".into(),
                frame: "Invoices".into(),
                role: "text".into(),
                name: "Reference".into(),
                text: String::new(),
            },
        ];
        state.workflow_offer = Some(WorkflowOfferInput { id: "42".into(), shape: "shape-1".into(), steps: steps.clone(), ..Default::default() });
        assert!(board.update(&state, 1.0));
        assert_eq!(keys(&board), ["workflow-offer-42"]);
        let card = &board.notices()[0];
        assert_eq!(card.kind, NoticeKind::WorkflowOffer);
        assert_eq!(card.data["shape"], "shape-1");
        assert_eq!(card.data["steps"], json!(steps));
        // Quiet, away or asleep keeps the card off the board.
        state.workflow_offer = Some(WorkflowOfferInput { id: "43".into(), shape: "shape-2".into(), steps, ..Default::default() });
        state.quiet = true;
        assert!(board.update(&state, 2.0));
        assert!(board.notices().is_empty(), "the stale offer card left and quiet holds the new one");
        state.quiet = false;
        state.workflow_offer = None;
        assert!(!board.update(&state, 3.0), "nothing left to change");
        assert!(board.notices().is_empty());
    }

    #[test]
    fn welcome_back_keeps_one_card_and_a_new_return_refreshes_it() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.welcome_back = true;
        assert!(board.update(&state, 0.0));
        assert_eq!(keys(&board), ["welcome-back"]);
        assert!(board.update(&state, 1.0));
        assert_eq!(keys(&board), ["welcome-back"], "the same flag never adds a second card");
        let card = &board.notices()[0];
        assert_eq!(card.created, 1.0, "the refreshed card carries the new return's time");
        assert!(!card.read);
    }

    #[test]
    fn a_real_long_absence_digest_counts_only_what_survived() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        // Before leaving: a pending proposal, an offer and a need.
        board.propose("find_files", &json!({ "query": "tax" }), false, 0.0);
        board.record_result("make_note", &json!({ "text": "x" }), true, "noted", 0.0);
        state.offer = Some(OfferInput { id: "7".into(), habit: "a > b".into(), app: "b".into(), his_idea: true, ..Default::default() });
        state.needs.hunger = 0.9;
        board.update(&state, 0.0);
        assert_eq!(board.notices().len(), 4, "proposal, result, offer and need");

        // Away for half an hour: the proposal lapses after ten minutes, the offer card goes
        // when it is no longer waiting, and a second need crosses its threshold meanwhile.
        state.user_here = false;
        state.offer = None;
        state.needs.thirst = 0.9;
        board.update(&state, 1_800.0);
        state.user_here = true;
        state.welcome_back = true;
        board.update(&state, 1_801.0);

        let welcome = board.notices().iter().find(|notice| notice.key == "welcome-back").expect("the digest card");
        let digest = &welcome.data["digest"];
        assert_eq!(digest["need"], 2, "both care notes survived the absence");
        assert_eq!(digest["result"], 1);
        assert_eq!(digest["offer"], 0, "a ninety-second offer does not survive half an hour");
        assert_eq!(digest["proposal"], 0, "a ten-minute request does not survive half an hour");
        assert_eq!(digest["total"], 3);
        assert_eq!(digest["waiting"], 2, "only the two care notes wait for the person");
        assert_eq!(keys(&board), ["welcome-back", "need-thirst", "need-hunger", "result-2"]);
    }

    #[test]
    fn the_digest_counts_only_the_cards_that_survive_the_nine_card_cap() {
        let mut board = NoticeBoard::default();
        for index in 0..MAX_NOTICES {
            board.record_result("find_files", &json!({ "query": index }), true, "ok", index as f64);
        }
        assert_eq!(board.notices().len(), MAX_NOTICES);
        let mut state = input();
        state.welcome_back = true;
        assert!(board.update(&state, 100.0));
        assert_eq!(board.notices().len(), MAX_NOTICES);
        assert_eq!(board.notices()[0].key, "welcome-back", "the digest is newest first");
        let digest = &board.notices()[0].data["digest"];
        assert_eq!(digest["result"], 8, "one of the nine was evicted to make room and is not counted");
        assert_eq!(digest["total"], 8);
    }

    #[test]
    fn the_welcome_back_card_summarizes_what_waited_by_kind() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.needs.hunger = 0.9;
        state.offer = Some(OfferInput { id: "7".into(), habit: "a > b".into(), app: "b".into(), his_idea: true, ..Default::default() });
        board.propose("find_files", &json!({ "query": "tax" }), false, 0.0);
        board.record_result("make_note", &json!({ "text": "x" }), true, "noted", 0.0);
        board.error("microphone_unavailable", 0.0);
        board.update(&state, 0.5);

        state.welcome_back = true;
        assert!(board.update(&state, 1.0));
        let welcome = board.notices().iter().find(|notice| notice.key == "welcome-back").expect("the digest card");
        assert_eq!(welcome.kind, NoticeKind::WelcomeBack);
        let digest = &welcome.data["digest"];
        assert_eq!(digest["need"], 1);
        assert_eq!(digest["offer"], 1);
        assert_eq!(digest["proposal"], 1);
        assert_eq!(digest["result"], 1);
        assert_eq!(digest["error"], 1);
        assert_eq!(digest["total"], 5);
        assert_eq!(digest["waiting"], 3, "needs, offers and proposals wait for the person; results and errors do not");
        assert_eq!(board.notices().iter().filter(|notice| notice.kind == NoticeKind::WelcomeBack).count(), 1, "one calm card");
    }

    #[test]
    fn a_later_return_refreshes_the_one_digest_card_at_the_front() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.welcome_back = true;
        board.update(&state, 0.0);
        let first = board.notices().iter().find(|notice| notice.key == "welcome-back").unwrap().clone();
        assert_eq!(first.data["digest"]["total"], 0);

        state.welcome_back = false;
        state.needs.hunger = 0.9;
        board.update(&state, 5.0);
        assert_eq!(keys(&board), ["need-hunger", "welcome-back"], "the older card sat behind the new one");
        assert!(board.seen(), "the person read the cards");
        state.welcome_back = true;
        assert!(board.update(&state, 10.0), "the new return refreshes the card");
        let cards: Vec<_> = board.notices().iter().filter(|notice| notice.kind == NoticeKind::WelcomeBack).collect();
        assert_eq!(cards.len(), 1, "still one welcome-back card");
        assert_eq!(keys(&board)[0], "welcome-back", "the refreshed card is newest first");
        assert_eq!(cards[0].created, 10.0);
        assert!(!cards[0].read, "it reads unread again for the new return");
        assert_eq!(cards[0].data["digest"]["need"], 1);
        assert_eq!(cards[0].data["digest"]["waiting"], 1);
    }

    #[test]
    fn an_offer_waits_for_presence_awake_and_not_quiet() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.offer = Some(OfferInput {
            id: "7".into(),
            habit: "terminal > editor > browser".into(),
            app: "browser".into(),
            his_idea: true,
            ..Default::default()
        });
        state.quiet = true;
        assert!(!board.update(&state, 0.0), "quiet");
        state.quiet = false;
        state.activity = Activity::Sleep;
        assert!(!board.update(&state, 1.0), "asleep");
        state.activity = Activity::Stand;
        state.user_here = false;
        assert!(!board.update(&state, 2.0), "away");
        state.user_here = true;
        assert!(board.update(&state, 3.0));
        assert_eq!(keys(&board), ["offer-7"]);
        assert_eq!(board.notices()[0].data["his_idea"], true);
    }

    #[test]
    fn a_dismissed_offer_never_reopens() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.offer = Some(OfferInput { id: "7".into(), habit: "a > b".into(), app: "b".into(), his_idea: false, ..Default::default() });
        board.update(&state, 0.0);
        assert!(board.answer_offer("7", true));
        assert!(board.notices().is_empty());
        assert!(!board.update(&state, 1.0), "never means never");
        let mut restored: NoticeBoard = serde_json::from_str(&serde_json::to_string(&board).unwrap()).unwrap();
        assert!(!restored.update(&state, 2.0), "and it stays dismissed after a restart");
    }

    #[test]
    fn a_proposal_lapses_after_ten_minutes() {
        let mut board = NoticeBoard::default();
        board.propose("find_files", &json!({ "query": "tax" }), false, 0.0);
        assert!(!board.update(&input(), 599.0));
        assert!(board.update(&input(), 601.0));
        assert!(board.notices().is_empty());
    }

    #[test]
    fn a_proposal_becomes_a_result_card() {
        let mut board = NoticeBoard::default();
        let (key, _) = board.propose("find_files", &json!({ "query": "tax" }), false, 0.0);
        let result = board.resolve_proposal(&key, true, "found", 5.0).expect("a result card");
        assert!(board.proposal(&key).is_none(), "the proposal is gone");
        let card = board.notice(&result).unwrap();
        assert_eq!(card.kind, NoticeKind::Result);
        assert_eq!(card.data["skill"], "find_files");
        assert_eq!(card.data["ok"], true);
        assert_eq!(card.data["code"], "found");
    }

    #[test]
    fn an_error_card_is_plain_and_dismissable() {
        let mut board = NoticeBoard::default();
        let key = board.error("", 0.0);
        let card = board.notice(&key).unwrap();
        assert_eq!(card.kind, NoticeKind::Error);
        assert_eq!(card.data["code"], "");
        assert!(board.remove(&key));
    }

    #[test]
    fn quiet_mode_records_and_marks_the_card() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        state.quiet = true;
        state.needs.hunger = 0.9;
        assert!(board.update(&state, 0.0));
        assert!(board.notices()[0].quiet);
        assert_eq!(board.notices()[0].kind, NoticeKind::Need);
    }
    #[test]
    fn offer_cards_carry_the_counts_behind_them_for_a_one_tap_why() {
        let mut board = NoticeBoard::default();
        let mut state = input();
        let evidence = Observation { times: 6, days: 3, accepted: 2, declined: 1 };
        state.offer = Some(OfferInput { id: "7".into(), habit: "a > b > c".into(), app: "c".into(), his_idea: true, evidence });
        let steps = vec![WorkflowStep::OpenApp { app: "browser".into() }, WorkflowStep::OpenApp { app: "editor".into() }];
        state.workflow_offer = Some(WorkflowOfferInput {
            id: "8".into(),
            shape: "shape-1".into(),
            steps,
            evidence: Observation { times: 5, days: 2, accepted: 1, declined: 0 },
        });
        assert!(board.update(&state, 1.0));
        let offer = board.notices().iter().find(|notice| notice.kind == NoticeKind::Offer).unwrap();
        assert_eq!(offer.data["why"]["times"], 6);
        assert_eq!(offer.data["why"]["days"], 3);
        assert_eq!(offer.data["why"]["accepted"], 2);
        assert_eq!(offer.data["why"]["declined"], 1);
        let routine = board.notices().iter().find(|notice| notice.kind == NoticeKind::WorkflowOffer).unwrap();
        assert_eq!(routine.data["why"]["times"], 5);
        assert_eq!(routine.data["why"]["days"], 2);
    }
}
