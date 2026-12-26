//! Only local Codex history. Never follow project paths or clear an entire database.
use crate::i18n::t;
use anyhow::{ensure, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use vl_core::{Launcher, Profile, ProviderKind};

pub fn run(launcher: &mut Launcher, expected: &Profile) -> Result<()> {
    let id = &expected.id;
    ensure!(
        expected.isolated
            && expected.provider.builtin() == Some(ProviderKind::ChatGpt)
            && launcher.config.get(id) == Some(expected),
        "{}",
        t("clean.changed")
    );
    ensure!(!launcher.snapshot().is_running(id), "{}", t("clean.stop"));
    let root = expected.data_root(&launcher.paths);
    if !exists(&root, true)? {
        return Ok(());
    }
    let home = root.join("codex-home");
    if !exists(&home, true)? {
        return Ok(());
    }
    let home = home.canonicalize()?;
    for other in &launcher.config.profiles {
        if other.id != *id && other.isolated {
            let path = other.data_root(&launcher.paths);
            if let Ok(path) = path.canonicalize() {
                ensure!(
                    !home.starts_with(&path) && !path.starts_with(&home),
                    "{}",
                    t("clean.changed")
                );
            }
        }
    }
    ensure!(
        vl_core::paths::home_dir()
            .join(".codex")
            .canonicalize()
            .ok()
            .as_ref()
            != Some(&home),
        "{}",
        t("clean.changed")
    );
    clean(&home, || {
        ensure!(!launcher.snapshot().is_running(id), "{}", t("clean.stop"));
        Ok(())
    })
}

fn exists(path: &Path, directory: bool) -> Result<bool> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e.into()),
    };
    ensure!(
        if directory {
            meta.is_dir()
        } else {
            meta.is_file()
        },
        "{}",
        t("clean.changed")
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(directory || meta.nlink() == 1, "{}", t("clean.changed"));
    }
    Ok(true)
}

const KEYS: &[&str] = &[
    "local-projects",
    "project-order",
    "project-appearances",
    "projectless-thread-ids",
    "thread-project-assignments",
    "thread-project-membership-host-ids",
    "thread-descriptions-v1",
    "thread-user-activity-times-v1",
    "electron-thread-read-state-v1",
    "thread-client-id-v1",
    "prompt-history",
    "composer-prompt-drafts-v2",
    "draft-thread-identities-v1",
    "chatgpt-conversation-prompt-drafts-v2",
    "client-thread-bindings-v1",
    "thread-titles",
    "pinned-thread-ids",
    "sidebar-project-expanded-v1-codex",
    "unified-sidebar-project-order-v1",
    "electron-saved-workspace-roots",
    "active-workspace-roots",
    "workspace-root-order",
    "app-server-project-id-by-legacy-project-id-by-host",
    "new-task-project-by-computer",
];
const OWNER_KEYS: &[&str] = &[
    "selected-project",
    "thread-workspace-root-hints",
    "thread-projectless-output-directories",
];

fn scrub_json(value: &mut serde_json::Value) -> bool {
    let Some(map) = value.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    map.retain(|key, value| {
        if key == "electron-persisted-atom-state" || key.starts_with("electron-owner-atoms:") {
            changed |= scrub_json(value);
        }
        let remove = KEYS.contains(&key.as_str())
            || OWNER_KEYS.contains(&key.as_str())
            || OWNER_KEYS
                .iter()
                .any(|k| key.starts_with(&format!("electron-owner-value:{k}:")));
        changed |= remove;
        !remove
    });
    changed
}

