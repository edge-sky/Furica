//! Orchestrator routing metadata and durable task receipts; independent from Executor storage.
use super::*;

impl SessionStore {
    pub fn initialize_routing(&self) -> Result<()> {
        let db = super::super::connection(&self.path, false)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS session_routing(session_id TEXT PRIMARY KEY, description TEXT NOT NULL DEFAULT '', temporary INTEGER NOT NULL DEFAULT 0);
            CREATE TABLE IF NOT EXISTS task_runs(task_id TEXT PRIMARY KEY, session_id TEXT, purpose TEXT NOT NULL, state TEXT NOT NULL, result TEXT, error TEXT);
            UPDATE task_runs SET state='Cancelled', error='orchestrator restarted' WHERE state='Running';
            CREATE TABLE IF NOT EXISTS task_records(task_id TEXT NOT NULL, sequence INTEGER NOT NULL, document TEXT NOT NULL, PRIMARY KEY(task_id,sequence));").map_err(|_| Error::storage())
    }
    pub fn task_event(
        &self,
        id: Uuid,
        owner: Option<Uuid>,
        purpose: &str,
        event: &furica_executor::tasks::TaskEvent,
    ) -> Result<()> {
        use furica_executor::tasks::TaskEvent;
        let db = super::super::connection(&self.path, false)?;
        db.execute("INSERT INTO task_runs(task_id,session_id,purpose,state) VALUES(?1,?2,?3,'Running') ON CONFLICT(task_id) DO NOTHING", params![id.to_string(), owner.map(|id| id.to_string()), purpose]).map_err(|_| Error::storage())?;
        match event {
            TaskEvent::State(state) => {
                db.execute(
                    "UPDATE task_runs SET state=?2 WHERE task_id=?1",
                    params![id.to_string(), format!("{state:?}")],
                )
                .map_err(|_| Error::storage())?;
            }
            TaskEvent::Result(result) => {
                db.execute(
                    "UPDATE task_runs SET result=?2 WHERE task_id=?1",
                    params![
                        id.to_string(),
                        serde_json::to_string(result).map_err(|_| Error::storage())?
                    ],
                )
                .map_err(|_| Error::storage())?;
            }
            TaskEvent::Error(error) => {
                db.execute(
                    "UPDATE task_runs SET error=?2 WHERE task_id=?1",
                    params![id.to_string(), error],
                )
                .map_err(|_| Error::storage())?;
            }
            _ => (),
        }
        Ok(())
    }
    pub fn task(&self, id: Uuid) -> Result<furica_executor::tasks::TaskSnapshot> {
        let db = super::super::connection(&self.path, false)?;
        let row: Option<(String, Option<String>, Option<String>)> = db
            .query_row(
                "SELECT state,result,error FROM task_runs WHERE task_id=?1",
                [id.to_string()],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .optional()
            .map_err(|_| Error::storage())?;
        let (state, result, error) =
            row.ok_or_else(|| Error::new(404, "not_found", "task does not exist"))?;
        Ok(furica_executor::tasks::TaskSnapshot {
            state: serde_json::from_value(json!(state)).map_err(|_| Error::storage())?,
            result: result
                .map(|s| serde_json::from_str(&s))
                .transpose()
                .map_err(|_| Error::storage())?,
            error,
        })
    }
    pub fn task_page(&self, offset: usize, limit: usize) -> Result<Value> {
        let db = super::super::connection(&self.path, false)?;
        let mut query = db.prepare("SELECT task_id,session_id,purpose,state FROM task_runs ORDER BY rowid DESC LIMIT ?1 OFFSET ?2").map_err(|_|Error::storage())?;
        let rows = query
            .query_map(params![limit, offset], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                ))
            })
            .map_err(|_| Error::storage())?;
        let data:Vec<_> = rows.map(|r|r.map(|(id,owner,purpose,state)|json!({"task_id":id,"session_id":owner,"purpose":purpose,"state":state}))).collect::<std::result::Result<_,_>>().map_err(|_| Error::storage())?;
        Ok(json!(data))
    }
    pub fn recent_visible(
        &self,
        limit: usize,
    ) -> Result<Vec<furica_executor::text_model::ModelMessage>> {
        let db = super::super::connection(&self.path, false)?;
        let mut statement = db
            .prepare("SELECT document FROM messages ORDER BY rowid DESC LIMIT ?1")
            .map_err(|_| Error::storage())?;
        let records = statement
            .query_map([limit * 4], |row| row.get::<_, String>(0))
            .map_err(|_| Error::storage())?;
        let mut messages = Vec::new();
        for record in records {
            let message: furica_executor::sessions::Message =
                serde_json::from_str(&record.map_err(|_| Error::storage())?)
                    .map_err(|_| Error::storage())?;
            if message.acp_session_id.is_some()
                || message.state != furica_executor::sessions::MessageState::Complete
            {
                continue;
            }
            if let furica_executor::sessions::MessageContent::Model(model) = message.content {
                let visible = match &model {
                    furica_executor::text_model::ModelMessage::User(_) => true,
                    furica_executor::text_model::ModelMessage::Assistant(a) => {
                        a.tool_calls().next().is_none()
                    }
                    _ => false,
                };
                if visible {
                    messages.push(model);
                }
            }
            if messages.len() == limit {
                break;
            }
        }
        messages.reverse();
        Ok(messages)
    }
    pub fn routing_sessions(&self) -> Result<Vec<(Session, String, bool)>> {
        let db = super::super::connection(&self.path, false)?;
        let mut query = db.prepare("SELECT s.document, coalesce(r.description,''), coalesce(r.temporary,0) FROM sessions s LEFT JOIN session_routing r ON s.id=r.session_id ORDER BY s.rowid").map_err(|_| Error::storage())?;
        query
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, bool>(2)?,
                ))
            })
            .map_err(|_| Error::storage())?
            .map(|row| {
                let (document, description, temporary) = row.map_err(|_| Error::storage())?;
                Ok((
                    serde_json::from_str(&document).map_err(|_| Error::storage())?,
                    description,
                    temporary,
                ))
            })
            .collect()
    }
    pub fn describe(&self, id: Uuid, description: &str, temporary: bool) -> Result<()> {
        let db = super::super::connection(&self.path, false)?;
        read_session(&db, id)?;
        db.execute("INSERT INTO session_routing(session_id,description,temporary) VALUES(?1,?2,?3) ON CONFLICT(session_id) DO UPDATE SET description=excluded.description,temporary=excluded.temporary", params![id.to_string(), description, temporary]).map_err(|_| Error::storage())?;
        Ok(())
    }
    pub fn receive_task(
        &self,
        id: Uuid,
        sequence: u64,
        message: &furica_executor::text_model::ModelMessage,
    ) -> Result<()> {
        let db = super::super::connection(&self.path, false)?;
        let document = serde_json::to_string(message).map_err(|_| Error::storage())?;
        let previous: Option<String> = db
            .query_row(
                "SELECT document FROM task_records WHERE task_id=?1 AND sequence=?2",
                params![id.to_string(), sequence],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| Error::storage())?;
        if let Some(previous) = previous {
            return if previous == document {
                Ok(())
            } else {
                Err(Error::new(
                    409,
                    "invalid_delivery",
                    "conflicting task record",
                ))
            };
        }
        let last: u64 = db
            .query_row(
                "SELECT coalesce(max(sequence),0) FROM task_records WHERE task_id=?1",
                [id.to_string()],
                |r| r.get(0),
            )
            .map_err(|_| Error::storage())?;
        if last.checked_add(1) != Some(sequence) {
            return Err(Error::new(
                409,
                "invalid_delivery",
                "out of order task record",
            ));
        }
        db.execute(
            "INSERT INTO task_records(task_id,sequence,document) VALUES(?1,?2,?3)",
            params![id.to_string(), sequence, document],
        )
        .map_err(|_| Error::storage())?;
        Ok(())
    }
}
