use anyhow::Result;
use chrono::{DateTime, Utc};
use rusqlite::{params, Connection};
use std::path::PathBuf;

#[derive(Debug, Clone)]
pub struct ProjectRecord {
    pub id: String,
    pub name: String,
    pub directory: String,
    pub collapsed: bool,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone)]
pub struct SessionRecord {
    pub id: String,
    pub project_id: String,
    pub name: String,
    pub tool: String,
    pub directory: String,
    pub tmux_session: String,
    pub created_at: DateTime<Utc>,
    pub archived: bool,
}

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: Option<PathBuf>) -> Result<Self> {
        let conn = match path {
            Some(p) => {
                if let Some(parent) = p.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                Connection::open(p)?
            }
            None => Connection::open_in_memory()?,
        };
        let store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&self) -> Result<()> {
        self.conn.execute_batch(
            "
            CREATE TABLE IF NOT EXISTS projects (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                directory TEXT NOT NULL,
                collapsed INTEGER NOT NULL DEFAULT 0,
                created_at TEXT NOT NULL
            );
            CREATE TABLE IF NOT EXISTS sessions (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                tool TEXT NOT NULL,
                directory TEXT NOT NULL,
                tmux_session TEXT NOT NULL,
                created_at TEXT NOT NULL,
                archived INTEGER NOT NULL DEFAULT 0
            );
            CREATE TABLE IF NOT EXISTS inbox_dismissed (
                fingerprint TEXT PRIMARY KEY,
                dismissed_at TEXT NOT NULL
            );
            ",
        )?;
        // Append-only migration for existing databases
        let _ = self.conn.execute(
            "ALTER TABLE sessions ADD COLUMN project_id TEXT NOT NULL DEFAULT ''",
            [],
        );
        Ok(())
    }

    pub fn upsert_project(&self, p: &ProjectRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO projects (id, name, directory, collapsed, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(id) DO UPDATE SET
               name=excluded.name,
               directory=excluded.directory,
               collapsed=excluded.collapsed",
            params![
                p.id,
                p.name,
                p.directory,
                if p.collapsed { 1 } else { 0 },
                p.created_at.to_rfc3339(),
            ],
        )?;
        Ok(())
    }

    pub fn list_projects(&self) -> Result<Vec<ProjectRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, directory, collapsed, created_at
             FROM projects ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let created_str: String = row.get(4)?;
            let created_at = DateTime::parse_from_rfc3339(&created_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(ProjectRecord {
                id: row.get(0)?,
                name: row.get(1)?,
                directory: row.get(2)?,
                collapsed: row.get::<_, i64>(3)? != 0,
                created_at,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn set_project_collapsed(&self, id: &str, collapsed: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET collapsed = ?2 WHERE id = ?1",
            params![id, if collapsed { 1 } else { 0 }],
        )?;
        Ok(())
    }

    pub fn rename_project(&self, id: &str, new_name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE projects SET name = ?2 WHERE id = ?1",
            params![id, new_name],
        )?;
        Ok(())
    }

    pub fn delete_project(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM sessions WHERE project_id = ?1", params![id])?;
        self.conn
            .execute("DELETE FROM projects WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn upsert_session(&self, s: &SessionRecord) -> Result<()> {
        self.conn.execute(
            "INSERT INTO sessions (id, project_id, name, tool, directory, tmux_session, created_at, archived)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT(id) DO UPDATE SET
               project_id=excluded.project_id,
               name=excluded.name,
               tool=excluded.tool,
               directory=excluded.directory,
               tmux_session=excluded.tmux_session,
               archived=excluded.archived",
            params![
                s.id,
                s.project_id,
                s.name,
                s.tool,
                s.directory,
                s.tmux_session,
                s.created_at.to_rfc3339(),
                if s.archived { 1 } else { 0 }
            ],
        )?;
        Ok(())
    }

    pub fn list_active_sessions(&self) -> Result<Vec<SessionRecord>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, project_id, name, tool, directory, tmux_session, created_at, archived
             FROM sessions WHERE archived = 0 ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            let created_str: String = row.get(6)?;
            let created_at = DateTime::parse_from_rfc3339(&created_str)
                .map(|d| d.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            Ok(SessionRecord {
                id: row.get(0)?,
                project_id: row.get(1)?,
                name: row.get(2)?,
                tool: row.get(3)?,
                directory: row.get(4)?,
                tmux_session: row.get(5)?,
                created_at,
                archived: row.get::<_, i64>(7)? != 0,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn delete_session(&self, id: &str) -> Result<()> {
        self.conn
            .execute("DELETE FROM sessions WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn rename_session(&self, id: &str, new_name: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE sessions SET name = ?2 WHERE id = ?1",
            params![id, new_name],
        )?;
        Ok(())
    }

    pub fn dismiss_inbox(&self, fingerprint: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO inbox_dismissed (fingerprint, dismissed_at) VALUES (?1, ?2)",
            params![fingerprint, Utc::now().to_rfc3339()],
        )?;
        Ok(())
    }

    pub fn is_dismissed(&self, fingerprint: &str) -> bool {
        self.conn
            .query_row(
                "SELECT 1 FROM inbox_dismissed WHERE fingerprint = ?1",
                params![fingerprint],
                |_| Ok(()),
            )
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_session_and_dismiss() {
        let store = Store::open(None).unwrap();
        let proj = ProjectRecord {
            id: "p1".into(),
            name: "demo".into(),
            directory: "/tmp".into(),
            collapsed: false,
            created_at: Utc::now(),
        };
        store.upsert_project(&proj).unwrap();
        assert_eq!(store.list_projects().unwrap().len(), 1);

        let rec = SessionRecord {
            id: "s1".into(),
            project_id: "p1".into(),
            name: "kimi-1".into(),
            tool: "kimi".into(),
            directory: "/tmp".into(),
            tmux_session: "am-s1".into(),
            created_at: Utc::now(),
            archived: false,
        };
        store.upsert_session(&rec).unwrap();
        let list = store.list_active_sessions().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].tool, "kimi");

        store.dismiss_inbox("fp-1").unwrap();
        assert!(store.is_dismissed("fp-1"));
        assert!(!store.is_dismissed("fp-2"));
    }
}
