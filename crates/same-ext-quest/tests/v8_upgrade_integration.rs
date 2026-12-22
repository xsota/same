#[path = "fixtures/v8/mod.rs"]
mod v8;

use anyhow::{ensure, Result};
use rusqlite::{types::Value, Connection, TransactionBehavior};
use same_core::Storage;
use std::{collections::BTreeMap, time::Instant};
use v8::Fixture;

type Snapshot = BTreeMap<String, Vec<Vec<Value>>>;

fn snapshot(conn: &Connection, omit_session_quest_id: bool) -> Result<Snapshot> {
    let mut tables = conn.prepare(
        "SELECT name FROM sqlite_schema WHERE type = 'table' AND name NOT LIKE 'sqlite_%'",
    )?;
    let mut result = Snapshot::new();
    for table in tables.query_map([], |row| row.get::<_, String>(0))? {
        let table = table?;
        if matches!(
            table.as_str(),
            "extension_session_links"
                | "installed_extensions"
                | "extension_capabilities"
                | "extension_kv"
                | "extension_settings"
                | "extension_logs"
        ) {
            continue;
        }
        let mut columns = conn.prepare("SELECT name FROM pragma_table_info(?1) ORDER BY name")?;
        let columns = columns
            .query_map([&table], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let columns = columns
            .iter()
            .filter(|column| {
                !(omit_session_quest_id && table == "sessions" && *column == "quest_id")
            })
            .map(|name| format!("\"{name}\""))
            .collect::<Vec<_>>()
            .join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT {columns} FROM \"{table}\" ORDER BY {columns}"
        ))?;
        let count = stmt.column_count();
        let rows = stmt
            .query_map([], |row| {
                (0..count).map(|i| row.get::<_, Value>(i)).collect()
            })?
            .collect::<rusqlite::Result<_>>()?;
        result.insert(table, rows);
    }
    Ok(result)
}

fn assert_preserved(expected: Snapshot, actual: Snapshot) {
    assert_eq!(
        expected.keys().collect::<Vec<_>>(),
        actual.keys().collect::<Vec<_>>()
    );
    for (table, rows) in expected {
        assert_eq!(rows, actual[&table], "{table}");
    }
}

fn assert_preserved_with_quest_v2(expected: Snapshot, mut actual: Snapshot) {
    assert_eq!(actual.remove("chat_inline_state"), Some(Vec::new()));
    let migrations = actual
        .get_mut("extension_migrations")
        .expect("extension_migrations table");
    let before_len = migrations.len();
    // Columns are ordered alphabetically by snapshot():
    // [0] applied_at, [1] extension_id, [2] version
    migrations.retain(|row| {
        !(row.get(1) == Some(&Value::Text("same.quest".into()))
            && row.get(2) == Some(&Value::Integer(2)))
    });
    assert_eq!(
        migrations.len() + 1,
        before_len,
        "expected same.quest migration v2 to be applied"
    );
    assert_preserved(expected, actual);
}

fn child_counts(conn: &Connection) -> Result<Vec<i64>> {
    [
        "messages",
        "session_workdirs",
        "provider_sessions",
        "agent_runs",
        "context_checkpoints",
        "memory_consolidation_runs",
        "quest_plans",
        "quest_questions",
        "quest_runs",
        "party_members",
        "quest_tasks",
        "task_attempts",
        "quest_leader_events",
        "quest_member_instructions",
    ]
    .iter()
    .map(|table| {
        Ok(
            conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })?,
        )
    })
    .collect()
}

fn user_version(conn: &Connection) -> rusqlite::Result<i64> {
    conn.pragma_query_value(None, "user_version", |row| row.get(0))
}

#[test]
fn upgrades_v8_with_only_the_expected_read_only_changes() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut conn = fixture.connect()?;
    assert_eq!(user_version(&conn)?, 8);
    let counts = child_counts(&conn)?;
    let expected = {
        // Model the three expected changes, leaving the on-disk input at v8.
        let tx = conn.transaction()?;
        tx.execute_batch(
            "
            UPDATE sessions SET approval_mode = 'plan' WHERE id = 'member';
            UPDATE party_members SET approval_mode = 'plan' WHERE id = 'dev';
            UPDATE session_workdirs SET mode = 'shared' WHERE session_id = 'member';
        ",
        )?;
        let expected = snapshot(&tx, false)?;
        tx.rollback()?;
        expected
    };
    drop(conn);

    for _ in 0..2 {
        drop(Storage::open_with(
            &fixture.path,
            same_ext_quest::storage_extensions(),
        )?);
        let conn = fixture.connect()?;
        assert_eq!(user_version(&conn)?, 11);
        assert_eq!(
            conn.prepare("SELECT count(*) FROM pragma_foreign_key_list('sessions')")?
                .query_row([], |row| row.get::<_, i64>(0))?,
            1
        );
        assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
        assert_eq!(child_counts(&conn)?, counts);
        assert_preserved_with_quest_v2(expected.clone(), snapshot(&conn, false)?);
    }
    Ok(())
}

