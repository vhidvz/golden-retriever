//! The local interpreter role (FR-AI-7): a model reads an utterance his own vocabulary could
//! not place and may answer conversationally or choose one built-in trick or skill with its
//! arguments. The answer is always validated here; a skill still goes through the normal
//! permission rules (deny, ask as a proposal card, or allow), and an unknown or incomplete
//! choice is never executed. The model never answers for his body or voice.

use buddy_core::language::TRICKS;
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// The skills the interpreter may choose (`replay_workflow` has its own approval host and is
/// not chosen by this route; helpers are passed separately below). Each entry carries the
/// argument names the skill needs and a line for the prompt.
const SKILLS: [(&str, &[&str], &str); 7] = [
    ("find_files", &["query"], "search the person's allowed folders for files by words in the name"),
    ("read_file", &["path"], "read a text file inside the allowed folders"),
    ("open_app", &["name"], "open an installed application by name"),
    ("open_file", &["path"], "open a file or folder inside the allowed folders"),
    ("make_note", &["text"], "append a dated line to his notes"),
    ("move_file", &["from", "to"], "move or rename a file inside the allowed folders"),
    ("run_command", &["command"], "run a shell command the person explicitly asked for"),
];

/// One valid owner-written helper offered to the interpreter. It is only ever proposed; the
/// helper host still needs the person's explicit approval of the argv preview.
#[derive(Clone, Debug, PartialEq)]
pub struct HelperInfo {
    pub name: String,
    pub description: String,
    pub arguments: Vec<String>,
}

/// What the interpreter decided. `Reply` is ordinary conversation; it is shown in the panel
/// and never acts on the computer.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Cue { trick: String },
    Skill { skill: String, arguments: Value },
    Helper { helper: String, arguments: BTreeMap<String, String> },
    Reply(String),
}

fn skill_args(name: &str) -> Option<&'static [&'static str]> {
    SKILLS.iter().find(|(skill, _, _)| *skill == name).map(|(_, args, _)| *args)
}

/// Builds the interpreter's prompt around the visible conversation (which ends with the
/// person's new line). It asks for exactly one JSON object when the words are a trick or an
/// action, and plain conversation otherwise.
pub fn interpret_prompt(conversation: &str, helpers: &[HelperInfo]) -> String {
    let conversation: String = conversation.trim().chars().take(8_000).collect();
    let tricks = TRICKS.join(", ");
    let mut prompt = String::new();
    prompt.push_str("You are Buddy's interpreter. The conversation below ends with the person's new message. They may be asking for a dog trick or for the computer to do something in words Buddy's fixed vocabulary did not match.\n\n");
    prompt.push_str("If the new message clearly asks for a dog trick, answer with ONLY this JSON object and nothing else:\n");
    prompt.push_str("{\"action\":\"cue\",\"trick\":\"<trick>\"}\n");
    prompt.push_str(&format!("The tricks are: {tricks}.\n\n"));
    prompt.push_str("If the new message clearly asks for a computer action, answer with ONLY this JSON object and nothing else:\n");
    prompt.push_str("{\"action\":\"skill\",\"skill\":\"<skill>\",\"arguments\":{...}}\n");
    prompt.push_str("The skills are:\n");
    for (name, args, what) in SKILLS {
        prompt.push_str(&format!("- {name} ({}) - {what}\n", args.join(", ")));
    }
    if !helpers.is_empty() {
        prompt.push_str("\nIf the person explicitly asks for one of their helpers, answer with ONLY this JSON object and nothing else:\n");
        prompt.push_str("{\"action\":\"helper\",\"helper\":\"<helper>\",\"arguments\":{...}}\n");
        prompt.push_str("The helpers are:\n");
        for helper in helpers {
            prompt.push_str(&format!("- {} ({}) - {}\n", helper.name, helper.arguments.join(", "), helper.description));
        }
    }
    prompt.push_str("\nRules: choose a trick only when the person clearly asks for it. Choose a skill only when the message clearly asks for that action and every argument can be filled from the message; never invent a path, app or value. Choose run_command only when the person explicitly names the command they want. Choose a helper only when the person clearly asks for that helper by name or purpose and every argument can be filled from the message; the person will still see and approve its exact command. Never write anything other than the JSON object when choosing. If the message is not clearly a trick or an action, reply conversationally in the person's language in plain text.\n\n");
    prompt.push_str("Conversation:\n");
    prompt.push_str(&conversation);
    prompt
}

/// Parses one model answer. Only a complete JSON object (optionally inside one code fence)
/// is treated as a choice; anything else is a conversational reply. Invalid tricks, unknown
/// skills and missing or blank arguments become an ordinary reply rather than an action.
pub fn parse_choice(text: &str, helpers: &[HelperInfo]) -> Choice {
    let trimmed = text.trim();
    let candidate = strip_fence(trimmed).trim();
    if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(candidate) {
        match map.get("action").and_then(Value::as_str) {
            Some("cue") => {
                if let Some(trick) = map.get("trick").and_then(Value::as_str).map(str::trim)
                    && TRICKS.contains(&trick)
                {
                    return Choice::Cue { trick: trick.to_string() };
                }
            }
            Some("skill") => {
                if let Some(skill) = map.get("skill").and_then(Value::as_str).map(str::trim)
                    && let Some(args) = parse_arguments(skill, map.get("arguments"))
                {
                    return Choice::Skill { skill: skill.to_string(), arguments: args };
                }
            }
            Some("helper") => {
                if let Some(helper) = map.get("helper").and_then(Value::as_str).map(str::trim)
                    && let Some(info) = helpers.iter().find(|item| item.name == helper)
                    && let Some(arguments) = parse_helper_arguments(&info.arguments, map.get("arguments"))
                {
                    return Choice::Helper { helper: helper.to_string(), arguments };
                }
            }
            _ => {}
        }
    }
    Choice::Reply(trimmed.to_string())
}

