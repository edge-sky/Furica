//! Orchestrator routing metadata and durable task receipts; independent from Executor storage.
use super::*;

impl SessionStore {
    pub fn initialize_routing(&self) -> Result<()> {
        let db = super::super::connection(&self.path, false)?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS main_inputs(message_id TEXT PRIMARY KEY, state TEXT NOT NULL);
            CREATE INDEX IF NOT EXISTS main_inputs_state ON main_inputs(state);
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
            row.ok_or_else(|| Error::new("not_found", "task does not exist"))?;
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
                Err(Error::new("invalid_delivery", "conflicting task record"))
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
            return Err(Error::new("invalid_delivery", "out of order task record"));
        }
        db.execute(
            "INSERT INTO task_records(task_id,sequence,document) VALUES(?1,?2,?3)",
            params![id.to_string(), sequence, document],
        )
        .map_err(|_| Error::storage())?;
        Ok(())
    }
}