fn session_indexes(conn: &Connection) -> Result<Vec<String>> {
    Ok(conn.prepare("SELECT sql FROM sqlite_schema WHERE type = 'index' AND tbl_name = 'sessions' AND sql IS NOT NULL ORDER BY name")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?)
}

// Test-only migrations for the design comparison from unmodified v8 and v9 fixtures.
fn rebuild_sessions(conn: &mut Connection, move_links: bool, indexes: &[String]) -> Result<()> {
    conn.pragma_update(None, "foreign_keys", false)?;
    let result = (|| -> Result<()> {
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if user_version(&tx)? >= 10 {
            tx.rollback()?;
            return Ok(());
        }
        tx.execute_batch(include_str!("fixtures/v8/rebuild_sessions.sql"))?;
        if move_links {
            tx.execute_batch(
                "
                CREATE TABLE extension_session_links (
                    session_id TEXT PRIMARY KEY NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
                    extension_id TEXT NOT NULL,
                    owner_kind TEXT NOT NULL,
                    owner_id TEXT NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX idx_extension_session_links_owner
                    ON extension_session_links(extension_id, owner_kind, owner_id);
                INSERT INTO extension_session_links
                SELECT id, 'same.quest', 'quest', quest_id, updated_at
                FROM sessions WHERE quest_id IS NOT NULL;
            ",
            )?;
        } else {
            tx.execute_batch("ALTER TABLE sessions_new ADD COLUMN quest_id TEXT;")?;
        }
        let columns: String = tx.query_row(
            "SELECT group_concat(quote_identifier, ', ') FROM (
                SELECT char(34) || name || char(34) AS quote_identifier
                FROM pragma_table_info('sessions_new')
                WHERE name IN (SELECT name FROM pragma_table_info('sessions'))
                ORDER BY cid
            )",
            [],
            |row| row.get(0),
        )?;
        tx.execute_batch(&format!(
            "INSERT INTO sessions_new ({columns}) SELECT {columns} FROM sessions;
             DROP TABLE sessions;
             ALTER TABLE sessions_new RENAME TO sessions;"
        ))?;
        for index in indexes {
            tx.execute_batch(index)?;
        }
        ensure!(
            !tx.prepare("PRAGMA foreign_key_check")?.exists([])?,
            "foreign key violation"
        );
        tx.pragma_update(None, "user_version", 10)?;
        tx.commit()?;
        Ok(())
    })();
    conn.pragma_update(None, "foreign_keys", true)?;
    result
}

