// Declaring the app's commands makes Tauri check them against capabilities/ like any plugin
// command, so each window can be given only the commands it uses.
const COMMANDS: &[&str] = &[
    "life_status",
    "life_action",
    "life_rename",
    "setup_info",
    "set_language",
    "ai_overview",
    "ai_refresh",
    "ai_chat",
    "ai_cancel",
    "usage_recent",
    "account_overview",
    "account_refresh",
    "account_activity",
    "purchase_plan",
    "purchase_top_up",
    "purchase_poll",
    "purchase_resume",
];

fn main() {
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)))
        .expect("running the Tauri build step");
}