// The CLI is invoked directly. Only static identifiers become SQL, never values from a database.
fn sqlite(path: &Path, sql: &str, readonly: bool) -> Result<String> {
    let mut cmd = Command::new("sqlite3");
    cmd.args([
        "-batch",
        "-bail",
        "-init",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
    ]);
    if readonly {
        cmd.arg("-readonly");
    }
    if path == Path::new(":memory:") {
        cmd.args(["-cmd", ".dbconfig enable_trigger off"]);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let out = cmd.arg(path).arg(sql).output().context(t("clean.sqlite"))?;
    ensure!(
        out.status.success(),
        "{} {}",
        t("clean.sqlite"),
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(String::from_utf8(out.stdout)?)
}

const DATABASES: &[(&str, &[&str])] = &[
    (
        "state_5.sqlite",
        &[
            "thread_attachments",
            "thread_dynamic_tools",
            "thread_read_receipts",
            "thread_spawn_edges",
            "guardian_review_feedback",
            "session_model_ids",
            "threads",
            "project_roots",
            "project_idempotency_keys",
            "projects",
            "thread_sections",
            "rollout_migration_skipped_rollouts",
        ],
    ),
    (
        "thread_history_1.sqlite",
        &[
            "thread_realtime_items",
            "thread_items",
            "thread_turns",
            "thread_history_projection_state",
        ],
    ),
    (
        "goals_1.sqlite",
        &["thread_goal_continuation_deferrals", "thread_goals"],
    ),
    (
        "queue_1.sqlite",
        &["queued_items", "queued_thread_revisions"],
    ),
    ("memories_1.sqlite", &["stage1_outputs"]),
    ("logs_2.sqlite", &["logs"]),
    (
        "sqlite/codex.db",
        &[
            "active_chat_turns",
            "local_thread_catalog",
            "local_thread_catalog_scan_entries",
            "thread_timeline_ledger",
            "live_visualization_suggestions",
            "inbox_items",
        ],
    ),
    (".codex-global-state.sqlite", &["settings"]),
];

fn database_plan(home: &Path) -> Result<String> {
    exists(&home.join("sqlite"), true)?;
    let mut attach = String::new();
    let mut deletes = String::new();
    for (index, (file, tables)) in DATABASES.iter().enumerate() {
        let path = home.join(file);
        if !exists(&path, false)? {
            continue;
        }
        for suffix in ["-wal", "-shm", "-journal"] {
            exists(&home.join(format!("{file}{suffix}")), false)?;
        }
        let names = sqlite(
            &path,
            "SELECT name FROM sqlite_master WHERE type='table'",
            true,
        )?;
        let path = path
            .to_str()
            .context(t("clean.changed"))?
            .replace('\'', "''");
        attach.push_str(&format!("ATTACH DATABASE '{path}' AS db{index};"));
        for &table in *tables {
            if !names.lines().any(|name| name == table) {
                continue;
            }
            let filter = match table {
                "settings" => {
                    let mut clause = format!(
                        " WHERE key IN ('{}','{}')",
                        KEYS.join("','"),
                        OWNER_KEYS.join("','")
                    );
                    for key in OWNER_KEYS {
                        clause.push_str(&format!(" OR key GLOB 'electron-owner-value:{key}:*'"));
                    }
                    clause
                }
                "logs" | "inbox_items" => " WHERE thread_id IS NOT NULL AND thread_id <> ''".into(),
                _ => String::new(),
            };
            deletes.push_str(&format!("DELETE FROM db{index}.{table}{filter};"));
        }
    }
    if deletes.is_empty() {
        return Ok(String::new());
    }
    Ok(format!("PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=ON; {attach} BEGIN IMMEDIATE; {deletes} COMMIT;"))
}

fn sessions(dir: &Path, depth: u8, files: &mut Vec<PathBuf>) -> Result<()> {
    if !exists(dir, true)? {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if depth > 0 && name.bytes().all(|c| c.is_ascii_digit()) && entry.file_type()?.is_dir() {
            sessions(&entry.path(), depth - 1, files)?;
        } else if name.starts_with("rollout-")
            && name.ends_with(".jsonl")
            && exists(&entry.path(), false)?
        {
            files.push(entry.path());
        }
    }
    Ok(())
}

fn clean(home: &Path, check_stopped: impl FnOnce() -> Result<()>) -> Result<()> {
    let sql = database_plan(home)?;
    let mut files = Vec::new();
    for name in ["sessions", "archived_sessions"] {
        sessions(&home.join(name), 3, &mut files)?;
    }
    for name in ["history.jsonl", "session_index.jsonl"] {
        let path = home.join(name);
        if exists(&path, false)? {
            files.push(path);
        }
    }
    let mut replacements = Vec::new();
    for name in [".codex-global-state.json", ".codex-global-state.json.bak"] {
        let path = home.join(name);
        if exists(&path, false)? {
            let mut value = serde_json::from_slice(&fs::read(&path)?)?;
            if scrub_json(&mut value) {
                replacements.push((path.clone(), serde_json::to_vec(&value)?));
                files.push(path);
            }
        }
    }
    check_stopped()?;
    if files.is_empty() && sql.is_empty() {
        return Ok(());
    }
    // Keep originals on the same filesystem until the SQL transaction succeeds.
    let stage = home.join(".vibelauncher-cleanup");
    fs::create_dir(&stage).context(t("clean.stage"))?;
    vl_core::paths::create_private_dir(&stage)?;
    let mut moved = Vec::new();
    let mut created = Vec::new();
    let result = (|| -> Result<()> {
        for path in &files {
            let backup = stage.join(path.strip_prefix(home)?);
            fs::create_dir_all(backup.parent().unwrap())?;
            fs::rename(path, &backup)?;
            moved.push((path, backup));
        }
        for (path, bytes) in replacements {
            use std::io::Write;
            let mut file = fs::File::create_new(&path)?;
            created.push(path.clone());
            fs::set_permissions(
                &path,
                fs::metadata(stage.join(path.strip_prefix(home)?))?.permissions(),
            )?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        if !sql.is_empty() {
            sqlite(Path::new(":memory:"), &sql, false)?;
        }
        Ok(())
    })();
    if result.is_err() {
        for (path, backup) in moved.iter().rev() {
            if created.contains(path) {
                fs::remove_file(path)?;
            }
            ensure!(!path.try_exists()?, "{}", t("clean.stage"));
            fs::rename(backup, path).context(t("clean.stage"))?;
        }
    }
    fs::remove_dir_all(stage).context(t("clean.stage"))?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);
    impl Fixture {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!(
                "vl-clean-{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap()
            ));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn preserves_credentials_files_and_unrelated_rows() -> Result<()> {
        let fixture = Fixture::new();
        let home = fixture.0.join("codex's home");
        fs::create_dir_all(home.join("sessions/2026/12/26"))?;
        fs::create_dir(home.join("archived_sessions"))?;
        fs::create_dir(home.join("sqlite"))?;
        let chats = [
            "sessions/2026/12/26/rollout-a.jsonl",
            "archived_sessions/rollout-b.jsonl",
            "history.jsonl",
            "session_index.jsonl",
        ];
        let kept = [
            "auth.json",
            "config.toml",
            "installation_id",
            "sessions/note.txt",
            "project.txt",
            "unknown.sqlite",
        ];
        for file in chats.into_iter().chain(kept) {
            fs::write(home.join(file), "untouched")?;
        }
        let state = home.join("state_5.sqlite");
        sqlite(&state, "CREATE TABLE threads(id TEXT); INSERT INTO threads VALUES('a');
            CREATE TABLE thread_attachments(thread_id TEXT); INSERT INTO thread_attachments VALUES('orphan');
            CREATE TABLE projects(id TEXT); INSERT INTO projects VALUES('p');
            CREATE TABLE remote_control_enrollments(token TEXT); INSERT INTO remote_control_enrollments VALUES('keep');", false)?;
        let app = home.join("sqlite/codex.db");
        sqlite(&app, "CREATE TABLE local_thread_catalog(thread_id TEXT); INSERT INTO local_thread_catalog VALUES('orphan');
            CREATE TABLE automations(id TEXT); INSERT INTO automations VALUES('keep');", false)?;
        let settings = home.join(".codex-global-state.sqlite");
        sqlite(&settings, "CREATE TABLE settings(key TEXT,value TEXT);
            INSERT INTO settings VALUES ('thread-project-assignments','a'),('electron-owner-value:selected-project:1','p'),('login','keep');", false)?;
        let json = home.join(".codex-global-state.json");
        fs::write(
            &json,
            r#"{"local-projects":["p"],"electron-owner-atoms:1":{"prompt-history":["a"],"theme":"dark"},"login":true}"#,
        )?;
        clean(&home, || Ok(()))?;
        for file in chats {
            assert!(!home.join(file).exists());
        }
        for file in kept {
            assert_eq!(fs::read_to_string(home.join(file))?, "untouched");
        }
        assert_eq!(sqlite(&state, "SELECT count(*) FROM threads; SELECT count(*) FROM thread_attachments; SELECT count(*) FROM projects; SELECT token FROM remote_control_enrollments;", true)?.lines().collect::<Vec<_>>(), ["0","0","0","keep"]);
        assert_eq!(
            sqlite(
                &app,
                "SELECT count(*) FROM local_thread_catalog; SELECT id FROM automations",
                true
            )?
            .lines()
            .collect::<Vec<_>>(),
            ["0", "keep"]
        );
        assert_eq!(
            sqlite(&settings, "SELECT key FROM settings", true)?.trim(),
            "login"
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&fs::read(json)?)?,
            serde_json::json!({"electron-owner-atoms:1":{"theme":"dark"},"login":true})
        );
        clean(&home, || Ok(()))?;
        Ok(())
    }

    #[test]
    fn failed_sql_restores_files_and_rolls_back_deletes() -> Result<()> {
        let fixture = Fixture::new();
        let home = &fixture.0;
        fs::write(home.join("history.jsonl"), "chat")?;
        fs::write(
            home.join(".codex-global-state.json"),
            r#"{"local-projects":[1]}"#,
        )?;
        let state = home.join("state_5.sqlite");
        sqlite(
            &state,
            "CREATE TABLE threads(id TEXT); INSERT INTO threads VALUES('original')",
            false,
        )?;
        sqlite(
            &home.join("logs_2.sqlite"),
            "CREATE TABLE logs(unexpected TEXT)",
            false,
        )?;
        assert!(clean(home, || Ok(())).is_err());
        assert_eq!(
            sqlite(&state, "SELECT id FROM threads", true)?.trim(),
            "original"
        );
        assert_eq!(fs::read_to_string(home.join("history.jsonl"))?, "chat");
        assert_eq!(
            fs::read_to_string(home.join(".codex-global-state.json"))?,
            r#"{"local-projects":[1]}"#
        );
        assert!(!home.join(".vibelauncher-cleanup").exists());
        Ok(())
    }

    #[test]
    fn checks_profile_again_before_removing_files() -> Result<()> {
        let fixture = Fixture::new();
        let home = &fixture.0;
        fs::write(home.join("history.jsonl"), "chat")?;
        assert!(clean(home, || anyhow::bail!("running")).is_err());
        assert_eq!(fs::read_to_string(home.join("history.jsonl"))?, "chat");
        let mut launcher = Launcher::with_paths(vl_core::paths::Paths::under(home))?;
        assert!(run(&mut launcher, &Profile::default_for(ProviderKind::ChatGpt)).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn refuses_linked_databases_and_sessions() -> Result<()> {
        let fixture = Fixture::new();
        let home = &fixture.0;
        fs::write(home.join("auth.json"), "keep")?;
        std::os::unix::fs::symlink("auth.json", home.join("state_5.sqlite"))?;
        assert!(clean(home, || Ok(())).is_err());
        fs::remove_file(home.join("state_5.sqlite"))?;
        std::os::unix::fs::symlink("..", home.join("sessions"))?;
        assert!(clean(home, || Ok(())).is_err());
        assert_eq!(fs::read_to_string(home.join("auth.json"))?, "keep");
        Ok(())
    }
}