#[test]
fn compares_session_quest_id_migrations() -> Result<()> {
    for version in [8, 9] {
        for move_links in [false, true] {
            let fixture = Fixture::new()?;
            if version == 9 {
                let conn = fixture.connect()?;
                conn.execute_batch(
                    "
                    UPDATE sessions SET approval_mode = 'plan' WHERE id = 'member';
                    UPDATE party_members SET approval_mode = 'plan' WHERE id = 'dev';
                    UPDATE session_workdirs SET mode = 'shared' WHERE session_id = 'member';
                ",
                )?;
                conn.pragma_update(None, "user_version", 9)?;
            }
            let mut conn = fixture.connect()?;
            assert_eq!(user_version(&conn)?, version);
            let expected = snapshot(&conn, move_links)?;
            let indexes = session_indexes(&conn)?;
            assert_eq!(indexes.len(), 3);
            let started = Instant::now();
            rebuild_sessions(&mut conn, move_links, &indexes)?;
            eprintln!(
                "v{version} option {}: {:?}",
                if move_links { 'B' } else { 'A' },
                started.elapsed()
            );
            assert_eq!(user_version(&conn)?, 10);
            assert!(conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))?);
            assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
            assert_eq!(session_indexes(&conn)?, indexes);
            assert_preserved(expected, snapshot(&conn, move_links)?);
            let parent_tables = conn
                .prepare("SELECT \"table\" FROM pragma_foreign_key_list('sessions')")?
                .query_map([], |row| row.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            assert_eq!(parent_tables, ["projects"]);
            if move_links {
                let links = conn.prepare("SELECT session_id, extension_id, owner_kind, owner_id, created_at FROM extension_session_links ORDER BY session_id")?
                    .query_map([], |row| (0..5).map(|i| row.get::<_, String>(i)).collect::<rusqlite::Result<Vec<_>>>())?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                assert_eq!(
                    links,
                    [
                        ["leader", "same.quest", "quest", "q", "2026-01-02"],
                        ["member", "same.quest", "quest", "q", "2026-01-03"],
                    ]
                );
            }
            let tx = conn.transaction()?;
            let old_select = tx.query_row(
                "SELECT quest_id FROM sessions WHERE id = 'leader'",
                [],
                |row| row.get::<_, String>(0),
            );
            let old_insert = tx.execute(
                "INSERT INTO sessions (id, project_id, quest_id, title, provider_id, created_at, updated_at)
                 VALUES ('legacy', 'proj', 'q', 'Legacy session', 'codex', '2026-01-01', '2026-01-02')",
                [],
            );
            if move_links {
                assert!(old_select
                    .unwrap_err()
                    .to_string()
                    .contains("no such column"));
                assert!(old_insert
                    .unwrap_err()
                    .to_string()
                    .contains("no column named quest_id"));
            } else {
                assert_eq!(old_select?, "q");
                assert_eq!(old_insert?, 1);
            }
            tx.rollback()?;
        }
    }
    Ok(())
}

#[test]
fn failed_rebuild_restores_v8_schema_data_and_foreign_key_enforcement() -> Result<()> {
    let fixture = Fixture::new()?;
    let mut conn = fixture.connect()?;
    let counts = child_counts(&conn)?;
    let expected = snapshot(&conn, false)?;
    let indexes = session_indexes(&conn)?;
    let mut invalid_indexes = indexes.clone();
    invalid_indexes.push("CREATE INDEX invalid_index ON sessions(nonexistent_column)".into());

    assert!(rebuild_sessions(&mut conn, true, &invalid_indexes).is_err());
    assert_eq!(user_version(&conn)?, 8);
    assert!(conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))?);
    assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
    assert_eq!(session_indexes(&conn)?, indexes);
    assert!(!conn
        .prepare(
            "SELECT 1 FROM sqlite_schema WHERE name IN ('sessions_new', 'extension_session_links')"
        )?
        .exists([])?);
    assert_eq!(child_counts(&conn)?, counts);
    assert_preserved(expected, snapshot(&conn, false)?);
    Ok(())
}

#[test]
fn upgrades_v9_preserving_session_children_and_associations() -> Result<()> {
    let fixture = Fixture::new()?;
    let conn = fixture.connect()?;
    conn.execute_batch(
        "UPDATE sessions SET approval_mode = 'plan' WHERE id = 'member';
         UPDATE party_members SET approval_mode = 'plan' WHERE id = 'dev';
         UPDATE session_workdirs SET mode = 'shared' WHERE session_id = 'member';
         PRAGMA user_version = 9;",
    )?;
    let expected = snapshot(&conn, false)?;
    let counts = child_counts(&conn)?;
    let indexes = session_indexes(&conn)?;
    drop(conn);
    drop(Storage::open_with(
        &fixture.path,
        same_ext_quest::storage_extensions(),
    )?);
    let conn = fixture.connect()?;
    assert_eq!(user_version(&conn)?, 11);
    assert_preserved_with_quest_v2(expected, snapshot(&conn, false)?);
    assert_eq!(child_counts(&conn)?, counts);
    assert_eq!(indexes, session_indexes(&conn)?);
    assert!(!conn.prepare("PRAGMA foreign_key_check")?.exists([])?);
    Ok(())
}

#[test]
fn standalone_session_lifecycle_without_extension_tables() -> Result<()> {
    let storage = Storage::open_in_memory()?;
    let workspace = storage.ensure_default_workspace()?;
    let project = storage.create_project(&workspace.id, "Standalone", "", "")?;
    storage.with_conn(|conn| {
        assert!(!conn
            .prepare("SELECT 1 FROM sqlite_schema WHERE name = 'quests'")?
            .exists([])?);
        assert!(conn.pragma_query_value(None, "foreign_keys", |row| row.get::<_, bool>(0))?);
        Ok(())
    })?;
    let session = storage.create_session(&project.id, None, "Solo", "claude", None)?;
    storage.delete_session(&session.id)?;
    assert!(storage.get_session(&session.id)?.is_none());
    Ok(())
}

