//! The download record of jobs the app downloads itself (PikPak): what happened, when, and how
//! far the file was. A job's record goes with the job.

use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::{Store, StoreError};

/// Lines kept per job: retries are unlimited, the record is not. The oldest go first.
const MAX_LINES: i64 = 300;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TransferEvent {
    Started,
    LinkRefreshed,
    /// The account the file is downloaded with from here on; its name is the message.
    Account,
    Error,
    Retry,
    Restarted,
    Verified,
    Finished,
    Stopped,
}

/// One line of the record. Holds no URL and no token.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TransferLogEntry {
    /// Unix seconds.
    pub at: i64,
    pub kind: TransferEvent,
    pub http_status: Option<u16>,
    pub message: String,
    pub downloaded_bytes: u64,
    pub total_bytes: Option<u64>,
    /// Tries again and links fetched again in this attempt, up to this line.
    pub retries: u32,
    pub link_refreshes: u32,
    /// Mean speed of the attempt so far, over the time it was transferring.
    pub bytes_per_s: Option<f64>,
}

impl Store {
    /// Appends a line to the job's record.
    pub fn add_transfer_log(
        &self,
        job_id: i64,
        entry: &TransferLogEntry,
    ) -> Result<(), StoreError> {
        let line = serde_json::to_string(entry)?;
        self.conn.execute(
            "INSERT INTO transfer_log (job_id, entry_json) VALUES (?1, ?2)",
            params![job_id, line],
        )?;
        self.conn.execute(
            "DELETE FROM transfer_log WHERE job_id = ?1 AND id <= (
                 SELECT id FROM transfer_log WHERE job_id = ?1
                 ORDER BY id DESC LIMIT 1 OFFSET ?2
             )",
            params![job_id, MAX_LINES],
        )?;
        Ok(())
    }

    /// The job's record, oldest line first.
    pub fn transfer_log(&self, job_id: i64) -> Result<Vec<TransferLogEntry>, StoreError> {
        let mut statement = self
            .conn
            .prepare("SELECT entry_json FROM transfer_log WHERE job_id = ?1 ORDER BY id")?;
        let lines = statement
            .query_map(params![job_id], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        lines
            .iter()
            .map(|line| serde_json::from_str(line).map_err(StoreError::from))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::NewJob;

    fn entry(at: i64) -> TransferLogEntry {
        TransferLogEntry {
            at,
            kind: TransferEvent::Error,
            http_status: Some(503),
            message: "the server answered HTTP 503".to_owned(),
            downloaded_bytes: 5,
            total_bytes: Some(10),
            retries: 1,
            link_refreshes: 0,
            bytes_per_s: None,
        }
    }

    #[test]
    fn a_record_keeps_its_newest_lines_and_goes_with_its_job() {
        let store = Store::open_in_memory().unwrap();
        let new_job = || NewJob {
            url: "https://example.com".to_owned(),
            site: None,
            title: None,
            options_json: serde_json::json!({}),
            source_id: None,
        };
        let job = store.insert_job(new_job(), 1).unwrap();
        let other = store.insert_job(new_job(), 1).unwrap();
        store.add_transfer_log(other, &entry(7)).unwrap();
        for at in 0..MAX_LINES + 5 {
            store.add_transfer_log(job, &entry(at)).unwrap();
        }
        let lines = store.transfer_log(job).unwrap();
        assert_eq!(lines.len() as i64, MAX_LINES);
        assert_eq!(lines[0], entry(5));
        store.delete_job(job).unwrap();
        assert!(store.transfer_log(job).unwrap().is_empty());
        assert_eq!(store.transfer_log(other).unwrap(), [entry(7)]);
        assert!(store.add_transfer_log(job, &entry(1)).is_err());
    }
}