fn strip_fence(text: &str) -> &str {
    let Some(rest) = text.strip_prefix("```") else { return text };
    let rest = rest.strip_prefix("json").unwrap_or(rest);
    let rest = rest.trim_start_matches(['\r', '\n']);
    rest.strip_suffix("```").unwrap_or(rest)
}

fn parse_helper_arguments(expected: &[String], raw: Option<&Value>) -> Option<BTreeMap<String, String>> {
    let object = raw.and_then(Value::as_object)?;
    let mut clean = BTreeMap::new();
    for name in expected {
        let value = object.get(name)?.as_str()?.trim();
        if value.is_empty() || value.chars().count() > 2_000 {
            return None;
        }
        clean.insert(name.clone(), value.to_string());
    }
    Some(clean)
}

fn parse_arguments(skill: &str, raw: Option<&Value>) -> Option<Value> {
    let expected = skill_args(skill)?;
    let object = raw.and_then(Value::as_object)?;
    let mut clean = Map::new();
    for name in expected {
        let value = object.get(*name)?.as_str()?.trim();
        if value.is_empty() || value.chars().count() > 2_000 {
            return None;
        }
        clean.insert((*name).to_string(), Value::String(value.to_string()));
    }
    Some(Value::Object(clean))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cue_and_a_skill_parse_with_only_their_expected_arguments() {
        assert_eq!(parse_choice("{\"action\":\"cue\",\"trick\":\"roll_over\"}", &[]), Choice::Cue { trick: "roll_over".into() });
        let Choice::Skill { skill, arguments } = parse_choice(
            "```json\n{\"action\":\"skill\",\"skill\":\"make_note\",\"arguments\":{\"text\":\" buy milk \",\"extra\":\"dropped\"}}\n```",
            &[],
        ) else {
            panic!("expected a skill");
        };
        assert_eq!(skill, "make_note");
        assert_eq!(arguments, serde_json::json!({ "text": "buy milk" }));
        let Choice::Skill { skill, arguments } =
            parse_choice("{\"action\":\"skill\",\"skill\":\"move_file\",\"arguments\":{\"from\":\"a\",\"to\":\"b\"}}", &[])
        else {
            panic!("expected a skill");
        };
        assert_eq!(skill, "move_file");
        assert_eq!(arguments, serde_json::json!({ "from": "a", "to": "b" }));
    }

    #[test]
    fn unknown_incomplete_or_malformed_choices_never_become_actions() {
        for text in [
            "{\"action\":\"cue\",\"trick\":\"fly\"}",
            "{\"action\":\"skill\",\"skill\":\"delete_everything\",\"arguments\":{}}",
            "{\"action\":\"skill\",\"skill\":\"make_note\",\"arguments\":{}}",
            "{\"action\":\"skill\",\"skill\":\"make_note\",\"arguments\":{\"text\":\"   \"}}",
            "{\"action\":\"skill\",\"skill\":\"find_files\",\"arguments\":{\"query\":7}}",
            "{\"action\":\"skill\",\"skill\":\"run_helper\",\"arguments\":{\"helper\":\"x\"}}",
            "{\"action\":\"skill\",\"skill\":\"replay_workflow\",\"arguments\":{\"workflow\":\"x\",\"id\":\"1\"}}",
            "{\"action\":\"cue\"",
            "I think you should sit.",
        ] {
            assert!(matches!(parse_choice(text, &[]), Choice::Reply(_)), "{text}");
        }
        // An action wrapped in prose is a reply, never executed.
        assert!(matches!(parse_choice("Sure! {\"action\":\"cue\",\"trick\":\"sit\"}", &[]), Choice::Reply(_)));
    }

    #[test]
    fn the_prompt_lists_his_tricks_the_supported_skills_and_the_conversation() {
        let prompt = interpret_prompt("person: open my notes\npanel: Hello\nperson: can you find my tax report", &[]);
        assert!(prompt.contains("open my notes"));
        assert!(prompt.contains("find_files (query)"));
        assert!(prompt.contains("run_command (command)"));
        assert!(!prompt.contains("run_helper"));
        assert!(!prompt.contains("replay_workflow"));
        assert!(prompt.contains("roll_over"));
        assert!(prompt.contains("{\"action\":\"cue\""));
        let with_helper = interpret_prompt(
            "person: run my build helper",
            &[HelperInfo { name: "build".into(), description: "Build the project".into(), arguments: vec!["path".into()] }],
        );
        assert!(with_helper.contains("build (path) - Build the project"));
        assert!(with_helper.contains("{\"action\":\"helper\""));
    }
}