#[test]
fn baseline_can_run_again_without_changing_schema_or_data() -> Result<()> {
    let path =
        std::env::temp_dir().join(format!("same-quest-baseline-{}.db", uuid::Uuid::new_v4()));
    let storage = Storage::open_with(&path, same_ext_quest::storage_extensions())?;
    let workspace = storage.ensure_default_workspace()?;
    let project = storage.create_project(&workspace.id, "Baseline", "", "")?;
    same_ext_quest::QuestCrud::create_quest(&storage, &project.id, "Preserve this Quest", "goal")?;

    let schema = |conn: &Connection| -> Result<Vec<String>> {
        Ok(conn
            .prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL ORDER BY name")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    };
    let before = storage.with_conn(schema)?;
    let rows = storage.with_conn(|conn| snapshot(conn, false))?;
    let extensions = same_ext_quest::storage_extensions();
    for migration in extensions.schemas[0].migrations {
        storage.with_tx(TransactionBehavior::Immediate, migration.apply)?;
    }
    assert_eq!(storage.with_conn(schema)?, before);
    assert_preserved(rows, storage.with_conn(|conn| snapshot(conn, false))?);
    drop(storage);
    std::fs::remove_file(path)?;
    Ok(())
}

#[test]
fn repairs_missing_quest_archive_columns_when_v1_marker_already_exists() -> Result<()> {
    let fixture = Fixture::new()?;
    let conn = fixture.connect()?;
    // Simulate an interrupted legacy upgrade where extension_migrations already
    // recorded same.quest v1 before quests.archived / quests.archived_at were added.
    conn.pragma_update(None, "foreign_keys", false)?;
    conn.execute_batch(
        "BEGIN IMMEDIATE;
         CREATE TABLE quests_legacy (
             id TEXT PRIMARY KEY,
             project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
             title TEXT NOT NULL,
             goal TEXT NOT NULL DEFAULT '',
             instructions TEXT NOT NULL DEFAULT '',
             status TEXT NOT NULL DEFAULT 'active',
             pinned INTEGER NOT NULL DEFAULT 0,
             created_at TEXT NOT NULL,
             updated_at TEXT NOT NULL,
             initial_request TEXT NOT NULL DEFAULT '',
             background TEXT NOT NULL DEFAULT '',
             success_criteria_json TEXT NOT NULL DEFAULT '[]',
             constraints_json TEXT NOT NULL DEFAULT '[]',
             context_summary TEXT NOT NULL DEFAULT '',
             context_sources_json TEXT NOT NULL DEFAULT '[]',
             leader_session_id TEXT REFERENCES sessions(id) ON DELETE SET NULL,
             approved_plan_id TEXT,
             parent_quest_id TEXT REFERENCES quests(id) ON DELETE SET NULL,
             inherited_fields_json TEXT NOT NULL DEFAULT '[]'
         );
         INSERT INTO quests_legacy (
             id, project_id, title, goal, instructions, status, pinned, created_at, updated_at,
             initial_request, background, success_criteria_json, constraints_json,
             context_summary, context_sources_json, leader_session_id, approved_plan_id,
             parent_quest_id, inherited_fields_json
         )
         SELECT
             id, project_id, title, goal, instructions, status, pinned, created_at, updated_at,
             initial_request, background, success_criteria_json, constraints_json,
             context_summary, context_sources_json, leader_session_id, approved_plan_id,
             parent_quest_id, inherited_fields_json
         FROM quests;
         DROP TABLE quests;
         ALTER TABLE quests_legacy RENAME TO quests;
         CREATE INDEX idx_quests_project ON quests(project_id);
         CREATE INDEX idx_quests_parent ON quests(parent_quest_id);
         COMMIT;",
    )?;
    conn.pragma_update(None, "foreign_keys", true)?;
    assert!(!conn
        .prepare(
            "SELECT 1 FROM pragma_table_info('quests') WHERE name IN ('archived', 'archived_at')"
        )?
        .exists([])?);
    drop(conn);

    let storage = Storage::open_with(&fixture.path, same_ext_quest::storage_extensions())?;
    let quests = same_ext_quest::QuestCrud::list_quests(&storage, "proj")?;
    assert_eq!(quests.len(), 1);
    assert_eq!(quests[0].id, "q");
    storage.with_conn(|conn| {
        let cols: Vec<String> = conn
            .prepare("SELECT name FROM pragma_table_info('quests') WHERE name IN ('archived', 'archived_at') ORDER BY name")?
            .query_map([], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        assert_eq!(cols, vec!["archived", "archived_at"]);
        Ok(())
    })?;
    Ok(())
}

#[test]
fn rolled_back_quest_delete_detaches_sessions_via_trigger() -> Result<()> {
    let fixture = Fixture::new()?;
    drop(Storage::open_with(
        &fixture.path,
        same_ext_quest::storage_extensions(),
    )?);

    // Simulate a rolled-back v0.19.0 client deleting a Quest directly via SQL
    // (relying on database-level detachment rather than set_session_group_tx).
    let conn = fixture.connect()?;
    assert_eq!(user_version(&conn)?, 11);
    let deleted = conn.execute("DELETE FROM quests WHERE id = 'q'", [])?;
    assert_eq!(deleted, 1);

    let linked: Vec<(String, Option<String>)> = conn
        .prepare("SELECT id, quest_id FROM sessions WHERE id IN ('leader', 'member') ORDER BY id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(
        linked,
        vec![("leader".into(), None), ("member".into(), None)]
    );

    // New inserts or updates pointing at a deleted/missing Quest must be rejected
    // by the extension-owned triggers just as the legacy FK did.
    let stale_insert = conn.execute(
        "INSERT INTO sessions (id, project_id, quest_id, title, provider_id, created_at, updated_at)
         VALUES ('stale', 'proj', 'q', 'Stale Quest link', 'codex', '2026-01-01', '2026-01-02')",
        [],
    );
    assert!(
        stale_insert.is_err(),
        "expected insert with missing quest_id to be rejected"
    );
    let stale_update = conn.execute("UPDATE sessions SET quest_id = 'q' WHERE id = 'leader'", []);
    assert!(
        stale_update.is_err(),
        "expected update with missing quest_id to be rejected"
    );
    Ok(())
}

#[test]
fn production_v10_migration_failure_rolls_back_and_preserves_data() -> Result<()> {
    let fixture = Fixture::new()?;
    let conn = fixture.connect()?;
    // Advance fixture to v9 and inject a dangling FK row (with foreign_keys OFF) so
    // the production migrate_session_groups path executes the full sessions rebuild
    // and then fails at its final PRAGMA foreign_key_check inside the transaction.
    conn.pragma_update(None, "foreign_keys", false)?;
    conn.execute_batch(
        "UPDATE sessions SET approval_mode = 'plan' WHERE id = 'member';
         UPDATE party_members SET approval_mode = 'plan' WHERE id = 'dev';
         UPDATE session_workdirs SET mode = 'shared' WHERE session_id = 'member';
         INSERT INTO messages (id, session_id, role, content, created_at)
         VALUES ('broken-msg', 'missing-session', 'user', 'trigger fk failure', '2026-01-01');
         PRAGMA user_version = 9;",
    )?;
    conn.pragma_update(None, "foreign_keys", true)?;
    let expected = snapshot(&conn, false)?;
    let counts = child_counts(&conn)?;
    let indexes = session_indexes(&conn)?;
    let fks_before: Vec<String> = conn
        .prepare("SELECT \"table\" FROM pragma_foreign_key_list('sessions') ORDER BY \"table\"")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(fks_before, vec!["projects", "quests"]);
    drop(conn);

    let err = Storage::open_with(&fixture.path, same_ext_quest::storage_extensions())
        .err()
        .expect("production v10 migration should fail on foreign_key_check");
    assert!(
        format!("{err:#}").contains("Foreign key violation after rebuilding sessions"),
        "unexpected error: {err:#}"
    );

    let conn = fixture.connect()?;
    assert_eq!(user_version(&conn)?, 9);
    assert!(!conn
        .prepare("SELECT 1 FROM sqlite_schema WHERE name = 'sessions_new'")?
        .exists([])?);
    let fks_after: Vec<String> = conn
        .prepare("SELECT \"table\" FROM pragma_foreign_key_list('sessions') ORDER BY \"table\"")?
        .query_map([], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    assert_eq!(fks_after, fks_before);
    assert_eq!(session_indexes(&conn)?, indexes);
    assert_eq!(child_counts(&conn)?, counts);
    assert_preserved(expected, snapshot(&conn, false)?);
    Ok(())
}
