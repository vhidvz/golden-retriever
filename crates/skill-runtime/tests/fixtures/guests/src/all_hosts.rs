#![no_std]
include!("common.rs");

struct Component;

impl Guest for Component {
    fn run(_input: String) -> String {
        let _ = buddy::skill::notify::notify("hello from all hosts");
        let _ = buddy::skill::apps::open_app("notes");
        let target = buddy::skill::types::ControlTarget {
            app: "notes".to_string(),
            frame: "main".to_string(),
            role: "button".to_string(),
            name: "Save".to_string(),
        };
        let _ = buddy::skill::accessibility::activate_control(&target);
        let _ = buddy::skill::accessibility::type_text(&target, "title");
        let _ = buddy::skill::workflows::run_workflow("daily");
        if let Ok(read) = buddy::skill::files::read_file("notes.txt") {
            let _ = buddy::skill::files::write_file("copy.txt", &read.contents);
        }
        r#"{"ok":true,"data":"hosts"}"#.to_string()
    }
}

export!(Component);
