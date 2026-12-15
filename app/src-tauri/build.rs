// Declaring the app's commands makes Tauri check them against capabilities/ like any plugin
// command, so each window can be given only the commands it uses.
const COMMANDS: &[&str] = &[
    "life_status",
    "life_action",
    "life_rename",
    "setup_info",
    "set_language",
    "sign_in",
    "sign_in_cancel",
    "sign_out",
    "dog_assets_base",
    "ai_overview",
    "ai_refresh",
    "ai_chat",
    "ai_cancel",
    "usage_recent",
    "training_state",
    "training_teach",
    "training_forget",
    "training_hear",
    "training_feedback",
    "memories_list",
    "memory_forget",
    "journal_list",
    "export_data",
    "talk",
    "skills_state",
    "skill_policy",
    "skill_folder_add",
    "skill_folder_remove",
    "skill_command_revoke",
    "habit_revoke",
    "skill_run",
    "skill_confirm",
    "skill_undo",
    "helper_dry_run",
    "helper_run",
    "mcp_state",
    "mcp_refresh",
    "mcp_set_enabled",
    "mcp_set_tool",
    "mcp_add_server",
    "mcp_remove_server",
    "mcp_disconnect",
    "notices_list",
    "notices_action",
    "notices_seen",
    "account_overview",
    "account_refresh",
    "account_activity",
    "purchase_plan",
    "purchase_top_up",
    "purchase_poll",
    "purchase_resume",
];

fn main() {
    // The bundle's resource map points at `resources/dog/`, which the bake writes into
    // (git-ignored, realistic-dog plan Task 16). The folder must exist even before the
    // first bake, or the resource copy below fails; an empty folder is simply skipped.
    let _ = std::fs::create_dir_all("resources/dog");
    tauri_build::try_build(tauri_build::Attributes::new().app_manifest(tauri_build::AppManifest::new().commands(COMMANDS)))
        .expect("running the Tauri build step");
}
